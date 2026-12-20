//! Host-owned tuning checkpoint authority (VRAM-recovery Phase 2).
//!
//! Why this exists: a tuned tuple (power, core, voltage, VF, VRAM) may only be
//! used as a recovery candidate when the NATIVE HOST proved it - not when the
//! renderer says it did. This module owns that proof:
//!
//! - the complete raw supported tuple is read by the host, in native units;
//! - the pre-sweep tuple is captured and durably recorded BEFORE the first
//!   sweep write, or the sweep is refused;
//! - each candidate is published only after a qualifying, identity-bound host
//!   Stability window and a complete post-window re-read that matches;
//! - every GPU mutation path is expected to take a persisted write intent from
//!   this coordinator BEFORE dispatching, so a crash cannot make a later tuple
//!   look untouched;
//! - the record is a versioned sidecar written with the existing atomic
//!   temp-file + replace discipline, and an unreadable document is never
//!   overwritten.
//! - checkpoint instances in one process share the sidecar transaction lock;
//!   a final whole-document re-read detects external replacement before the
//!   comparison. External replacement after that comparison and before the
//!   OS replacement cannot be excluded: no cross-process lock is assumed.
//! - retest persistence is not admission. Phase 2 must inspect and reconcile
//!   unresolved retests in both boot branches and fail closed on conflicting
//!   recovery records; Phase 2/3 must bind offers and revisions to verified
//!   host recovery provenance and the candidate, then revalidate under retained
//!   ownership at click. Until integrated, production retest stays disabled.
//!
//! IDs (run, session, window, checkpoint) are CORRELATION values, never
//! authentication secrets: nothing here logs or persists session material.
//!
//! The checkpoint is NOT a last-known-good substitute. `tuning_lkg` keeps its
//! own session-scoped adoption rules; a checkpoint never feeds it and never
//! relaxes its VF adoption tolerance.

use super::{
    auto_oc,
    platform_context,
    sidecar_file::{Sidecar, SidecarFile},
    stability_contract::{self, StabilityClass},
    tuning_takeover::{DrainReport, TakeoverRecord, TakeoverRecoveryReport},
    vf_curve::VfCurvePoint,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::Mutex,
};

/// Legacy checkpoint schema retained for existing records and default writes.
/// Unknown schemas are refused and never overwritten.
pub const CHECKPOINT_SCHEMA_VERSION: u64 = 1;
/// Retest-capable documents are deliberately unreadable by schema-1 hosts.
pub const RETEST_CHECKPOINT_SCHEMA_VERSION: u64 = 2;
/// Bound on the write-intent history kept in the document.
pub const MAX_WRITE_RECORDS: usize = 64;
/// Bound on a stored reason/message string.
pub const MAX_TEXT: usize = 512;

/// One tunable axis of the raw supported tuple.
///
/// The order is the canonical serialization order (BTreeSet), not a priority.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Axis { Power, Core, Voltage, Vram, Vf }

impl Axis {
    pub const ALL: [Axis; 5] = [Axis::Power, Axis::Core, Axis::Voltage, Axis::Vram, Axis::Vf];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Power => "power", Self::Core => "core", Self::Voltage => "voltage",
            Self::Vram => "vram", Self::Vf => "vf",
        }
    }
    /// The largest magnitude the raw control may carry. These are sanity
    /// bounds for persisted evidence, not capability limits.
    fn bound(self) -> f64 {
        match self { Self::Power => 10_000.0, Self::Core => 10_000.0, Self::Voltage => 100.0,
            Self::Vram => 100_000.0, Self::Vf => 10.0 }
    }
}

/// One complete host read of every SUPPORTED axis, in native units.
///
/// `None` on an axis means the device does not retain that axis (baseline);
/// it never means "read failed" in a persisted tuple - a failed read aborts
/// capture instead. An explicit driver default is `Some(0.0)` and is kept
/// distinct from an absent axis. `retained_axes` makes that distinction
/// explicit in the record.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RawTuple {
    #[serde(default)] pub power_limit_raw: Option<f64>,
    #[serde(default)] pub core_offset_mhz: Option<f64>,
    #[serde(default)] pub volt_offset_raw: Option<f64>,
    #[serde(default)] pub vram_freq_raw: Option<f64>,
    #[serde(default)] pub vf_curve: Option<Vec<VfCurvePoint>>,
    #[serde(default)] pub retained_axes: BTreeSet<Axis>,
}

impl RawTuple {
    /// The scalar value of one axis, if present.
    pub fn scalar(&self, axis: Axis) -> Option<f64> {
        match axis {
            Axis::Power => self.power_limit_raw,
            Axis::Core => self.core_offset_mhz,
            Axis::Voltage => self.volt_offset_raw,
            Axis::Vram => self.vram_freq_raw,
            Axis::Vf => None,
        }
    }

    fn scalar_mut(&mut self, axis: Axis) -> Option<&mut Option<f64>> {
        match axis {
            Axis::Power => Some(&mut self.power_limit_raw),
            Axis::Core => Some(&mut self.core_offset_mhz),
            Axis::Voltage => Some(&mut self.volt_offset_raw),
            Axis::Vram => Some(&mut self.vram_freq_raw),
            Axis::Vf => None,
        }
    }

    pub fn has_value(&self, axis: Axis) -> bool {
        if axis == Axis::Vf { self.vf_curve.is_some() } else { self.scalar(axis).is_some() }
    }

    /// A partial tuple holding only the intended write axes.
    pub fn partial(axes: &BTreeSet<Axis>, tuple: &RawTuple) -> Self {
        let mut partial = RawTuple::default();
        for axis in axes {
            match axis {
                Axis::Vf => partial.vf_curve = tuple.vf_curve.clone(),
                other => {
                    if let (Some(slot), Some(value)) = (partial.scalar_mut(*other), tuple.scalar(*other)) {
                        *slot = Some(value);
                    }
                }
            }
        }
        partial.retained_axes = axes.clone();
        partial
    }

    /// Structural validation: every retained axis has a finite native value,
    /// every non-retained axis is absent, and VF keeps the journal's curve
    /// contract (2-32 ordered points, integer non-decreasing MHz).
    pub fn validate(&self) -> Result<(), String> {
        if self.retained_axes.is_empty() {
            return Err("a tuple must retain at least one axis".into());
        }
        for axis in &self.retained_axes {
            if *axis == Axis::Vf {
                let curve = self.vf_curve.as_deref()
                    .ok_or("the retained VF axis has no curve")?;
                auto_oc::validate_journal_vf_curve(curve, "checkpoint")?;
            } else {
                let value = self.scalar(*axis)
                    .ok_or_else(|| format!("the retained {} axis has no value", axis.as_str()))?;
                if !value.is_finite() || value.abs() > axis.bound() {
                    return Err(format!("the {} axis value is invalid", axis.as_str()));
                }
            }
        }
        for axis in Axis::ALL {
            if !self.retained_axes.contains(&axis) && self.has_value(axis) {
                return Err(format!("the {} axis is not retained but carries a value", axis.as_str()));
            }
        }
        Ok(())
    }

    /// Complete-read equality in native units. Scalars compare with the tiny
    /// float tolerance driver read-backs need; VF frequencies are integers and
    /// compare exactly, voltages within 1 uV.
    pub fn matches(&self, other: &Self) -> bool {
        if self.retained_axes != other.retained_axes { return false; }
        let scalar = |left: Option<f64>, right: Option<f64>| match (left, right) {
            (None, None) => true,
            (Some(a), Some(b)) => a.is_finite() && b.is_finite() && (a - b).abs() <= 1e-6,
            _ => false,
        };
        scalar(self.power_limit_raw, other.power_limit_raw)
            && scalar(self.core_offset_mhz, other.core_offset_mhz)
            && scalar(self.volt_offset_raw, other.volt_offset_raw)
            && scalar(self.vram_freq_raw, other.vram_freq_raw)
            && match (self.vf_curve.as_deref(), other.vf_curve.as_deref()) {
                (None, None) => true,
                (Some(a), Some(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)|
                    a.freq_mhz == b.freq_mhz && (a.voltage_v - b.voltage_v).abs() <= 1e-6),
                _ => false,
            }
    }

    /// Stable digest of this tuple, used to bind read provenance to the value.
    pub fn digest(&self) -> String {
        let bytes = serde_json::to_vec(self).unwrap_or_default();
        hex_digest(&bytes)
    }
}

fn hex_digest(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// One axis the host read for a tuple: the raw value plus whether the axis is
/// supported. Used by the reader seam so a missing retained axis is refused.
#[derive(Clone, Debug, PartialEq)]
pub struct AxisRead {
    pub axis: Axis,
    pub value: Option<f64>,
    pub curve: Option<Vec<VfCurvePoint>>,
}

impl AxisRead {
    pub fn scalar(axis: Axis, value: Option<f64>) -> Self { Self { axis, value, curve: None } }
    pub fn curve(curve: Option<Vec<VfCurvePoint>>) -> Self { Self { axis: Axis::Vf, value: None, curve } }
}

/// The host hardware read used by pre-sweep capture and candidate re-reads.
/// Implementations are native; a renderer value is never a substitute.
pub trait TupleReader {
    /// Read every retained axis, or explain which read failed. The returned
    /// tuple must be complete: no supported axis may be silently omitted.
    fn read_complete_tuple(&mut self) -> Result<RawTuple, String>;
}

/// Read the complete tuple through the host reader and durably record it.
/// Any read failure is a refusal: the caller must not start a sweep that
/// would require native recovery.
pub fn capture_pre_sweep_from_reader(store: &TuningCheckpointStore, reader: &mut dyn TupleReader,
    identity: &CheckpointIdentity, binding: &CheckpointBinding, read_at_ms: u64)
    -> Result<PreSweepRecord, String> {
    let tuple = reader.read_complete_tuple()
        .map_err(|error| format!("the pre-sweep tuple could not be read: {error}"))?;
    store.capture_pre_sweep(identity, binding, &tuple, read_at_ms)
}

/// Proof that the host observed an item of evidence in THIS process.
///
/// The witness is never serialized: a deserialized document always carries
/// the default (unobserved), so JSON alone can never mint host authority.
/// Only native constructors set it, and the checkpoint store re-adopts
/// persisted evidence on its own host-owned read path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostObserved(bool);

impl HostObserved {
    fn native() -> Self { Self(true) }
    fn is_native(self) -> bool { self.0 }
}

/// Host-only provenance of one complete tuple read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadProvenance {
    source: EvidenceSource,
    pub session_id: String,
    pub session_epoch: u64,
    pub write_generation: u64,
    pub read_at_ms: u64,
    pub tuple_digest: String,
    pub axes_read: BTreeSet<Axis>,
    #[serde(skip)] host_observed: HostObserved,
}

impl ReadProvenance {
    /// Native host provenance: the only way to claim a host read.
    fn host(tuple: &RawTuple, binding: &CheckpointBinding, read_at_ms: u64) -> Self {
        Self {
            source: EvidenceSource::Host,
            session_id: binding.session_id.clone(),
            session_epoch: binding.session_epoch,
            write_generation: binding.write_generation,
            read_at_ms,
            tuple_digest: tuple.digest(),
            axes_read: tuple.retained_axes.clone(),
            host_observed: HostObserved::native(),
        }
    }

    pub fn source(&self) -> EvidenceSource { self.source }

    /// Host authority requires the recorded source AND the native witness.
    /// A deserialized "host" claim carries no witness.
    fn is_host(&self) -> bool {
        self.source == EvidenceSource::Host && self.host_observed.is_native()
    }

    /// Adopt evidence loaded from the host-owned sidecar. Reachable only from
    /// the store's own read path, never from deserialization alone.
    fn adopt_host_source(&mut self) {
        if self.source == EvidenceSource::Host { self.host_observed = HostObserved::native(); }
    }

    fn matches_binding(&self, binding: &CheckpointBinding) -> bool {
        self.session_id == binding.session_id
            && self.session_epoch == binding.session_epoch
            && self.write_generation == binding.write_generation
    }
}

/// Where an item of evidence came from. Only the host is authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EvidenceSource { Host, Renderer }

/// Stable physical identity plus the capability/unit fingerprint it was read
/// under. A moved PCI address or a changed capability grid changes the
/// fingerprint and refuses the checkpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CheckpointIdentity {
    pub device_key: String,
    pub capability_fingerprint: String,
    pub unit_fingerprint: String,
}

impl CheckpointIdentity {
    pub fn from_capabilities(device_key: &str, capabilities: &Value) -> Result<Self, String> {
        validate_identity_text(device_key, "device key")?;
        let projection = serde_json::json!({
            "controls": capabilities.get("controls"),
            "ranges": capabilities.get("ranges"),
            "lockRange": capabilities.get("lockRange"),
            "vfCurveRange": capabilities.get("vfCurveRange"),
        });
        let units = capabilities.get("ranges").map(|ranges| {
            let mut units = Vec::new();
            if let Some(map) = ranges.as_object() {
                for (key, range) in map {
                    units.push(serde_json::json!([
                        key,
                        range.get("units").and_then(Value::as_str),
                        range.get("step").and_then(Value::as_f64),
                    ]));
                }
            }
            Value::Array(units)
        }).unwrap_or(Value::Null);
        Ok(Self {
            device_key: device_key.to_owned(),
            capability_fingerprint: hex_digest(canonical_json(&projection).as_bytes()),
            unit_fingerprint: hex_digest(canonical_json(&units).as_bytes()),
        })
    }

    pub fn validate(&self) -> Result<(), String> {
        validate_identity_text(&self.device_key, "device key")?;
        for (label, fingerprint) in [
            ("capability", &self.capability_fingerprint),
            ("unit", &self.unit_fingerprint),
        ] {
            if fingerprint.len() != 64 || !fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(format!("the {label} fingerprint is invalid"));
            }
        }
        Ok(())
    }
}

fn validate_identity_text(text: &str, label: &str) -> Result<(), String> {
    if text.is_empty() || text.len() > 256 || text.contains('\0') {
        return Err(format!("the {label} is invalid"));
    }
    Ok(())
}

/// Canonical JSON text (object keys sorted) so a fingerprint never depends on
/// map insertion order.
fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let fields: Vec<String> = keys.into_iter().map(|key|
                format!("{}:{}", serde_json::to_string(key).unwrap_or_default(), canonical_json(&map[key])))
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        Value::Array(items) => {
            let values: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", values.join(","))
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// Host session/epoch binding. The epoch is the host session's startup stamp;
/// it never authenticates anything, it only correlates evidence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CheckpointBinding {
    pub run_id: String,
    pub session_id: String,
    pub session_epoch: u64,
    pub write_generation: u64,
}

impl CheckpointBinding {
    pub fn validate(&self) -> Result<(), String> {
        if self.run_id.is_empty() || self.run_id.len() > 128
            || !self.run_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_') {
            return Err("the checkpoint run id is invalid".into());
        }
        if self.session_id.is_empty() || self.session_id.len() > 128 || self.session_id.contains('\0') {
            return Err("the checkpoint session id is invalid".into());
        }
        if self.session_epoch == 0 { return Err("the checkpoint session epoch is invalid".into()); }
        Ok(())
    }
}

/// This process's host session identity: a correlation id and the startup
/// epoch. Nothing secret is derived or returned, and the run id is supplied by
/// the caller so it can be the journal's run id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostSession { pub session_id: String, pub session_epoch: u64 }

impl HostSession {
    pub fn binding(&self, run_id: &str, write_generation: u64) -> CheckpointBinding {
        CheckpointBinding {
            run_id: run_id.to_owned(), session_id: self.session_id.clone(),
            session_epoch: self.session_epoch, write_generation,
        }
    }
}

pub fn host_session() -> Result<HostSession, String> {
    let clock = platform_context::clock_snapshot().map_err(|error| error.to_string())?;
    let epoch = clock.now_ms.max(0.0) as u64;
    // The uuid read proves the OS RNG is available; the id itself stays a
    // correlation value.
    let _correlation = platform_context::uuid_v4().map_err(|error| error.to_string())?;
    Ok(HostSession {
        session_id: format!("session-{}-{}", epoch, std::process::id()),
        session_epoch: epoch.max(1),
    })
}

/// The native Stability verdict class, mirrored from the contract taxonomy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HostOutcome { Pass, Benign, Inconclusive, Setting, Fatal }

impl HostOutcome {
    pub fn from_class(class: StabilityClass) -> Self {
        match class {
            StabilityClass::Pass => Self::Pass,
            StabilityClass::Benign => Self::Benign,
            StabilityClass::Inconclusive => Self::Inconclusive,
            StabilityClass::Setting => Self::Setting,
            StabilityClass::Fatal => Self::Fatal,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass", Self::Benign => "benign", Self::Inconclusive => "inconclusive",
            Self::Setting => "setting", Self::Fatal => "fatal",
        }
    }
    fn qualifies(self) -> bool { self == Self::Pass }
}

/// What the Stability window actually covered. A pass is only qualifying when
/// the required axes were observed and the artifact/other coverage ran.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StabilityCoverage {
    pub observed_axes: BTreeSet<Axis>,
    pub required_axes: BTreeSet<Axis>,
    pub artifact_checks: u64,
    pub required_artifact_checks: u64,
    pub whea_available: bool,
    pub workload_evidence: bool,
    pub other_coverage_complete: bool,
}

impl StabilityCoverage {
    fn validate(&self) -> Result<(), String> {
        if self.required_axes.is_empty() {
            return Err("a Stability window must require at least one axis".into());
        }
        if !self.required_axes.is_subset(&self.observed_axes) {
            return Err("the Stability window did not observe every required axis".into());
        }
        if self.required_artifact_checks == 0 || self.artifact_checks < self.required_artifact_checks {
            return Err("the Stability window lacks the required artifact coverage".into());
        }
        if !self.whea_available || !self.workload_evidence || !self.other_coverage_complete {
            return Err("the Stability window lacks required evidence coverage".into());
        }
        Ok(())
    }
}

/// One host Stability window bound to the exact device, run, session and write
/// generation it ran under.
///
/// A VRAM/multi-axis window carries every tuned axis in `required_axes`; a
/// window that only exercised the core (or that the renderer asserted) is
/// never upgraded to full-tuple evidence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StabilityWindow {
    pub window_id: String,
    pub identity: CheckpointIdentity,
    pub binding: CheckpointBinding,
    source: EvidenceSource,
    #[serde(skip)] host_observed: HostObserved,
    /// The classifier's legacy run outcome ("passed", "warning", ...).
    pub run_outcome: String,
    /// The classifier's ordered verdict class.
    pub outcome: HostOutcome,
    pub coverage: StabilityCoverage,
    pub duration_ms: u64,
    pub required_duration_ms: u64,
    pub started_at_ms: u64,
    pub finished_at_ms: u64,
}

impl StabilityWindow {
    /// The recorded provenance class. Host authority additionally requires
    /// the native observation witness; see `is_host`.
    pub fn source(&self) -> EvidenceSource { self.source }

    /// Host authority requires the recorded source AND the native witness.
    /// A deserialized "host" claim carries no witness.
    fn is_host(&self) -> bool {
        self.source == EvidenceSource::Host && self.host_observed.is_native()
    }

    /// Adopt evidence loaded from the host-owned sidecar. Reachable only from
    /// the store's own read path, never from deserialization alone.
    fn adopt_host_source(&mut self) {
        if self.source == EvidenceSource::Host { self.host_observed = HostObserved::native(); }
    }

    fn validate(&self) -> Result<(), String> {
        if self.window_id.is_empty() || self.window_id.len() > 128 || self.window_id.contains('\0') {
            return Err("the Stability window id is invalid".into());
        }
        self.identity.validate()?;
        self.binding.validate()?;
        self.coverage.validate()?;
        if self.finished_at_ms < self.started_at_ms {
            return Err("the Stability window finished before it started".into());
        }
        if self.duration_ms < self.required_duration_ms || self.required_duration_ms == 0 {
            return Err("the Stability window is shorter than required".into());
        }
        Ok(())
    }

    /// Qualifying means: host-sourced, bound to this exact identity/binding,
    /// classified as a pass, and covering every required axis and gate, and
    /// covering every axis the checkpoint retains. The `run_outcome` must
    /// agree with the class - a legacy "warning" is never promoted by a stray
    /// "pass" class.
    pub fn qualifies(&self, identity: &CheckpointIdentity, binding: &CheckpointBinding,
        retained_axes: &BTreeSet<Axis>) -> Result<(), CheckpointRefusal> {
        if !self.is_host() { return Err(CheckpointRefusal::StabilityNotHostSourced); }
        if &self.identity != identity { return Err(CheckpointRefusal::StabilityIdentityMismatch); }
        if &self.binding != binding { return Err(CheckpointRefusal::StabilityBindingMismatch); }
        if self.run_outcome != "passed" || !self.outcome.qualifies() {
            return Err(CheckpointRefusal::StabilityNotQualifying);
        }
        self.coverage.validate().map_err(|_| CheckpointRefusal::StabilityCoverage)?;
        // The window's own required set must cover every retained axis: a
        // core-only window never proves a five-axis checkpoint.
        if !retained_axes.is_subset(&self.coverage.required_axes) {
            return Err(CheckpointRefusal::StabilityCoverage);
        }
        Ok(())
    }
}

/// Facts the host runtime measured for one window. The report itself is the
/// native classifier input; the renderer supplies none of this.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostWindowFacts {
    pub window_id: String,
    pub identity: CheckpointIdentity,
    pub binding: CheckpointBinding,
    pub observed_axes: BTreeSet<Axis>,
    pub required_axes: BTreeSet<Axis>,
    pub artifact_checks: u64,
    pub required_artifact_checks: u64,
    pub whea_available: bool,
    pub other_coverage_complete: bool,
    pub duration_ms: u64,
    pub required_duration_ms: u64,
    pub started_at_ms: u64,
    pub finished_at_ms: u64,
}

/// The axis set a full-tuple VRAM/multi-axis window must exercise: every axis
/// the checkpoint retains. Kept here so a caller cannot pass a narrower set by
/// accident and call it "multi-axis".
pub fn required_axes_for(retained: &BTreeSet<Axis>) -> BTreeSet<Axis> { retained.clone() }

/// Classify a host Stability report and build the bound window. The report is
/// the native classifier input; an `outcomeHint` can never turn a non-pass
/// into a pass because the classifier's class and legacy outcome both decide.
pub fn qualify_host_window(facts: HostWindowFacts, report: &Value)
    -> Result<StabilityWindow, CheckpointRefusal> {
    let classified = stability_contract::classify_stability_run(report);
    let run_outcome = classified.get("outcome").and_then(Value::as_str).unwrap_or("unavailable").to_owned();
    let outcome = match classified.get("verdictClass").and_then(Value::as_str) {
        Some("pass") => HostOutcome::Pass,
        Some("benign") => HostOutcome::Benign,
        Some("inconclusive") => HostOutcome::Inconclusive,
        Some("setting") => HostOutcome::Setting,
        Some(_) => HostOutcome::Fatal,
        None => HostOutcome::Fatal,
    };
    let workload_evidence = classified.get("workloadEvidence") == Some(&Value::Bool(true));
    let window = StabilityWindow {
        window_id: facts.window_id,
        identity: facts.identity,
        binding: facts.binding,
        source: EvidenceSource::Host,
        host_observed: HostObserved::native(),
        run_outcome,
        outcome,
        coverage: StabilityCoverage {
            observed_axes: facts.observed_axes,
            required_axes: facts.required_axes,
            artifact_checks: facts.artifact_checks,
            required_artifact_checks: facts.required_artifact_checks,
            whea_available: facts.whea_available,
            workload_evidence,
            other_coverage_complete: facts.other_coverage_complete,
        },
        duration_ms: facts.duration_ms,
        required_duration_ms: facts.required_duration_ms,
        started_at_ms: facts.started_at_ms,
        finished_at_ms: facts.finished_at_ms,
    };
    window.validate().map_err(|_| CheckpointRefusal::StabilityWindowInvalid)?;
    if window.run_outcome != "passed" || !window.outcome.qualifies() {
        return Err(CheckpointRefusal::StabilityNotQualifying);
    }
    Ok(window)
}

/// Why a candidate was refused checkpoint authority. Fixed vocabulary tokens,
/// never host text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckpointRefusal {
    IncompleteTuple, ReadMismatch, PreSweepMissing, PreSweepMismatch,
    StabilityNotHostSourced, StabilityNotQualifying, StabilityCoverage,
    StabilityIdentityMismatch, StabilityBindingMismatch, StabilityWindowInvalid,
    IdentityChanged, BindingStale, WritePending, UnaccountedMutation,
    InterveningWrite, DeviceChanged, ResetObserved, UnknownMutation, Timeout,
    CompetingOperation, JournalMismatch, SchemaUnsupported, PolicyForbidden, Corrupt,
}

impl CheckpointRefusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::IncompleteTuple => "incomplete-tuple", Self::ReadMismatch => "read-mismatch",
            Self::PreSweepMissing => "pre-sweep-missing", Self::PreSweepMismatch => "pre-sweep-mismatch",
            Self::StabilityNotHostSourced => "stability-not-host-sourced",
            Self::StabilityNotQualifying => "stability-not-qualifying",
            Self::StabilityCoverage => "stability-coverage",
            Self::StabilityIdentityMismatch => "stability-identity-mismatch",
            Self::StabilityBindingMismatch => "stability-binding-mismatch",
            Self::StabilityWindowInvalid => "stability-window-invalid",
            Self::IdentityChanged => "identity-changed", Self::BindingStale => "binding-stale",
            Self::WritePending => "write-pending", Self::UnaccountedMutation => "unaccounted-mutation",
            Self::InterveningWrite => "intervening-write", Self::DeviceChanged => "device-changed",
            Self::ResetObserved => "reset-observed", Self::UnknownMutation => "unknown-mutation",
            Self::Timeout => "timeout", Self::CompetingOperation => "competing-operation",
            Self::JournalMismatch => "journal-mismatch", Self::SchemaUnsupported => "schema-unsupported",
            Self::PolicyForbidden => "policy-forbidden", Self::Corrupt => "corrupt",
        }
    }
}

impl std::fmt::Display for CheckpointRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Anything that happened between the pre-window read and the post-window read
/// that could have changed the tuple without being part of this candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InterveningEvent {
    /// Any write, accounted or not, is intervening: the window must prove the
    /// tuple was stable, not merely that the history is coherent.
    Write { generation: u64 },
    DeviceChange,
    Reset,
    UnknownMutation,
    Timeout,
    CompetingOperation,
}

impl InterveningEvent {
    fn refusal(&self) -> CheckpointRefusal {
        match self {
            Self::Write { .. } => CheckpointRefusal::InterveningWrite,
            Self::DeviceChange => CheckpointRefusal::DeviceChanged,
            Self::Reset => CheckpointRefusal::ResetObserved,
            Self::UnknownMutation => CheckpointRefusal::UnknownMutation,
            Self::Timeout => CheckpointRefusal::Timeout,
            Self::CompetingOperation => CheckpointRefusal::CompetingOperation,
        }
    }
}

/// A persisted write intent. Written BEFORE a GPU mutation is dispatched.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WriteIntent {
    pub generation: u64,
    pub axes: BTreeSet<Axis>,
    /// The intended target values for exactly `axes` (a partial tuple).
    pub target: RawTuple,
    pub reason: String,
    pub started_at_ms: u64,
    pub binding: CheckpointBinding,
}

impl WriteIntent {
    fn validate(&self) -> Result<(), String> {
        if self.generation == 0 || self.axes.is_empty() {
            return Err("the write intent is empty".into());
        }
        if self.target.retained_axes != self.axes {
            return Err("the write intent target does not match its axes".into());
        }
        self.target.validate()?;
        self.binding.validate()?;
        if self.binding.write_generation != self.generation {
            return Err("the write intent binding is not its generation".into());
        }
        validate_text(&self.reason, "write intent reason")
    }
}

fn validate_text(text: &str, label: &str) -> Result<(), String> {
    if text.is_empty() || text.len() > MAX_TEXT || text.contains('\0') {
        return Err(format!("the {label} is invalid"));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WriteOutcome { Completed, Failed, Abandoned }

/// One accounted write after it finished.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WriteRecord {
    pub generation: u64,
    pub axes: BTreeSet<Axis>,
    pub target: RawTuple,
    pub reason: String,
    pub completed_at_ms: u64,
    pub outcome: WriteOutcome,
    #[serde(default)] pub observed: Option<RawTuple>,
}

/// A mutation the coordinator could not account for (driver reset, external
/// OC tool, crash without a resolvable read).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UnaccountedMutation {
    pub generation: u64,
    pub reason: String,
    pub at_ms: u64,
}

/// The persisted write ledger. `generation` only increases; a pending intent
/// means a write may be in flight or crashed, and no checkpoint is authority
/// until it is accounted.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WriteLedger {
    #[serde(default)] pub generation: u64,
    #[serde(default)] pub pending: Option<WriteIntent>,
    #[serde(default)] pub unaccounted: Option<UnaccountedMutation>,
    #[serde(default)] pub records: Vec<WriteRecord>,
}

impl WriteLedger {
    fn validate(&self) -> Result<(), String> {
        if self.generation > 1_000_000_000 {
            return Err("the write generation is out of range".into());
        }
        if let Some(pending) = &self.pending {
            pending.validate()?;
            if pending.generation != self.generation {
                return Err("the pending write is not the current generation".into());
            }
        }
        if let Some(unaccounted) = &self.unaccounted {
            validate_text(&unaccounted.reason, "unaccounted mutation reason")?;
            if unaccounted.generation > self.generation {
                return Err("the unaccounted mutation is ahead of the ledger".into());
            }
        }
        if self.records.len() > MAX_WRITE_RECORDS {
            return Err("the write history is too long".into());
        }
        let mut last = 0;
        for record in &self.records {
            if record.generation == 0 || record.generation <= last || record.generation > self.generation {
                return Err("the write history is not monotonic".into());
            }
            last = record.generation;
            record.target.validate()?;
            if let Some(observed) = &record.observed { observed.validate()?; }
        }
        if let Some(pending) = &self.pending {
            if last >= pending.generation { return Err("the pending write is already recorded".into()); }
        }
        Ok(())
    }

    fn has_pending(&self) -> bool { self.pending.is_some() }

    fn unaccounted_after(&self, generation: u64) -> bool {
        self.unaccounted.as_ref().is_some_and(|mutation| mutation.generation >= generation)
    }
}

/// The complete pre-sweep read, durably recorded before the first sweep write.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreSweepRecord {
    pub identity: CheckpointIdentity,
    pub binding: CheckpointBinding,
    pub tuple: RawTuple,
    pub tuple_digest: String,
    pub read_at_ms: u64,
}

impl PreSweepRecord {
    fn validate(&self) -> Result<(), String> {
        self.identity.validate()?;
        self.binding.validate()?;
        self.tuple.validate()?;
        if self.tuple_digest != self.tuple.digest() {
            return Err("the pre-sweep tuple digest does not match its tuple".into());
        }
        Ok(())
    }
}

/// A refused rung. It is retained for diagnosis and NEVER replaces the last
/// passing checkpoint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FailedCandidate {
    pub rung: u32,
    pub reason: String,
    #[serde(default)] pub tuple: Option<RawTuple>,
    #[serde(default)] pub stability_window_id: Option<String>,
    pub at_ms: u64,
}

/// The entire versioned checkpoint document.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CheckpointDocument {
    pub schema_version: u64,
    #[serde(default)] pub journal_run_id: Option<String>,
    #[serde(default)] pub journal_device_key: Option<String>,
    /// Explicit admission that EVERY GPU mutation path participates in this
    /// coordinator. It stays false until the host admission proves complete
    /// mediation; while false, accepted-tuple recovery is disabled and only
    /// the pre-sweep baseline is offered.
    #[serde(default)] pub mediation_complete: bool,
    #[serde(default)] pub pre_sweep: Option<PreSweepRecord>,
    #[serde(default)] pub last_passing: Option<TuningCheckpoint>,
    #[serde(default)] pub last_failure: Option<FailedCandidate>,
    #[serde(default)] pub ledger: WriteLedger,
    /// The durable native-takeover record. Written BEFORE any takeover gate is
    /// taken, so a crash mid-takeover is visible (and blocking) on the next
    /// start. It is cleared only after a verified restore and its durable
    /// transition succeeded.
    #[serde(default)] pub takeover: Option<TakeoverRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retest: Option<RetestJournal>,
}

/// Schema-2 discriminator. A schema-1 document never contains this field.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RetestJournal {
    pub transaction: Option<RetestTransaction>,
    pub consumed_offers: Vec<ConsumedOffer>,
    /// The host-issued offer bound to one candidate, device, recovery
    /// evidence and write generation. Consumed atomically by `begin_retest`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer: Option<RetestOffer>,
    /// The authoritative outcome of the last settled attempt. It outlives the
    /// cleared transaction so a status read can report what actually happened;
    /// it is never inferred from the window alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<RetestTerminal>,
}

/// The two terminal retest outcomes. A committed candidate was kept; a
/// restored one was rolled back to the captured pre-tuple.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetestTerminalOutcome { Committed, Restored }

/// Durable terminal evidence for one settled retest, bound to the candidate
/// and offer it belongs to so a later sweep cannot inherit it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RetestTerminal {
    pub outcome: RetestTerminalOutcome,
    pub candidate_digest: String,
    pub offer_id: String,
    pub at_ms: u64,
}

impl RetestTerminal {
    fn validate(&self) -> Result<(), String> {
        if self.candidate_digest.len() != 64
            || !self.candidate_digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("the retest terminal candidate digest is invalid".into());
        }
        validate_identity_text(&self.offer_id, "terminal offer id")?;
        if self.at_ms == 0 { return Err("the retest terminal timestamp is invalid".into()); }
        Ok(())
    }
}

/// One durable retest offer. Its id derives from host evidence, never from a
/// renderer request, and its generation makes an old offer stale after a write.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RetestOffer {
    pub offer_id: String,
    pub revision: String,
    pub device_key: String,
    pub candidate_digest: String,
    pub recovery_digest: String,
    pub write_generation: u64,
}

impl RetestOffer {
    /// The host-generated id for one candidate's offer. Stable for one tuple,
    /// so a consumed id is recognizable without re-reading the offer.
    pub fn id_for(candidate: &TuningCheckpoint) -> String {
        format!("retest-{}", &candidate.tuple.digest()[..16])
    }

    fn validate(&self) -> Result<(), String> {
        validate_identity_text(&self.offer_id, "offer id")?;
        validate_identity_text(&self.revision, "offer revision")?;
        validate_identity_text(&self.device_key, "offer device key")?;
        if self.candidate_digest.len() != 64
            || !self.candidate_digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("the offer candidate digest is invalid".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConsumedOffer { pub offer_id: String, pub revision: String }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetestPhase { Intent, Applying, Running, CommittedSuccess, Restoring }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RecoveryKind { Journal, Takeover }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecoveryOutcome {
    #[serde(rename = "restored")] Restored,
    #[serde(rename = "already-stock")] AlreadyStock,
}

/// Data supplied by the future host recovery integration. Structural
/// validation here does not prove that the claimed recovery actually ran or
/// passed read-back: host admission must independently verify and bind it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RetestRecoveryProvenance {
    pub recovery_kind: RecoveryKind,
    pub recovery_run_id: Option<String>,
    pub recovery_outcome: RecoveryOutcome,
    pub verified_target_digest: String,
    pub device_key: String,
    pub host_session_id: String,
    pub host_session_epoch: u64,
    pub write_generation: u64,
}

impl RetestRecoveryProvenance {
    fn validate(&self, candidate: &TuningCheckpoint) -> Result<(), String> {
        if self.recovery_kind == RecoveryKind::Takeover && self.recovery_outcome != RecoveryOutcome::Restored {
            return Err("a takeover recovery must be restored".into());
        }
        if self.recovery_kind == RecoveryKind::Takeover && self.recovery_run_id.is_none() {
            return Err("a takeover recovery must identify its run".into());
        }
        if let Some(run_id) = &self.recovery_run_id { validate_identity_text(run_id, "recovery run id")?; }
        validate_identity_text(&self.device_key, "recovery device key")?;
        validate_identity_text(&self.host_session_id, "recovery host session")?;
        if self.host_session_epoch == 0 { return Err("invalid recovery host epoch".into()); }
        if self.device_key != candidate.identity.device_key { return Err("recovery device differs from candidate".into()); }
        if self.verified_target_digest.len() != 64
            || !self.verified_target_digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("invalid verified recovery target digest".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RetestTransaction {
    pub transaction_id: String,
    pub consumed_offer: ConsumedOffer,
    pub candidate: TuningCheckpoint,
    pub recovery_provenance: RetestRecoveryProvenance,
    pub run_binding: CheckpointBinding,
    pub pre_tuple: RawTuple,
    pub pre_read: ReadProvenance,
    pub phase: RetestPhase,
    pub committed_success: bool,
    pub restored_tuple: Option<RawTuple>,
    pub restored_read: Option<ReadProvenance>,
}

impl RetestTransaction {
    fn validate(&self) -> Result<(), String> {
        validate_identity_text(&self.transaction_id, "transaction id")?;
        validate_identity_text(&self.consumed_offer.offer_id, "offer id")?;
        validate_identity_text(&self.consumed_offer.revision, "offer revision")?;
        self.candidate.validate()?;
        self.recovery_provenance.validate(&self.candidate)?;
        self.run_binding.validate()?;
        self.pre_tuple.validate()?;
        if self.pre_tuple.retained_axes != self.candidate.tuple.retained_axes {
            return Err("pre-retest read is not a complete candidate-axis tuple".into());
        }
        Self::validate_read(&self.pre_read, &self.pre_tuple, &self.run_binding)?;
        if self.committed_success != (self.phase == RetestPhase::CommittedSuccess) {
            return Err("invalid retest phase and success marker".into());
        }
        match (&self.restored_tuple, &self.restored_read) {
            (None, None) => {},
            (Some(tuple), Some(read)) if self.phase == RetestPhase::Restoring => {
                tuple.validate()?;
                Self::validate_read(read, tuple, &self.run_binding)?;
                if !tuple.matches(&self.pre_tuple) { return Err("restored tuple does not match pre-retest tuple".into()); }
            },
            _ => return Err("invalid retest restore evidence".into()),
        }
        Ok(())
    }
    fn validate_read(read: &ReadProvenance, tuple: &RawTuple, binding: &CheckpointBinding) -> Result<(), String> {
        if !read.is_host() || !read.matches_binding(binding) || read.read_at_ms == 0
            || read.axes_read != tuple.retained_axes || read.tuple_digest != tuple.digest() {
            return Err("invalid host retest read provenance".into());
        }
        Ok(())
    }
    fn adopt_host_evidence(&mut self) {
        self.candidate.stability.adopt_host_source();
        self.candidate.read_before.adopt_host_source();
        self.candidate.read_after.adopt_host_source();
        self.pre_read.adopt_host_source();
        if let Some(read) = &mut self.restored_read { read.adopt_host_source(); }
    }
}

impl Default for CheckpointDocument {
    fn default() -> Self {
        Self {
            schema_version: CHECKPOINT_SCHEMA_VERSION,
            journal_run_id: None, journal_device_key: None,
            mediation_complete: false,
            pre_sweep: None, last_passing: None, last_failure: None,
            ledger: WriteLedger::default(), takeover: None, retest: None,
        }
    }
}

impl CheckpointDocument {
    /// Strict whole-document validation. Any failure means the document grants
    /// no checkpoint authority, and the store refuses to overwrite it.
    pub fn validate(&self) -> Result<(), String> {
        match (self.schema_version, &self.retest) {
            (CHECKPOINT_SCHEMA_VERSION, None) => {},
            (RETEST_CHECKPOINT_SCHEMA_VERSION, Some(journal)) => {
                if journal.consumed_offers.len() > 1024 { return Err("too many consumed retest offers".into()); }
                for (index, offer) in journal.consumed_offers.iter().enumerate() {
                    validate_identity_text(&offer.offer_id, "offer id")?;
                    validate_identity_text(&offer.revision, "offer revision")?;
                    if journal.consumed_offers[..index].contains(offer) { return Err("duplicate consumed retest offer".into()); }
                }
                if let Some(transaction) = &journal.transaction {
                    transaction.validate()?;
                    if !journal.consumed_offers.contains(&transaction.consumed_offer) {
                        return Err("retest transaction has no consumed offer".into());
                    }
                    if self.last_passing.as_ref() != Some(&transaction.candidate) {
                        return Err("retest candidate differs from the checkpoint evidence".into());
                    }
                    if transaction.recovery_provenance.write_generation > self.ledger.generation {
                        return Err("recovery provenance is ahead of the checkpoint ledger".into());
                    }
                }
                if let Some(offer) = &journal.offer {
                    offer.validate()?;
                    if journal.transaction.is_some() {
                        return Err("a pending retest offer cannot coexist with a transaction".into());
                    }
                    let candidate = self.last_passing.as_ref()
                        .ok_or("a retest offer needs a candidate checkpoint")?;
                    if offer.candidate_digest != candidate.tuple.digest()
                        || offer.device_key != candidate.identity.device_key {
                        return Err("the retest offer does not match the checkpoint candidate".into());
                    }
                }
                if let Some(terminal) = &journal.terminal {
                    terminal.validate()?;
                    if journal.transaction.is_some() {
                        return Err("a retest terminal cannot coexist with a transaction".into());
                    }
                }
            },
            _ => return Err(format!("unsupported or invalid checkpoint schemaVersion {}", self.schema_version)),
        }
        match (&self.journal_run_id, &self.journal_device_key) {
            (None, None) => {}
            (Some(run), Some(device)) => {
                if run.is_empty() || run.len() > 128 || device.is_empty() || device.len() > 256 {
                    return Err("the journal association is invalid".into());
                }
            }
            _ => return Err("the journal association is incomplete".into()),
        }
        if let Some(pre_sweep) = &self.pre_sweep {
            pre_sweep.validate()?;
            if self.journal_run_id.as_deref() != Some(pre_sweep.binding.run_id.as_str()) {
                return Err("the pre-sweep record does not belong to the associated journal run".into());
            }
        }
        if let Some(checkpoint) = &self.last_passing {
            checkpoint.validate()?;
            if self.journal_run_id.as_deref() != Some(checkpoint.binding.run_id.as_str()) {
                return Err("the checkpoint does not belong to the associated journal run".into());
            }
            if checkpoint.binding.write_generation > self.ledger.generation {
                return Err("the checkpoint is ahead of the write ledger".into());
            }
            if let Some(pre_sweep) = &self.pre_sweep {
                if pre_sweep.identity != checkpoint.identity
                    || pre_sweep.binding.run_id != checkpoint.binding.run_id {
                    return Err("the checkpoint and pre-sweep record describe different work".into());
                }
            }
        }
        if let Some(pre_sweep) = &self.pre_sweep {
            if pre_sweep.binding.write_generation > self.ledger.generation {
                return Err("the pre-sweep record is ahead of the write ledger".into());
            }
        }
        if let Some(failure) = &self.last_failure {
            validate_text(&failure.reason, "failure reason")?;
            if let Some(tuple) = &failure.tuple { tuple.validate()?; }
        }
        if let Some(takeover) = &self.takeover {
            takeover.validate()?;
            if let Some(run) = &self.journal_run_id {
                if run != &takeover.run_id {
                    return Err("the takeover does not belong to the associated journal run".into());
                }
            }
        }
        self.ledger.validate()
    }

    /// Re-adopt host provenance for evidence loaded from the host-owned
    /// sidecar. This is the single trusted read path: deserialization alone
    /// never carries host authority.
    fn adopt_host_evidence(&mut self) {
        if let Some(checkpoint) = &mut self.last_passing {
            checkpoint.stability.adopt_host_source();
            checkpoint.read_before.adopt_host_source();
            checkpoint.read_after.adopt_host_source();
        }
        if let Some(transaction) = self.retest.as_mut().and_then(|journal| journal.transaction.as_mut()) {
            transaction.adopt_host_evidence();
        }
    }

    /// Whether the last passing checkpoint is still the CURRENT hardware proof
    /// (no write since it was published) or only a historical candidate.
    pub fn checkpoint_is_current(&self) -> bool {
        !self.retest.as_ref().is_some_and(|journal| journal.transaction.is_some())
            && self.last_passing.as_ref().is_some_and(|checkpoint|
            !self.ledger.has_pending()
                && checkpoint.binding.write_generation == self.ledger.generation
                && !self.ledger.unaccounted_after(checkpoint.binding.write_generation))
    }

    /// Pure restore decision. A checkpoint is a HISTORICAL candidate across
    /// later accounted writes; it is refused on identity/capability change,
    /// broken write history, a mismatched journal association or fatal policy.
    /// When no checkpoint is eligible, the pre-sweep tuple is offered as the
    /// baseline-only recovery target (never a tuned "accepted tuple").
    pub fn restore_authority(&self, identity: &CheckpointIdentity, policy_allows: bool,
        journal: Option<JournalRef<'_>>) -> RestoreAuthority {
        if self.retest.as_ref().is_some_and(|journal| journal.transaction.is_some()) {
            return RestoreAuthority::BaselineOnly { tuple: None,
                reason: "a retest transaction requires reconciliation".into() };
        }
        let baseline = |reason: &str| {
            let tuple = self.pre_sweep.as_ref()
                .filter(|record| &record.identity == identity && record.validate().is_ok())
                .map(|record| record.tuple.clone());
            RestoreAuthority::BaselineOnly { tuple, reason: reason.to_owned() }
        };
        if !policy_allows { return baseline("a fatal policy forbids restoring the accepted tuple"); }
        let Some(checkpoint) = &self.last_passing else {
            return baseline("no host-owned checkpoint was recorded");
        };
        // Complete mediation is a precondition, not an assumption: an
        // unaccounted mutation path would make every stored proof unsound.
        if !self.mediation_complete {
            return baseline("complete write mediation is not established; accepted-tuple recovery is disabled");
        }
        if checkpoint.identity != *identity { return baseline("the GPU identity or capabilities changed"); }
        if self.ledger.has_pending() { return baseline("a GPU write was dispatched and never accounted"); }
        if self.ledger.unaccounted_after(checkpoint.binding.write_generation) {
            return baseline("an unaccounted GPU mutation may have changed the tuple");
        }
        let Some(journal) = journal else { return baseline("no journal is associated with the checkpoint"); };
        if self.journal_run_id.as_deref() != Some(journal.run_id)
            || self.journal_device_key.as_deref() != Some(journal.device_key) {
            return baseline("the checkpoint does not belong to this journal run");
        }
        // A pending journal apply may have written a tuple that is not the
        // checkpoint. While it is mid-apply or crashed-pending, the accepted
        // tuple is not authority - the same state the candidate rule refuses
        // as a competing operation.
        if journal.pending {
            return baseline("the Auto-OC journal has a pending apply; the accepted tuple is not authority until it settles");
        }
        RestoreAuthority::Checkpoint {
            checkpoint: Box::new(checkpoint.clone()),
            current_proof: self.checkpoint_is_current(),
        }
    }
}

/// The journal fields the checkpoint association is validated against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalRef<'a> {
    pub run_id: &'a str,
    pub device_key: &'a str,
    pub pending: bool,
}

impl<'a> JournalRef<'a> {
    pub fn from_journal(journal: &'a auto_oc::Journal) -> Self {
        Self {
            run_id: &journal.run_id,
            device_key: &journal.device_key,
            pending: auto_oc::journal_pending(journal),
        }
    }
}

/// Read the actual journal for takeover selection. A completed record remains
/// associated; an unreadable record is not equivalent to an absent one.
/// Call only after admitted journal updates have drained and the recovery
/// write gates have been taken.
pub fn takeover_journal_association(
    store: &super::auto_oc_journal::AutoOcJournalStore,
) -> Result<Option<auto_oc::Journal>, String> {
    use super::auto_oc_journal::{inspect_pending, PendingJournal};
    match inspect_pending(store) {
        PendingJournal::Exact(journal) => Ok(Some(journal)),
        PendingJournal::None => Ok(None),
        PendingJournal::Unreadable(_) => Err("the Auto-OC journal is unreadable; recovery remains blocked".into()),
    }
}

/// The restore decision.
#[derive(Clone, Debug, PartialEq)]
pub enum RestoreAuthority {
    /// A host-proven checkpoint. `current_proof` is false when accounted
    /// writes happened later: it is still a historical restore candidate, not
    /// proof the hardware is there now.
    Checkpoint { checkpoint: Box<TuningCheckpoint>, current_proof: bool },
    /// Baseline-only recovery: no accepted tuple, optionally the pre-sweep
    /// tuple, with a fixed reason.
    BaselineOnly { tuple: Option<RawTuple>, reason: String },
}

/// A fully evidenced candidate checkpoint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TuningCheckpoint {
    pub checkpoint_id: String,
    pub rung: u32,
    pub identity: CheckpointIdentity,
    pub binding: CheckpointBinding,
    pub tuple: RawTuple,
    pub pre_sweep_digest: String,
    pub stability: StabilityWindow,
    pub read_before: ReadProvenance,
    pub read_after: ReadProvenance,
    pub created_at_ms: u64,
}

impl TuningCheckpoint {
    pub fn validate(&self) -> Result<(), String> {
        if self.checkpoint_id.is_empty() || self.checkpoint_id.len() > 128 || self.checkpoint_id.contains('\0') {
            return Err("the checkpoint id is invalid".into());
        }
        if self.rung > 10_000 { return Err("the checkpoint rung is invalid".into()); }
        self.identity.validate()?;
        self.binding.validate()?;
        self.tuple.validate()?;
        if self.pre_sweep_digest.is_empty() { return Err("the checkpoint has no pre-sweep binding".into()); }
        self.stability.validate()?;
        self.stability.qualifies(&self.identity, &self.binding, &self.tuple.retained_axes)
            .map_err(|refusal| format!("the Stability window is not qualifying: {refusal}"))?;
        for provenance in [&self.read_before, &self.read_after] {
            if !provenance.is_host()
                || !provenance.matches_binding(&self.binding)
                || provenance.axes_read != self.tuple.retained_axes
                || provenance.tuple_digest.len() != 64
                || !provenance.tuple_digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err("the checkpoint read provenance does not prove its tuple".into());
            }
        }
        // The stored tuple is the FINAL native read; the pre-window read is
        // retained audit evidence that was compared to it at qualification.
        if self.read_after.tuple_digest != self.tuple.digest() {
            return Err("the checkpoint tuple is not the final native read".into());
        }
        Ok(())
    }
}

/// Host eligibility for an explicitly requested UNVERIFIED-LKG retest.
/// Unlike the recovered-checkpoint contract this does NOT require a
/// live-window proof: the candidate is historical and the retest runs its own
/// fresh validation window. Unreadable or unresolved records block first.
pub fn retest_offer_status(checkpoint: Result<Option<CheckpointDocument>, String>,
    gates: RetestOfferGates) -> Value {
    let document = match checkpoint {
        Err(_) => return serde_json::json!({"state":"blocked","reason":"reconciliation_required"}),
        Ok(document) => document,
    };
    let Some(document) = document else {
        return serde_json::json!({"state":"unavailable","reason":"no_proven_candidate"});
    };
    if let Some(transaction) = document.retest.as_ref().and_then(|journal| journal.transaction.as_ref()) {
        return retest_phase_status(transaction.phase, transaction.restored_read.is_some());
    }
    // A settled attempt keeps its outcome until a new offer supersedes it.
    if let Some(terminal) = document.retest.as_ref().and_then(|journal| journal.terminal.as_ref()) {
        if document.last_passing.as_ref().is_some_and(|candidate|
            candidate.tuple.digest() == terminal.candidate_digest) {
            return match terminal.outcome {
                RetestTerminalOutcome::Committed => serde_json::json!({"state":"committed"}),
                RetestTerminalOutcome::Restored => serde_json::json!({"state":"restored"}),
            };
        }
    }
    let Some(candidate) = document.last_passing.as_ref() else {
        return serde_json::json!({"state":"unavailable","reason":"no_proven_candidate"});
    };
    if let Some(gate) = gates.first_unproven() {
        return serde_json::json!({"state":"blocked","reason":format!("gate_{gate}_unproven")});
    }
    let Some(offer) = document.retest.as_ref().and_then(|journal| journal.offer.as_ref()) else {
        return serde_json::json!({"state":"blocked","reason":"offer_missing"});
    };
    if offer.write_generation != document.ledger.generation
        || offer.candidate_digest != candidate.tuple.digest()
        || offer.device_key != candidate.identity.device_key {
        return serde_json::json!({"state":"stale"});
    }
    serde_json::json!({"state":"available","offerId":offer.offer_id,"revision":offer.revision})
}

/// The honest status of one durable retest phase. A reload maps the same
/// persisted phase to the same answer; nothing here claims success before the
/// committed marker exists.
pub fn retest_phase_status(phase: RetestPhase, restored_read: bool) -> Value {
    match phase {
        RetestPhase::Intent | RetestPhase::Applying | RetestPhase::Running =>
            serde_json::json!({"state":"in_progress","phase":match phase {
                RetestPhase::Intent => "intent", RetestPhase::Applying => "applying", _ => "running" }}),
        RetestPhase::CommittedSuccess => serde_json::json!({"state":"committed"}),
        RetestPhase::Restoring if restored_read =>
            serde_json::json!({"state":"recovery_blocked","reason":"restore_verified_pending_clear"}),
        RetestPhase::Restoring =>
            serde_json::json!({"state":"recovery_blocked","reason":"recovery_pending"}),
    }
}

/// Gates a retest offer must satisfy. `candidate_eligible` covers the host LKG
/// and device proof (device match, recorded VRAM equals live, fan Auto and
/// unrecorded, supported capabilities, no conflicting record). Every field
/// defaults to false.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RetestOfferGates {
    pub recovery_settled_verified: bool,
    pub pre_tuple_complete: bool,
    pub flight_free: bool,
    pub admission_proven: bool,
    pub candidate_eligible: bool,
}

impl RetestOfferGates {
    /// Facts the durable checkpoint alone can prove. Hardware identity,
    /// fan/VRAM equality, flight state and a host-issued offer are NOT
    /// derivable here and stay unproven rather than guessed.
    pub fn from_checkpoint(document: &CheckpointDocument) -> Self {
        let candidate = document.last_passing.as_ref();
        let pre_sweep = document.pre_sweep.as_ref();
        Self {
            recovery_settled_verified: document.checkpoint_is_current()
                && matches!(recovery_settlement(document, &BootJournalEvidence::None),
                    RecoverySettlement::Verified { .. }),
            pre_tuple_complete: candidate.is_some_and(|checkpoint| {
                checkpoint.tuple.validate().is_ok()
                    && pre_sweep.is_some_and(|record| record.identity == checkpoint.identity
                        && record.tuple.retained_axes == checkpoint.tuple.retained_axes
                        && record.tuple.validate().is_ok())
            }),
            flight_free: false,
            // Established by the Phase 2 fake tests, not a renderer input.
            admission_proven: true,
            candidate_eligible: false,
        }
    }

    /// True only when every gate is proven; issuing an offer requires it.
    pub fn all_proven(self) -> bool { self.first_unproven().is_none() }

    fn first_unproven(self) -> Option<&'static str> {
        if !self.recovery_settled_verified { return Some("recoverySettledVerified"); }
        if !self.pre_tuple_complete { return Some("preTupleComplete"); }
        if !self.flight_free { return Some("flightFree"); }
        if !self.admission_proven { return Some("admissionProven"); }
        if !self.candidate_eligible { return Some("candidateEligible"); }
        None
    }
}

/// Native facts one retest candidate must prove at click time. Every field is
/// a host read or a host-derived comparison; the renderer supplies none of it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RetestEligibility {
    /// The checkpoint device key still resolves to exactly one physical row.
    pub device_match: bool,
    /// The live capability fingerprint equals the one the candidate recorded.
    pub cap_fingerprint_match: bool,
    /// The live fan mode; only `auto` is a safe retest baseline.
    pub fan_mode: Option<String>,
    /// The VRAM value recorded in the LKG tuple.
    pub recorded_vram: Option<f64>,
    /// The live VRAM value read for the same identity.
    pub live_vram: Option<f64>,
    /// The LKG tuple is structurally valid.
    pub lkg_valid: bool,
}

/// Why a retest candidate is not eligible. This is a fixed host vocabulary,
/// never renderer text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetestBlock {
    NoProvenCandidate,
    DeviceUnavailable,
    CapabilityChanged,
    FanNotAuto,
    VramUnreadable,
    VramChanged,
}

impl RetestBlock {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoProvenCandidate => "no-proven-candidate",
            Self::DeviceUnavailable => "device-unavailable",
            Self::CapabilityChanged => "capability-changed",
            Self::FanNotAuto => "fan-not-auto",
            Self::VramUnreadable => "vram-unreadable",
            Self::VramChanged => "vram-changed",
        }
    }

    /// The typed bridge status reason for this refusal.
    pub fn reason(self) -> &'static str {
        match self {
            Self::NoProvenCandidate => "no_proven_candidate",
            Self::DeviceUnavailable => "device_unavailable",
            Self::CapabilityChanged | Self::FanNotAuto
                | Self::VramUnreadable | Self::VramChanged => "authority_unproven",
        }
    }
}

/// The VRAM comparison retest uses. The recorded tuple and the live state are
/// the same driver value in the same unit, so they compare with the tiny float
/// tolerance every other tuple read uses.
pub const RETEST_VRAM_TOLERANCE: f64 = 1e-6;

/// Decide whether one LKG candidate may be retested on the card that is
/// present now. Every fact is separate so a refusal names the one that failed;
/// the order is the order the host proves them.
pub fn retest_candidate_eligibility(facts: &RetestEligibility) -> Result<(), RetestBlock> {
    if !facts.lkg_valid { return Err(RetestBlock::NoProvenCandidate); }
    if !facts.device_match { return Err(RetestBlock::DeviceUnavailable); }
    if !facts.cap_fingerprint_match { return Err(RetestBlock::CapabilityChanged); }
    if facts.fan_mode.as_deref() != Some("auto") { return Err(RetestBlock::FanNotAuto); }
    match (facts.recorded_vram, facts.live_vram) {
        // No VRAM control on either side: nothing to compare, nothing to write.
        (None, None) => Ok(()),
        (Some(recorded), Some(live)) => {
            if !recorded.is_finite() || !live.is_finite() { return Err(RetestBlock::VramUnreadable); }
            if (recorded - live).abs() <= RETEST_VRAM_TOLERANCE { Ok(()) } else { Err(RetestBlock::VramChanged) }
        }
        // One side missing cannot prove equality.
        _ => Err(RetestBlock::VramUnreadable),
    }
}

/// What a boot reconciliation knows about the Auto-OC journal beside a retest
/// record. A pending or unreadable journal is never overruled by a retest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BootJournalEvidence {
    None,
    /// A pending journal still owns the card; its recovery must settle first.
    Pending { run_id: Option<String> },
    /// A settled journal is still present and names a run.
    Settled { run_id: Option<String> },
    Unreadable,
}

/// The durable retest transaction projected for a boot decision.
#[derive(Clone, Debug, PartialEq)]
pub struct BootRetestTransaction {
    pub run_id: String,
    pub phase: RetestPhase,
    pub restored_read: bool,
    pub pre_tuple: RawTuple,
    /// The checkpoint device key still resolves to one physical adapter.
    pub device_match: bool,
}

/// Everything boot inspected before deciding what to do with a retest record.
#[derive(Clone, Debug, PartialEq)]
pub struct BootRetestEvidence {
    /// False when the checkpoint sidecar exists but cannot be read/validated.
    pub document_readable: bool,
    pub transaction: Option<BootRetestTransaction>,
    pub journal: BootJournalEvidence,
    /// An unresolved takeover record owns the same evidence.
    pub takeover_blocks: bool,
}

/// Why boot will not act on a retest record. The record is preserved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootRetestBlock {
    Unreadable,
    Conflict,
    DeviceMismatch,
    AmbiguousRestore,
}

impl BootRetestBlock {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unreadable => "retest-record-unreadable",
            Self::Conflict => "retest-recovery-conflict",
            Self::DeviceMismatch => "retest-device-mismatch",
            Self::AmbiguousRestore => "retest-restore-ambiguous",
        }
    }
}

/// What boot may do with the inspected retest record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootRetestAction {
    Nothing,
    /// Uncommitted work: restore the recorded pre-tuple and settle.
    RestorePreTuple,
    /// Already committed or verified-restored: clear only the exact record.
    ClearCommitted,
    Block(BootRetestBlock),
}

/// Decide the boot action without touching hardware. Precedence is evidence
/// first: an unreadable record, an unresolved journal or takeover, then the
/// transaction's own state. Nothing is guessed.
pub fn boot_retest_action(evidence: &BootRetestEvidence) -> BootRetestAction {
    if !evidence.document_readable || evidence.journal == BootJournalEvidence::Unreadable {
        return BootRetestAction::Block(BootRetestBlock::Unreadable);
    }
    // No retest record: the journal (and any takeover) owns its own recovery.
    let Some(transaction) = evidence.transaction.as_ref() else { return BootRetestAction::Nothing };
    // A pending journal beside a retest record is a conflict: neither recovery
    // may write before someone decides which record is authoritative.
    if matches!(evidence.journal, BootJournalEvidence::Pending { .. }) {
        return BootRetestAction::Block(BootRetestBlock::Conflict);
    }
    if evidence.takeover_blocks {
        return BootRetestAction::Block(BootRetestBlock::Conflict);
    }
    if !transaction.device_match {
        return BootRetestAction::Block(BootRetestBlock::DeviceMismatch);
    }
    if let BootJournalEvidence::Settled { run_id: Some(run_id) } = &evidence.journal {
        // A settled journal for another run is an old record that must not
        // overwrite this candidate; keep both and require reconciliation.
        if run_id != &transaction.run_id {
            return BootRetestAction::Block(BootRetestBlock::Conflict);
        }
    }
    match transaction.phase {
        RetestPhase::CommittedSuccess => BootRetestAction::ClearCommitted,
        // The restore was already verified but its clear did not land: clear
        // the exact record, never restore again.
        RetestPhase::Restoring if transaction.restored_read => BootRetestAction::ClearCommitted,
        RetestPhase::Intent | RetestPhase::Applying | RetestPhase::Running
            | RetestPhase::Restoring => BootRetestAction::RestorePreTuple,
    }
}

/// Durable evidence that the interruption behind a checkpoint was actually
/// settled by a host recovery. Only records can prove it; the candidate is
/// never used to synthesize an outcome or a target digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecoverySettlement {
    /// No recovery record and no baseline to prove one.
    Absent,
    /// The journal still owns the card, or a takeover is unresolved.
    Pending,
    /// A takeover exists but its restore failed or was never recorded.
    Failed,
    /// The records name different runs, devices or authorities.
    Mismatched,
    /// A verified host recovery, with the target it actually proved.
    Verified { kind: RecoveryKind, run_id: Option<String>, device_key: String, target_digest: String },
}

/// Project the durable recovery evidence. A pending or unreadable journal is
/// never overruled, and a takeover needs its own verified restore report.
pub fn recovery_settlement(document: &CheckpointDocument,
    journal: &BootJournalEvidence) -> RecoverySettlement {
    if matches!(journal, BootJournalEvidence::Unreadable | BootJournalEvidence::Pending { .. }) {
        return RecoverySettlement::Pending;
    }
    let candidate = document.last_passing.as_ref();
    if let BootJournalEvidence::Settled { run_id: Some(run_id) } = journal {
        if document.journal_run_id.as_deref().is_some_and(|associated| associated != run_id) {
            return RecoverySettlement::Mismatched;
        }
    }
    if let Some(takeover) = &document.takeover {
        if takeover.blocks_tuning() { return RecoverySettlement::Pending; }
        let Some(recovery) = takeover.recovery.as_ref() else { return RecoverySettlement::Failed };
        if !recovery.verified { return RecoverySettlement::Failed; }
        let Some(candidate) = candidate else { return RecoverySettlement::Mismatched };
        if document.journal_run_id.as_ref().is_some_and(|run| run != &takeover.run_id) {
            return RecoverySettlement::Mismatched;
        }
        // The target digest is the one the recorded recovery authority proved,
        // never the candidate supplied by the request.
        let target_digest = match recovery.authority.as_str() {
            "checkpoint" => candidate.tuple.digest(),
            "pre-sweep-baseline" => match document.pre_sweep.as_ref()
                .filter(|pre| pre.identity == candidate.identity) {
                Some(pre) => pre.tuple.digest(),
                None => return RecoverySettlement::Mismatched,
            },
            _ => return RecoverySettlement::Mismatched,
        };
        return RecoverySettlement::Verified {
            kind: RecoveryKind::Takeover, run_id: Some(takeover.run_id.clone()),
            device_key: candidate.identity.device_key.clone(), target_digest,
        };
    }
    let Some(candidate) = candidate else { return RecoverySettlement::Absent };
    let Some(pre_sweep) = document.pre_sweep.as_ref() else { return RecoverySettlement::Absent };
    if pre_sweep.identity != candidate.identity { return RecoverySettlement::Mismatched; }
    RecoverySettlement::Verified {
        kind: RecoveryKind::Journal, run_id: document.journal_run_id.clone(),
        device_key: candidate.identity.device_key.clone(), target_digest: pre_sweep.tuple.digest(),
    }
}

/// What a failed `begin_retest` replacement actually left behind.
///
/// The whole-document replace can succeed and still return an error, so the
/// record - never the error - decides. The caller must keep ownership until
/// this is known.
#[derive(Clone, Debug)]
pub enum RetestIntentWrite {
    /// The exact pre-call record is still there: nothing was written.
    Unchanged,
    /// The one-shot intent is durable in its Intent phase.
    Recorded(InspectedCheckpoint),
    /// The record changed in a way this call cannot reconcile.
    Uncertain,
}

/// Everything the host observed for one candidate rung. Constructed natively;
/// the renderer supplies none of it.
#[derive(Clone, Debug, PartialEq)]
pub struct CandidateObservation {
    pub checkpoint_id: String,
    pub rung: u32,
    pub identity: CheckpointIdentity,
    pub binding: CheckpointBinding,
    pub expected: RawTuple,
    pub read_before: RawTuple,
    pub read_after: RawTuple,
    pub before: ReadProvenance,
    pub after: ReadProvenance,
    pub stability: StabilityWindow,
    pub events: Vec<InterveningEvent>,
    pub created_at_ms: u64,
}

/// Decide whether one candidate may become a checkpoint.
///
/// Publish only when: the host classifier reports a qualifying pass with the
/// required coverage; device/run/session/write generation match throughout;
/// both complete reads match the tuple and each other in native units; and no
/// write, device change, reset, unknown mutation, timeout or competing
/// operation intervened.
pub fn qualify_candidate(observation: CandidateObservation, ledger: &WriteLedger)
    -> Result<TuningCheckpoint, CheckpointRefusal> {
    observation.expected.validate().map_err(|_| CheckpointRefusal::IncompleteTuple)?;
    observation.read_before.validate().map_err(|_| CheckpointRefusal::IncompleteTuple)?;
    observation.read_after.validate().map_err(|_| CheckpointRefusal::IncompleteTuple)?;
    observation.identity.validate().map_err(|_| CheckpointRefusal::IdentityChanged)?;
    observation.binding.validate().map_err(|_| CheckpointRefusal::BindingStale)?;
    if !observation.read_before.matches(&observation.expected)
        || !observation.read_after.matches(&observation.expected)
        || !observation.read_after.matches(&observation.read_before) {
        return Err(CheckpointRefusal::ReadMismatch);
    }
    for provenance in [&observation.before, &observation.after] {
        if !provenance.is_host() {
            return Err(CheckpointRefusal::StabilityNotHostSourced);
        }
        if !provenance.matches_binding(&observation.binding) {
            return Err(CheckpointRefusal::BindingStale);
        }
        if provenance.axes_read != observation.expected.retained_axes {
            return Err(CheckpointRefusal::IncompleteTuple);
        }
    }
    // Each provenance must describe its own complete read; the reads
    // themselves were compared above in native units.
    if observation.before.tuple_digest != observation.read_before.digest()
        || observation.after.tuple_digest != observation.read_after.digest() {
        return Err(CheckpointRefusal::ReadMismatch);
    }
    observation.stability.qualifies(&observation.identity, &observation.binding,
        &observation.expected.retained_axes)?;
    // Explicit intervening evidence is the most specific refusal, so it wins
    // over the ledger's derived staleness.
    if let Some(event) = observation.events.first() { return Err(event.refusal()); }
    if ledger.has_pending() { return Err(CheckpointRefusal::WritePending); }
    if ledger.unaccounted_after(observation.binding.write_generation) {
        return Err(CheckpointRefusal::UnaccountedMutation);
    }
    if ledger.generation != observation.binding.write_generation {
        return Err(CheckpointRefusal::BindingStale);
    }
    Ok(TuningCheckpoint {
        checkpoint_id: observation.checkpoint_id,
        rung: observation.rung,
        identity: observation.identity,
        binding: observation.binding,
        // The final native read is the tuple a restore would write.
        tuple: observation.read_after,
        pre_sweep_digest: String::new(),
        stability: observation.stability,
        read_before: observation.before,
        read_after: observation.after,
        created_at_ms: observation.created_at_ms,
    })
}

/// The host Stability runner seam: an implementation starts and observes one
/// native window for the given identity/binding/axes. The returned window must
/// carry host provenance; `qualify_candidate` refuses anything else.
pub trait StabilityWindowRunner {
    fn run_qualifying_window(&mut self, identity: &CheckpointIdentity,
        binding: &CheckpointBinding, required_axes: &BTreeSet<Axis>)
        -> Result<StabilityWindow, String>;
}

/// Read -> start/observe Stability -> re-read -> qualify, using the persisted
/// write ledger as the intervening-write evidence source. This is the native
/// per-candidate sequence; it never trusts a window the runner did not observe
/// and never publishes a checkpoint the reads do not prove.
pub fn run_candidate(store: &TuningCheckpointStore, reader: &mut dyn TupleReader,
    windows: &mut dyn StabilityWindowRunner, identity: &CheckpointIdentity,
    binding: &CheckpointBinding, rung: u32, checkpoint_id: &str, at_ms: u64)
    -> Result<TuningCheckpoint, CheckpointRefusal> {
    let read_before = reader.read_complete_tuple().map_err(|_| CheckpointRefusal::IncompleteTuple)?;
    read_before.validate().map_err(|_| CheckpointRefusal::IncompleteTuple)?;
    let document = store.current().map_err(|_| CheckpointRefusal::Corrupt)?;
    if document.ledger.generation != binding.write_generation {
        return Err(CheckpointRefusal::BindingStale);
    }
    let before = ReadProvenance::host(&read_before, binding, at_ms);
    let stability = windows.run_qualifying_window(identity, binding, &read_before.retained_axes)
        .map_err(|_| CheckpointRefusal::StabilityNotQualifying)?;
    let read_after = reader.read_complete_tuple().map_err(|_| CheckpointRefusal::IncompleteTuple)?;
    let after = ReadProvenance::host(&read_after, binding, at_ms);
    let document_after = store.current().map_err(|_| CheckpointRefusal::Corrupt)?;
    let mut events = Vec::new();
    if document_after.ledger.generation != binding.write_generation {
        events.push(InterveningEvent::Write { generation: document_after.ledger.generation });
    }
    if document_after.ledger.has_pending() {
        events.push(InterveningEvent::CompetingOperation);
    }
    if document_after.ledger.unaccounted_after(binding.write_generation) {
        events.push(InterveningEvent::UnknownMutation);
    }
    let mut checkpoint = qualify_candidate(CandidateObservation {
        checkpoint_id: checkpoint_id.to_owned(), rung,
        identity: identity.clone(), binding: binding.clone(),
        expected: read_before.clone(), read_before, read_after,
        before, after, stability, events, created_at_ms: at_ms,
    }, &document_after.ledger)?;
    checkpoint.pre_sweep_digest = document_after.pre_sweep.as_ref()
        .map(|record| record.tuple_digest.clone()).unwrap_or_default();
    Ok(checkpoint)
}

/// The fixed-root checkpoint store. The `Mutex` serializes the
/// read-decide-write sequences of this process; `SidecarFile` serializes each
/// transaction and performs the atomic replace.
pub struct TuningCheckpointStore {
    file: SidecarFile,
    lock: Mutex<()>,
}

/// Exact validated document as read, including presence and all JSON fields.
/// The raw comparison token is private and cannot be forged by a caller.
#[derive(Clone, Debug)]
pub struct InspectedCheckpoint {
    raw: Value,
    pub document: CheckpointDocument,
}

/// One write request. `binding` is the caller's view; it must carry the
/// ledger's current generation or the write is refused as stale/competing.
#[derive(Clone, Debug)]
pub struct BeginWriteRequest {
    pub axes: BTreeSet<Axis>,
    pub target: RawTuple,
    pub reason: String,
    pub binding: CheckpointBinding,
    pub at_ms: u64,
}

impl TuningCheckpointStore {
    pub fn new(root: PathBuf) -> Result<Self, String> {
        Ok(Self { file: SidecarFile::new(root, Sidecar::TuningCheckpoint)?, lock: Mutex::new(()) })
    }

    pub fn path(&self) -> PathBuf { self.file.path() }

    fn guard(&self) -> Result<std::sync::MutexGuard<'_, ()>, String> {
        self.lock.lock().map_err(|_| "the checkpoint lock was poisoned".to_owned())
    }

    fn parse(previous: Option<Value>) -> Result<CheckpointDocument, String> {
        let Some(previous) = previous else { return Ok(CheckpointDocument::default()); };
        if previous.get("schemaVersion").and_then(Value::as_u64) == Some(RETEST_CHECKPOINT_SCHEMA_VERSION) {
            let object = previous.as_object().ok_or("invalid schema-2 checkpoint")?;
            for name in ["schemaVersion", "journalRunId", "journalDeviceKey", "mediationComplete",
                "preSweep", "lastPassing", "lastFailure", "ledger", "takeover", "retest"] {
                if !object.contains_key(name) { return Err(format!("schema-2 checkpoint lacks {name}")); }
            }
            let retest = object.get("retest").and_then(Value::as_object).ok_or("invalid retest journal")?;
            for name in ["transaction", "consumedOffers"] {
                if !retest.contains_key(name) { return Err(format!("retest journal lacks {name}")); }
            }
            if let Some(transaction) = retest.get("transaction").filter(|value| !value.is_null()) {
                let transaction = transaction.as_object().ok_or("invalid retest transaction")?;
                for name in ["transactionId", "consumedOffer", "candidate", "recoveryProvenance", "runBinding", "preTuple",
                    "preRead", "phase", "committedSuccess", "restoredTuple", "restoredRead"] {
                    if !transaction.contains_key(name) { return Err(format!("retest transaction lacks {name}")); }
                }
                let recovery = transaction.get("recoveryProvenance").and_then(Value::as_object)
                    .ok_or("invalid recovery provenance")?;
                for name in ["recoveryKind", "recoveryRunId", "recoveryOutcome", "verifiedTargetDigest",
                    "deviceKey", "hostSessionId", "hostSessionEpoch", "writeGeneration"] {
                    if !recovery.contains_key(name) { return Err(format!("recovery provenance lacks {name}")); }
                }
            }
        }
        let mut document: CheckpointDocument = serde_json::from_value(previous)
            .map_err(|error| format!("the tuning checkpoint has an invalid format: {error}"))?;
        // The sidecar is host-owned, so this read path may adopt its evidence
        // as host authority. A value deserialized anywhere else keeps none.
        document.adopt_host_evidence();
        document.validate()?;
        Ok(document)
    }

    fn parse_for_mutation(previous: Option<Value>) -> Result<CheckpointDocument, String> {
        let document = Self::parse(previous)?;
        if document.retest.as_ref().is_some_and(|journal| journal.transaction.is_some()) {
            return Err("a retest transaction is unresolved; reconciliation required".into());
        }
        Ok(document)
    }

    /// The parsed document, or `None` when the sidecar is absent. `Err` when
    /// it exists but cannot be read or validated - callers must never rewrite
    /// it in that case.
    pub fn read(&self) -> Result<Option<CheckpointDocument>, String> {
        let _guard = self.guard()?;
        self.file.read()?.map(|value| Self::parse(Some(value))).transpose()
    }

    /// The document with a default when absent (still `Err` when unreadable).
    pub fn current(&self) -> Result<CheckpointDocument, String> {
        Ok(self.read()?.unwrap_or_default())
    }

    pub fn inspect_retest_document(&self) -> Result<InspectedCheckpoint, String> {
        let _guard = self.guard()?;
        let raw = self.file.read()?.ok_or("checkpoint is absent; reconciliation required")?;
        let document = Self::parse(Some(raw.clone()))?;
        Ok(InspectedCheckpoint { raw, document })
    }

    /// Migrate only the exact inspected schema-1 document. A failed or
    /// uncertain replacement is an error and does not authorize retest.
    pub fn migrate_retest_schema(&self, inspected: &InspectedCheckpoint) -> Result<InspectedCheckpoint, String> {
        let _guard = self.guard()?;
        self.file.transaction(|previous| {
            let mut document = Self::parse(previous.clone())?;
            if previous.as_ref() != Some(&inspected.raw) {
                return Err("checkpoint changed; reconciliation required".into());
            }
            if document.schema_version != CHECKPOINT_SCHEMA_VERSION {
                return Err("checkpoint is not schema 1".into());
            }
            document.schema_version = RETEST_CHECKPOINT_SCHEMA_VERSION;
            document.retest = Some(RetestJournal {
                transaction: None, consumed_offers: Vec::new(), offer: None, terminal: None,
            });
            document.validate()?;
            let raw = serde_json::to_value(&document).map_err(|error| error.to_string())?;
            Ok((raw.clone(), InspectedCheckpoint { raw, document }))
        })
    }

    fn update_retest(&self, inspected: &InspectedCheckpoint,
        update: impl FnOnce(&mut CheckpointDocument) -> Result<(), String>) -> Result<InspectedCheckpoint, String> {
        let _guard = self.guard()?;
        self.file.transaction(|previous| {
            let mut document = Self::parse(previous.clone())?;
            if previous.as_ref() != Some(&inspected.raw) {
                return Err("checkpoint changed; reconciliation required".into());
            }
            if document.schema_version != RETEST_CHECKPOINT_SCHEMA_VERSION {
                return Err("checkpoint must be migrated before retest".into());
            }
            update(&mut document)?;
            document.validate()?;
            let raw = serde_json::to_value(&document).map_err(|error| error.to_string())?;
            Ok((raw.clone(), InspectedCheckpoint { raw, document }))
        })
    }

    /// Persist a host-generated offer bound to the candidate, device,
    /// recovery evidence and write generation. Re-issuing the same offer is a
    /// no-op that returns the identical record; a different one is refused
    /// until it is reconciled or consumed.
    pub fn issue_retest_offer(&self, inspected: &InspectedCheckpoint, gates: RetestOfferGates)
        -> Result<InspectedCheckpoint, String> {
        if let Some(gate) = gates.first_unproven() {
            return Err(format!("gate_{gate}_unproven"));
        }
        self.update_retest(inspected, |document| {
            if document.retest.as_ref().and_then(|journal| journal.transaction.as_ref()).is_some() {
                return Err("a retest transaction is pending".into());
            }
            let candidate = document.last_passing.as_ref().ok_or("no retest candidate")?;
            let digest = candidate.tuple.digest();
            let offer = RetestOffer {
                offer_id: RetestOffer::id_for(candidate),
                revision: format!("generation-{}", document.ledger.generation),
                device_key: candidate.identity.device_key.clone(),
                candidate_digest: digest,
                recovery_digest: candidate.pre_sweep_digest.clone(),
                write_generation: document.ledger.generation,
            };
            let journal = document.retest.as_mut().ok_or("missing retest journal")?;
            match &journal.offer {
                Some(existing) if existing == &offer => Ok(()),
                Some(_) => Err("a different retest offer already exists; reconcile it".into()),
                // A new offer supersedes the previous attempt's terminal
                // marker, which belonged to an older candidate or generation.
                None => { journal.terminal = None; journal.offer = Some(offer); Ok(()) }
            }
        })
    }

    /// Persist the one-shot intent, including a fresh complete native read,
    /// before the caller may start retest work. This storage API alone does
    /// not grant admission or establish live-window proof.
    pub fn begin_retest(&self, inspected: &InspectedCheckpoint, transaction_id: &str,
        offer_id: &str, revision: &str, binding: &CheckpointBinding,
        recovery_provenance: &RetestRecoveryProvenance, reader: &mut dyn TupleReader,
        read_at_ms: u64) -> Result<InspectedCheckpoint, String> {
        let tuple = reader.read_complete_tuple()?;
        tuple.validate()?;
        binding.validate()?;
        let read = ReadProvenance::host(&tuple, binding, read_at_ms);
        self.update_retest(inspected, |document| {
            if document.ledger.has_pending() || document.ledger.generation != binding.write_generation {
                return Err("checkpoint write generation changed; reconciliation required".into());
            }
            if document.takeover.as_ref().is_some_and(|takeover| takeover.blocks_tuning()) {
                return Err("a takeover blocks retest".into());
            }
            if let Some(pending) = document.retest.as_ref().and_then(|journal| journal.offer.as_ref()) {
                if pending.offer_id != offer_id || pending.revision != revision
                    || pending.write_generation != document.ledger.generation {
                    return Err("retest offer is stale; refresh status".into());
                }
            }
            let candidate = document.last_passing.clone().ok_or("no retest candidate")?;
            let journal = document.retest.as_mut().ok_or("missing retest journal")?;
            let offer = ConsumedOffer { offer_id: offer_id.into(), revision: revision.into() };
            if journal.transaction.is_some() || journal.consumed_offers.contains(&offer) {
                return Err("retest is pending or offer already consumed".into());
            }
            if journal.consumed_offers.len() >= 1024 { return Err("retest offer history is full".into()); }
            journal.consumed_offers.push(offer.clone());
            // The offer is consumed in the same atomic replacement that records
            // the intent; a duplicate request can never consume it twice.
            journal.offer = None;
            journal.transaction = Some(RetestTransaction {
                transaction_id: transaction_id.into(), consumed_offer: offer, candidate,
                recovery_provenance: recovery_provenance.clone(),
                run_binding: binding.clone(), pre_tuple: tuple, pre_read: read,
                phase: RetestPhase::Intent, committed_success: false,
                restored_tuple: None, restored_read: None,
            });
            Ok(())
        })
    }

    /// Classify a failed `begin_retest` replacement while ownership is held.
    pub fn classify_retest_intent_after_error(&self,
        before: &CheckpointDocument, offer_id: &str, revision: &str) -> RetestIntentWrite {
        match self.inspect_retest_document() {
            Err(_) => RetestIntentWrite::Uncertain,
            Ok(current) => match current.document.retest.as_ref()
                .and_then(|journal| journal.transaction.as_ref()) {
                Some(transaction) if transaction.phase == RetestPhase::Intent
                    && transaction.consumed_offer.offer_id == offer_id
                    && transaction.consumed_offer.revision == revision =>
                    RetestIntentWrite::Recorded(current),
                Some(_) => RetestIntentWrite::Uncertain,
                None if &current.document == before => RetestIntentWrite::Unchanged,
                None => RetestIntentWrite::Uncertain,
            },
        }
    }

    pub fn transition_retest(&self, inspected: &InspectedCheckpoint, phase: RetestPhase)
        -> Result<InspectedCheckpoint, String> {
        self.update_retest(inspected, |document| {
            let transaction = document.retest.as_mut().and_then(|journal| journal.transaction.as_mut())
                .ok_or("no retest transaction")?;
            let allowed = matches!((transaction.phase, phase),
                (RetestPhase::Intent, RetestPhase::Applying | RetestPhase::Restoring)
                | (RetestPhase::Applying, RetestPhase::Running | RetestPhase::Restoring)
                | (RetestPhase::Running, RetestPhase::CommittedSuccess | RetestPhase::Restoring));
            if !allowed { return Err("illegal retest transition".into()); }
            transaction.phase = phase;
            transaction.committed_success = phase == RetestPhase::CommittedSuccess;
            Ok(())
        })
    }

    /// Record a fresh complete host read after restoring the pre-retest tuple.
    pub fn verify_retest_restore(&self, inspected: &InspectedCheckpoint,
        reader: &mut dyn TupleReader, read_at_ms: u64) -> Result<InspectedCheckpoint, String> {
        let tuple = reader.read_complete_tuple()?;
        self.update_retest(inspected, |document| {
            let transaction = document.retest.as_mut().and_then(|journal| journal.transaction.as_mut())
                .ok_or("no retest transaction")?;
            if transaction.phase != RetestPhase::Restoring { return Err("retest is not restoring".into()); }
            transaction.restored_read = Some(ReadProvenance::host(&tuple, &transaction.run_binding, read_at_ms));
            transaction.restored_tuple = Some(tuple);
            Ok(())
        })
    }

    pub fn clear_retest(&self, inspected: &InspectedCheckpoint) -> Result<InspectedCheckpoint, String> {
        self.update_retest(inspected, |document| {
            let journal = document.retest.as_mut().ok_or("missing retest journal")?;
            let transaction = journal.transaction.as_ref().ok_or("no retest transaction")?;
            if transaction.phase != RetestPhase::CommittedSuccess
                && !(transaction.phase == RetestPhase::Restoring && transaction.restored_read.is_some()) {
                return Err("retest is not durably settled".into());
            }
            journal.transaction = None;
            Ok(())
        })
    }

    /// Clear a settled transaction and KEEP its authoritative outcome. The
    /// marker is written in the same atomic replacement that removes the
    /// transaction, so a status read can report the real result instead of
    /// `consumed`. It never changes what the phase already proved.
    pub fn clear_retest_with_terminal(&self, inspected: &InspectedCheckpoint,
        outcome: RetestTerminalOutcome, at_ms: u64) -> Result<InspectedCheckpoint, String> {
        self.update_retest(inspected, |document| {
            let journal = document.retest.as_mut().ok_or("missing retest journal")?;
            let transaction = journal.transaction.as_ref().ok_or("no retest transaction")?;
            let settled = match outcome {
                RetestTerminalOutcome::Committed => transaction.phase == RetestPhase::CommittedSuccess,
                RetestTerminalOutcome::Restored => transaction.phase == RetestPhase::Restoring
                    && transaction.restored_read.is_some(),
            };
            if !settled { return Err("retest is not durably settled for that outcome".into()); }
            let terminal = RetestTerminal {
                outcome,
                candidate_digest: transaction.candidate.tuple.digest(),
                offer_id: transaction.consumed_offer.offer_id.clone(),
                at_ms,
            };
            terminal.validate()?;
            journal.transaction = None;
            journal.terminal = Some(terminal);
            Ok(())
        })
    }

    /// Persist the success marker and prove it by an exact-record read-back.
    /// An uncertain or failed replacement is an error: the caller must not
    /// report retest success from it.
    pub fn commit_retest_success(&self, inspected: &InspectedCheckpoint)
        -> Result<InspectedCheckpoint, String> {
        let committed = self.transition_retest(inspected, RetestPhase::CommittedSuccess)?;
        let observed = self.inspect_retest_document()?;
        let marker = observed.document.retest.as_ref()
            .and_then(|journal| journal.transaction.as_ref())
            .is_some_and(|transaction| transaction.committed_success
                && transaction.phase == RetestPhase::CommittedSuccess);
        if !marker || observed.raw != committed.raw || observed.document != committed.document {
            return Err("the committed retest marker could not be verified".into());
        }
        Ok(committed)
    }

    /// Settle a restored retest: persist and verify a fresh complete host read
    /// of the pre-retest tuple, then clear the transaction. Any mismatch keeps
    /// the restoring evidence instead of claiming a restore.
    pub fn settle_retest_restore(&self, inspected: &InspectedCheckpoint,
        reader: &mut dyn TupleReader, read_at_ms: u64) -> Result<InspectedCheckpoint, String> {
        let pre = inspected.document.retest.as_ref()
            .and_then(|journal| journal.transaction.as_ref())
            .map(|transaction| transaction.pre_tuple.clone())
            .ok_or("no retest transaction")?;
        let verified = self.verify_retest_restore(inspected, reader, read_at_ms)?;
        let restored = verified.document.retest.as_ref()
            .and_then(|journal| journal.transaction.as_ref())
            .and_then(|transaction| transaction.restored_tuple.as_ref())
            .ok_or("the restored retest read was not recorded")?;
        if !restored.matches(&pre) { return Err("the restored tuple is not the pre-retest tuple".into()); }
        let cleared = self.clear_retest_with_terminal(&verified, RetestTerminalOutcome::Restored, read_at_ms)?;
        if self.inspect_retest_document()?.raw != cleared.raw {
            return Err("the cleared retest record could not be verified".into());
        }
        Ok(cleared)
    }

    /// Record the complete pre-sweep tuple before the first sweep write. If
    /// this returns `Err`, the caller MUST refuse to start a sweep that would
    /// require native recovery.
    pub fn capture_pre_sweep(&self, identity: &CheckpointIdentity, binding: &CheckpointBinding,
        tuple: &RawTuple, read_at_ms: u64) -> Result<PreSweepRecord, String> {
        identity.validate()?;
        binding.validate()?;
        tuple.validate()?;
        let _guard = self.guard()?;
        self.file.transaction_optional(|previous| {
            let mut document = Self::parse_for_mutation(previous)?;
            if document.ledger.has_pending() {
                return Err("cannot capture a pre-sweep tuple while a GPU write is dispatched".into());
            }
            if binding.write_generation != document.ledger.generation {
                return Err("the pre-sweep binding is not the current write generation".into());
            }
            if let Some(existing) = &document.pre_sweep {
                if existing.binding.run_id == binding.run_id && existing.tuple_digest == tuple.digest() {
                    return Ok((None, existing.clone()));
                }
                return Err("a pre-sweep tuple is already recorded; evidence is never overwritten".into());
            }
            match (&document.journal_run_id, &document.journal_device_key) {
                (None, None) => {
                    document.journal_run_id = Some(binding.run_id.clone());
                    document.journal_device_key = Some(identity.device_key.clone());
                }
                (Some(run), Some(device)) if run == &binding.run_id && device == &identity.device_key => {}
                _ => return Err("the pre-sweep tuple does not belong to the associated journal run".into()),
            }
            let record = PreSweepRecord {
                identity: identity.clone(), binding: binding.clone(), tuple: tuple.clone(),
                tuple_digest: tuple.digest(), read_at_ms,
            };
            document.pre_sweep = Some(record.clone());
            Ok((Some(serde_json::to_value(&document).map_err(|error| error.to_string())?), record))
        })
    }

    /// Persist a write intent and advance the generation BEFORE the mutation is
    /// dispatched. From this point the previous proof is no longer current.
    pub fn begin_write(&self, request: BeginWriteRequest) -> Result<WriteIntent, String> {
        request.binding.validate()?;
        validate_text(&request.reason, "write intent reason")?;
        if request.axes.is_empty() || request.target.retained_axes != request.axes {
            return Err("the write intent target does not match its axes".into());
        }
        request.target.validate()?;
        let _guard = self.guard()?;
        self.file.transaction_optional(|previous| {
            let mut document = Self::parse_for_mutation(previous)?;
            if let Some(pending) = &document.ledger.pending {
                return Err(format!("a GPU write (generation {}) is already dispatched", pending.generation));
            }
            // Structural guarantee, not caller discipline: the complete
            // pre-sweep baseline is captured before the first write, and it
            // must belong to the run this write is bound to.
            let Some(pre_sweep) = &document.pre_sweep else {
                return Err("no pre-sweep tuple was captured; refusing to dispatch a GPU write".into());
            };
            if pre_sweep.binding.run_id != request.binding.run_id {
                return Err("the pre-sweep capture belongs to another run".into());
            }
            if request.binding.write_generation != document.ledger.generation {
                return Err("the write request is stale; another write advanced the generation".into());
            }
            let generation = document.ledger.generation.checked_add(1)
                .ok_or("the write generation is exhausted")?;
            let intent = WriteIntent {
                generation, axes: request.axes, target: request.target, reason: request.reason,
                started_at_ms: request.at_ms,
                binding: CheckpointBinding { write_generation: generation, ..request.binding },
            };
            document.ledger.generation = generation;
            document.ledger.pending = Some(intent.clone());
            Ok((Some(serde_json::to_value(&document).map_err(|error| error.to_string())?), intent))
        })
    }

    /// Account for a dispatched write. The intent must still be the pending
    /// one: a mismatch means another path wrote the ledger, and the caller must
    /// treat the mutation as unaccounted instead of retrying blind.
    pub fn complete_write(&self, intent: &WriteIntent, outcome: WriteOutcome,
        observed: Option<&RawTuple>, at_ms: u64) -> Result<(), String> {
        if let Some(observed) = observed { observed.validate()?; }
        let _guard = self.guard()?;
        self.file.transaction_optional(|previous| {
            let mut document = Self::parse_for_mutation(previous)?;
            let pending = document.ledger.pending.clone().ok_or("no GPU write is pending")?;
            if pending != *intent {
                return Err("the pending GPU write changed; treat the mutation as unaccounted".into());
            }
            document.ledger.pending = None;
            document.ledger.records.push(WriteRecord {
                generation: intent.generation, axes: intent.axes.clone(), target: intent.target.clone(),
                reason: intent.reason.clone(), completed_at_ms: at_ms, outcome,
                observed: observed.cloned(),
            });
            if document.ledger.records.len() > MAX_WRITE_RECORDS {
                let excess = document.ledger.records.len() - MAX_WRITE_RECORDS;
                document.ledger.records.drain(0..excess);
            }
            Ok((Some(serde_json::to_value(&document).map_err(|error| error.to_string())?), ()))
        })
    }

    /// Resolve a crashed pending write with a fresh complete read. The write
    /// stays in the history, so a later tuple can never look untouched.
    pub fn resolve_pending_after_crash(&self, observed: &RawTuple, at_ms: u64) -> Result<(), String> {
        observed.validate()?;
        let _guard = self.guard()?;
        self.file.transaction_optional(|previous| {
            let mut document = Self::parse_for_mutation(previous)?;
            let pending = document.ledger.pending.clone()
                .ok_or("no crashed GPU write is pending")?;
            document.ledger.pending = None;
            document.ledger.records.push(WriteRecord {
                generation: pending.generation, axes: pending.axes.clone(), target: pending.target.clone(),
                reason: pending.reason.clone(), completed_at_ms: at_ms,
                outcome: WriteOutcome::Completed, observed: Some(observed.clone()),
            });
            if document.ledger.records.len() > MAX_WRITE_RECORDS {
                let excess = document.ledger.records.len() - MAX_WRITE_RECORDS;
                document.ledger.records.drain(0..excess);
            }
            Ok((Some(serde_json::to_value(&document).map_err(|error| error.to_string())?), ()))
        })
    }

    /// Assert that every GPU mutation path participates in this coordinator.
    /// Called by host admission only after that is proven; until then
    /// accepted-tuple recovery stays disabled.
    pub fn enable_accepted_tuple_recovery(&self) -> Result<(), String> {
        let _guard = self.guard()?;
        self.file.transaction_optional(|previous| {
            let mut document = Self::parse_for_mutation(previous)?;
            document.mediation_complete = true;
            Ok((Some(serde_json::to_value(&document).map_err(|error| error.to_string())?), ()))
        })
    }

    /// Record an out-of-band mutation. Sticky for every checkpoint at or below
    /// the mutation's generation.
    pub fn note_unaccounted(&self, reason: &str, at_ms: u64) -> Result<(), String> {
        validate_text(reason, "unaccounted mutation reason")?;
        let _guard = self.guard()?;
        self.file.transaction_optional(|previous| {
            let mut document = Self::parse_for_mutation(previous)?;
            let generation = document.ledger.generation;
            document.ledger.unaccounted = Some(UnaccountedMutation {
                generation, reason: reason.to_owned(), at_ms,
            });
            Ok((Some(serde_json::to_value(&document).map_err(|error| error.to_string())?), ()))
        })
    }

    /// Publish a qualified checkpoint. Never replaces a newer passing rung and
    /// never runs while the write history is not intact.
    pub fn publish(&self, checkpoint: &TuningCheckpoint) -> Result<(), String> {
        checkpoint.validate()?;
        let _guard = self.guard()?;
        self.file.transaction_optional(|previous| {
            let mut document = Self::parse_for_mutation(previous)?;
            if document.ledger.has_pending() {
                return Err("cannot publish while a GPU write is pending".into());
            }
            if checkpoint.binding.write_generation != document.ledger.generation {
                return Err("the checkpoint was not proven at the current write generation".into());
            }
            if document.ledger.unaccounted_after(checkpoint.binding.write_generation) {
                return Err("an unaccounted GPU mutation invalidated this checkpoint".into());
            }
            let pre_sweep = document.pre_sweep.as_ref().ok_or("no pre-sweep tuple was captured")?;
            if pre_sweep.binding.run_id != checkpoint.binding.run_id
                || pre_sweep.identity != checkpoint.identity
                || pre_sweep.tuple_digest != checkpoint.pre_sweep_digest {
                return Err("the checkpoint does not belong to the recorded pre-sweep capture".into());
            }
            if let Some(previous) = &document.last_passing {
                if previous.binding.run_id == checkpoint.binding.run_id && previous.rung > checkpoint.rung {
                    return Err("a later passing rung is already recorded".into());
                }
            }
            document.last_passing = Some(checkpoint.clone());
            Ok((Some(serde_json::to_value(&document).map_err(|error| error.to_string())?), ()))
        })
    }

    /// Record a refused rung WITHOUT touching the last passing checkpoint.
    pub fn record_failure(&self, failure: FailedCandidate) -> Result<(), String> {
        validate_text(&failure.reason, "failure reason")?;
        if let Some(tuple) = &failure.tuple { tuple.validate()?; }
        let _guard = self.guard()?;
        self.file.transaction_optional(|previous| {
            let mut document = Self::parse_for_mutation(previous)?;
            document.last_failure = Some(failure.clone());
            Ok((Some(serde_json::to_value(&document).map_err(|error| error.to_string())?), ()))
        })
    }

    /// Durably record a takeover intent BEFORE any takeover gate is taken.
    /// An unresolved takeover is never replaced: a second takeover waits for
    /// the first to settle instead of writing in parallel.
    pub fn record_takeover(&self, record: &TakeoverRecord) -> Result<TakeoverRecord, String> {
        record.validate()?;
        let _guard = self.guard()?;
        self.file.transaction_optional(|previous| {
            let mut document = Self::parse_for_mutation(previous)?;
            if let Some(existing) = &document.takeover {
                if existing.takeover_id == record.takeover_id { return Ok((None, existing.clone())); }
                if existing.blocks_tuning() {
                    return Err(format!("a takeover ({}) is already unresolved", existing.takeover_id));
                }
            }
            if let Some(run) = &document.journal_run_id {
                if run != &record.run_id {
                    return Err("the takeover does not belong to the associated journal run".into());
                }
            }
            document.takeover = Some(record.clone());
            Ok((Some(serde_json::to_value(&document).map_err(|error| error.to_string())?), record.clone()))
        })
    }

    /// Persist the bounded drain result of the current takeover. A timed-out
    /// drain stays recorded as blocking.
    pub fn record_takeover_drain(&self, takeover_id: &str, report: DrainReport)
        -> Result<TakeoverRecord, String> {
        let _guard = self.guard()?;
        self.file.transaction_optional(|previous| {
            let mut document = Self::parse_for_mutation(previous)?;
            let record = document.takeover.as_mut()
                .filter(|record| record.takeover_id == takeover_id)
                .ok_or("the takeover record changed; evidence is kept")?;
            record.record_drain(report).map_err(|error| error.to_string())?;
            record.validate()?;
            let updated = record.clone();
            Ok((Some(serde_json::to_value(&document).map_err(|error| error.to_string())?), updated))
        })
    }

    /// Persist one restore attempt. A verified restore reaches `restored`; an
    /// unverified one is kept as `failed` (visible, still blocking) and never
    /// counts as success.
    pub fn record_takeover_recovery(&self, takeover_id: &str, report: TakeoverRecoveryReport)
        -> Result<TakeoverRecord, String> {
        let _guard = self.guard()?;
        self.file.transaction_optional(|previous| {
            let mut document = Self::parse_for_mutation(previous)?;
            let record = document.takeover.as_mut()
                .filter(|record| record.takeover_id == takeover_id)
                .ok_or("the takeover record changed; evidence is kept")?;
            record.record_recovery(report).map_err(|error| error.to_string())?;
            record.validate()?;
            let updated = record.clone();
            Ok((Some(serde_json::to_value(&document).map_err(|error| error.to_string())?), updated))
        })
    }

    /// Clear the takeover ONLY after its verified restore is durably recorded.
    /// A failed, partial or unreadable state is kept and keeps blocking.
    pub fn clear_takeover(&self, takeover_id: &str) -> Result<(), String> {
        let _guard = self.guard()?;
        self.file.transaction_optional(|previous| {
            let mut document = Self::parse_for_mutation(previous)?;
            let record = document.takeover.as_ref()
                .filter(|record| record.takeover_id == takeover_id)
                .ok_or("the takeover record changed; evidence is kept")?;
            if !record.may_clear() {
                return Err("the takeover was not settled by a verified restore".into());
            }
            document.takeover = None;
            Ok((Some(serde_json::to_value(&document).map_err(|error| error.to_string())?), ()))
        })
    }

    /// The durable takeover record, if any.
    pub fn takeover(&self) -> Result<Option<TakeoverRecord>, String> {
        Ok(self.read()?.and_then(|document| document.takeover))
    }

    /// Start one sweep: capture the complete pre-sweep tuple before the first
    /// sweep write. A DIFFERENT run's previous evidence is superseded only
    /// when the caller proved that run settled; the write ledger is never
    /// reset, so a generation can never replay.
    pub fn begin_sweep(&self, identity: &CheckpointIdentity, binding: &CheckpointBinding,
        tuple: &RawTuple, read_at_ms: u64, previous_run_settled: bool) -> Result<PreSweepRecord, String> {
        identity.validate()?;
        binding.validate()?;
        tuple.validate()?;
        let _guard = self.guard()?;
        self.file.transaction_optional(|previous| {
            let mut document = Self::parse_for_mutation(previous)?;
            if document.ledger.has_pending() {
                return Err("cannot capture a pre-sweep tuple while a GPU write is dispatched".into());
            }
            if let Some(takeover) = &document.takeover {
                if takeover.blocks_tuning() {
                    return Err(format!("a takeover ({}) is unresolved; tuning stays blocked",
                        takeover.takeover_id));
                }
            }
            if binding.write_generation != document.ledger.generation {
                return Err("the pre-sweep binding is not the current write generation".into());
            }
            if let Some(existing) = &document.pre_sweep {
                if existing.binding.run_id == binding.run_id {
                    if existing.tuple_digest == tuple.digest() { return Ok((None, existing.clone())); }
                    return Err("a pre-sweep tuple is already recorded for this run; evidence is never overwritten".into());
                }
                if !previous_run_settled {
                    return Err("a previous run's pre-sweep evidence is still unsettled".into());
                }
                // The previous run settled: its restore evidence retires with
                // the new baseline. The ledger stays for its monotonic history.
                document.pre_sweep = None;
                document.last_passing = None;
                document.last_failure = None;
            }
            match (&document.journal_run_id, &document.journal_device_key) {
                (None, None) => {
                    document.journal_run_id = Some(binding.run_id.clone());
                    document.journal_device_key = Some(identity.device_key.clone());
                }
                (Some(run), Some(device)) if run == &binding.run_id && device == &identity.device_key => {}
                (Some(_), Some(_)) if previous_run_settled => {
                    document.journal_run_id = Some(binding.run_id.clone());
                    document.journal_device_key = Some(identity.device_key.clone());
                }
                _ => return Err("the pre-sweep tuple does not belong to the associated journal run".into()),
            }
            let record = PreSweepRecord {
                identity: identity.clone(), binding: binding.clone(), tuple: tuple.clone(),
                tuple_digest: tuple.digest(), read_at_ms,
            };
            document.pre_sweep = Some(record.clone());
            Ok((Some(serde_json::to_value(&document).map_err(|error| error.to_string())?), record))
        })
    }

    /// The restore decision for this store. An unreadable document is
    /// baseline-only; it is never repaired or overwritten by this read.
    pub fn restore_authority(&self, identity: &CheckpointIdentity, policy_allows: bool,
        journal: Option<JournalRef<'_>>) -> RestoreAuthority {
        match self.read() {
            Ok(Some(document)) => document.restore_authority(identity, policy_allows, journal),
            Ok(None) => RestoreAuthority::BaselineOnly {
                tuple: None, reason: "no host-owned checkpoint was recorded".into(),
            },
            Err(error) => RestoreAuthority::BaselineOnly { tuple: None, reason: error },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, path::PathBuf};
    use crate::backend::{auto_oc_journal, sidecar_file, stability_contract, tuning_takeover, vf_curve};

    // Frozen verbatim implementation from 3e55dd1, without its test module.
    // Only the leading inner documentation comments were converted to comments
    // so the source can be included as a nested module.
    #[allow(dead_code, unused_imports)]
    mod schema1_host {
        include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/backend/tuning_checkpoint_schema1_fixture.rs"));
    }

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("arc-checkpoint-test-{:032x}", rand::random::<u128>()));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }
    impl Drop for Temp { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

    fn axes() -> BTreeSet<Axis> { Axis::ALL.into_iter().collect() }

    fn identity() -> CheckpointIdentity {
        CheckpointIdentity::from_capabilities("pci:0x8086:0xe20b@3:0.0", &json!({
            "controls": {"powerLimit": true, "gpuFreqOffset": true, "gpuVoltOffset": true,
                "vramFreqOffset": true, "vfCurve": true},
            "ranges": {
                "powerLimitW": {"min": 50, "max": 300, "step": 1, "units": "W"},
                "gpuFreqOffsetMhz": {"min": -100, "max": 300, "step": 25, "units": "MHz"},
                "gpuVoltOffsetV": {"min": -0.2, "max": 0.234, "step": 0.005, "units": "V"},
                "vramFreqOffsetGts": {"min": -1000, "max": 3000, "step": 125, "units": "MHz"}
            },
            "lockRange": {"voltMin": 0.7, "voltMax": 1.2, "freqMin": 300, "freqMax": 3000},
            "vfCurveRange": {"voltageMinV": 0.6, "voltageMaxV": 1.2,
                "freqMinMhz": 300, "freqMaxMhz": 3000, "maxPoints": 10}
        })).unwrap()
    }

    fn binding(generation: u64) -> CheckpointBinding {
        CheckpointBinding { run_id: "run-abc".into(), session_id: "session-1-42".into(),
            session_epoch: 7, write_generation: generation }
    }

    fn recovery_provenance(kind: RecoveryKind) -> RetestRecoveryProvenance {
        RetestRecoveryProvenance {
            recovery_kind: kind,
            recovery_run_id: Some("run-abc".into()),
            recovery_outcome: RecoveryOutcome::Restored,
            verified_target_digest: tuple().digest(),
            device_key: identity().device_key,
            host_session_id: "session-1-42".into(),
            host_session_epoch: 7,
            write_generation: 1,
        }
    }

    #[test]
    fn retest_persists_recovery_provenance_and_rejects_invalid_combinations() {
        for kind in [RecoveryKind::Journal, RecoveryKind::Takeover] {
            let (_temp, store, _) = published_store();
            let migrated = store.migrate_retest_schema(&store.inspect_retest_document().unwrap()).unwrap();
            let provenance = recovery_provenance(kind);
            let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
            let intent = store.begin_retest(&migrated, "txn", "offer", "rev", &binding(1),
                &provenance, &mut reader, 1000).unwrap();
            assert_eq!(store.inspect_retest_document().unwrap().document.retest.unwrap()
                .transaction.unwrap().recovery_provenance, provenance);
            let mut bad = intent.raw.clone();
            bad["retest"]["transaction"]["recoveryProvenance"]["verifiedTargetDigest"] = json!("broken");
            fs::write(store.path(), serde_json::to_vec(&bad).unwrap()).unwrap();
            assert!(store.inspect_retest_document().is_err());
        }
        let (_temp, store, _) = published_store();
        let migrated = store.migrate_retest_schema(&store.inspect_retest_document().unwrap()).unwrap();
        let mut provenance = recovery_provenance(RecoveryKind::Takeover);
        provenance.recovery_outcome = RecoveryOutcome::AlreadyStock;
        let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
        assert!(store.begin_retest(&migrated, "txn", "offer", "rev", &binding(1),
            &provenance, &mut reader, 1000).is_err());
        assert_eq!(store.inspect_retest_document().unwrap().raw, migrated.raw);
        for invalid in [
            RetestRecoveryProvenance { recovery_run_id: None, ..recovery_provenance(RecoveryKind::Takeover) },
            RetestRecoveryProvenance { device_key: "other-device".into(), ..recovery_provenance(RecoveryKind::Journal) },
            RetestRecoveryProvenance { host_session_epoch: 0, ..recovery_provenance(RecoveryKind::Journal) },
            RetestRecoveryProvenance { write_generation: 2, ..recovery_provenance(RecoveryKind::Journal) },
        ] {
            let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
            assert!(store.begin_retest(&migrated, "txn", "offer", "rev", &binding(1),
                &invalid, &mut reader, 1000).is_err());
            assert_eq!(store.inspect_retest_document().unwrap().raw, migrated.raw);
        }
        let mut already_stock = recovery_provenance(RecoveryKind::Journal);
        already_stock.recovery_outcome = RecoveryOutcome::AlreadyStock;
        let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
        assert!(store.begin_retest(&migrated, "txn", "offer", "rev", &binding(1),
            &already_stock, &mut reader, 1000).is_ok());
    }

    fn journal_ref() -> JournalRef<'static> {
        JournalRef { run_id: "run-abc", device_key: "pci:0x8086:0xe20b@3:0.0", pending: false }
    }

    fn curve() -> Vec<VfCurvePoint> {
        vec![VfCurvePoint { voltage_v: 0.7, freq_mhz: 1200.0 },
            VfCurvePoint { voltage_v: 0.9, freq_mhz: 2800.0 }]
    }

    fn tuple() -> RawTuple {
        RawTuple {
            power_limit_raw: Some(100.0), core_offset_mhz: Some(50.0),
            volt_offset_raw: Some(-25.0), vram_freq_raw: Some(1000.0),
            vf_curve: Some(curve()), retained_axes: axes(),
        }
    }

    fn coverage() -> StabilityCoverage {
        StabilityCoverage {
            observed_axes: axes(), required_axes: axes(),
            artifact_checks: 12, required_artifact_checks: 1,
            whea_available: true, workload_evidence: true, other_coverage_complete: true,
        }
    }

    fn window(binding: &CheckpointBinding, identity: &CheckpointIdentity) -> StabilityWindow {
        StabilityWindow {
            window_id: format!("window-{}", binding.write_generation),
            identity: identity.clone(), binding: binding.clone(),
            source: EvidenceSource::Host, host_observed: HostObserved::native(),
            run_outcome: "passed".into(),
            outcome: HostOutcome::Pass, coverage: coverage(),
            duration_ms: 30_000, required_duration_ms: 30_000,
            started_at_ms: 1_000, finished_at_ms: 31_000,
        }
    }

    fn observation(generation: u64) -> CandidateObservation {
        let identity = identity();
        let binding = binding(generation);
        let tuple = tuple();
        CandidateObservation {
            checkpoint_id: format!("checkpoint-{generation}"),
            rung: generation as u32,
            identity: identity.clone(),
            binding: binding.clone(),
            expected: tuple.clone(), read_before: tuple.clone(), read_after: tuple.clone(),
            before: ReadProvenance::host(&tuple, &binding, 1_000),
            after: ReadProvenance::host(&tuple, &binding, 31_000),
            stability: window(&binding, &identity),
            events: Vec::new(),
            created_at_ms: 32_000,
        }
    }

    fn begin_request(generation: u64) -> BeginWriteRequest {
        BeginWriteRequest {
            axes: axes(), target: tuple(), reason: "apply the candidate rung".into(),
            binding: binding(generation), at_ms: 100,
        }
    }

    fn prepared_store() -> (Temp, TuningCheckpointStore) {
        let temp = Temp::new();
        let store = TuningCheckpointStore::new(temp.0.clone()).unwrap();
        store.capture_pre_sweep(&identity(), &binding(0), &tuple(), 50).unwrap();
        (temp, store)
    }

    #[test]
    fn retest_migration_preserves_schema_one_and_refuses_stale_snapshot() {
        let (_temp, store) = prepared_store();
        let inspected = store.inspect_retest_document().unwrap();
        let migrated = store.migrate_retest_schema(&inspected).unwrap();
        assert_eq!(migrated.document.schema_version, 2);
        assert_eq!(migrated.document.pre_sweep, inspected.document.pre_sweep);
        assert!(!migrated.document.mediation_complete);
        assert!(store.migrate_retest_schema(&inspected).is_err());
        assert_eq!(store.inspect_retest_document().unwrap().document.schema_version, 2);
    }

    #[test]
    fn retest_intent_is_durable_one_shot_and_transitions_require_exact_snapshot() {
        let (_temp, store, checkpoint) = published_store();
        let old = store.inspect_retest_document().unwrap();
        let migrated = store.migrate_retest_schema(&old).unwrap();
        let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
        let intent = store.begin_retest(&migrated, "txn-1", "offer-1", "revision-1",
            &binding(1), &recovery_provenance(RecoveryKind::Journal), &mut reader, 1000).unwrap();
        let transaction = intent.document.retest.as_ref().unwrap().transaction.as_ref().unwrap();
        assert_eq!(transaction.phase, RetestPhase::Intent);
        assert_eq!(transaction.candidate, checkpoint);
        assert!(!transaction.committed_success);
        assert!(store.begin_write(begin_request(1)).is_err());
        assert!(matches!(store.restore_authority(&identity(), true, Some(journal_ref())),
            RestoreAuthority::BaselineOnly { tuple: None, .. }));
        let applying = store.transition_retest(&intent, RetestPhase::Applying).unwrap();
        assert!(store.transition_retest(&intent, RetestPhase::Applying).is_err());
        let running = store.transition_retest(&applying, RetestPhase::Running).unwrap();
        let success = store.transition_retest(&running, RetestPhase::CommittedSuccess).unwrap();
        let settled = store.clear_retest(&success).unwrap();
        let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
        assert!(store.begin_retest(&settled, "txn-2", "offer-1", "revision-1",
            &binding(1), &recovery_provenance(RecoveryKind::Journal), &mut reader, 1001).is_err());
        assert!(store.current().unwrap().mediation_complete);
    }

    #[test]
    fn retest_atomic_failures_leave_old_or_new_valid_evidence() {
        use super::super::sidecar_file::{fail_next_checkpoint_replace, ReplaceFault};
        let (_temp, store, _) = published_store();
        let old = store.inspect_retest_document().unwrap();
        fail_next_checkpoint_replace(ReplaceFault::Before);
        assert!(store.migrate_retest_schema(&old).is_err());
        assert_eq!(store.inspect_retest_document().unwrap().raw, old.raw);
        let migrated = store.migrate_retest_schema(&old).unwrap();
        for fault in [ReplaceFault::Before, ReplaceFault::After] {
            let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
            fail_next_checkpoint_replace(fault);
            assert!(store.begin_retest(&migrated, "txn", "offer", "revision", &binding(1), &recovery_provenance(RecoveryKind::Journal), &mut reader, 1000).is_err());
            let observed = store.inspect_retest_document().unwrap();
            if fault == ReplaceFault::Before { assert_eq!(observed.raw, migrated.raw); }
            else { assert_eq!(observed.document.retest.unwrap().transaction.unwrap().phase, RetestPhase::Intent); }
        }
        let intent = store.inspect_retest_document().unwrap();
        let applying = store.transition_retest(&intent, RetestPhase::Applying).unwrap();
        let running = store.transition_retest(&applying, RetestPhase::Running).unwrap();
        fail_next_checkpoint_replace(ReplaceFault::After);
        assert!(store.transition_retest(&running, RetestPhase::CommittedSuccess).is_err());
        let success = store.inspect_retest_document().unwrap();
        assert!(success.document.retest.as_ref().unwrap().transaction.as_ref().unwrap().committed_success);
        fail_next_checkpoint_replace(ReplaceFault::After);
        assert!(store.clear_retest(&success).is_err());
        let settled = store.inspect_retest_document().unwrap();
        assert!(settled.document.retest.as_ref().unwrap().transaction.is_none());
        assert_eq!(settled.document.retest.unwrap().consumed_offers.len(), 1);
    }

    #[test]
    fn retest_faults_before_and_after_success_and_clear_are_reconciled() {
        use super::super::sidecar_file::{fail_next_checkpoint_replace, ReplaceFault};
        for fault in [ReplaceFault::Before, ReplaceFault::After] {
            let (_temp, store, _) = published_store();
            let old = store.inspect_retest_document().unwrap();
            fail_next_checkpoint_replace(fault);
            assert!(store.migrate_retest_schema(&old).is_err());
            let after = store.inspect_retest_document().unwrap();
            if fault == ReplaceFault::Before { assert_eq!(after.raw, old.raw); }
            else { assert_eq!(after.document.schema_version, 2); assert!(store.migrate_retest_schema(&old).is_err()); }
            let migrated = if fault == ReplaceFault::Before { store.migrate_retest_schema(&after).unwrap() } else { after };
            let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
            let intent = store.begin_retest(&migrated, "txn", "offer", "rev", &binding(1), &recovery_provenance(RecoveryKind::Journal), &mut reader, 1000).unwrap();
            let applying = store.transition_retest(&intent, RetestPhase::Applying).unwrap();
            let running = store.transition_retest(&applying, RetestPhase::Running).unwrap();
            fail_next_checkpoint_replace(fault);
            assert!(store.transition_retest(&running, RetestPhase::CommittedSuccess).is_err());
            let after = store.inspect_retest_document().unwrap();
            let success = if fault == ReplaceFault::Before {
                assert_eq!(after.raw, running.raw);
                store.transition_retest(&after, RetestPhase::CommittedSuccess).unwrap()
            } else {
                assert!(after.document.retest.as_ref().unwrap().transaction.as_ref().unwrap().committed_success);
                assert!(store.transition_retest(&running, RetestPhase::CommittedSuccess).is_err());
                after
            };
            fail_next_checkpoint_replace(fault);
            assert!(store.clear_retest(&success).is_err());
            let after = store.inspect_retest_document().unwrap();
            if fault == ReplaceFault::Before { assert_eq!(after.raw, success.raw); }
            else { assert!(after.document.retest.unwrap().transaction.is_none()); assert!(store.clear_retest(&success).is_err()); }
        }
    }

    #[test]
    fn commit_retest_success_reports_only_a_verified_marker() {
        use super::super::sidecar_file::{fail_next_checkpoint_replace, ReplaceFault};
        let prepare_running = |store: &TuningCheckpointStore| {
            let migrated = store.migrate_retest_schema(&store.inspect_retest_document().unwrap()).unwrap();
            let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
            let intent = store.begin_retest(&migrated, "txn", "offer", "rev", &binding(1),
                &recovery_provenance(RecoveryKind::Journal), &mut reader, 1000).unwrap();
            let applying = store.transition_retest(&intent, RetestPhase::Applying).unwrap();
            store.transition_retest(&applying, RetestPhase::Running).unwrap()
        };
        let (_temp, store, _) = published_store();
        let success = store.commit_retest_success(&prepare_running(&store)).unwrap();
        assert!(success.document.retest.as_ref().unwrap().transaction.as_ref().unwrap().committed_success);

        let (_temp, store, _) = published_store();
        let running = prepare_running(&store);
        fail_next_checkpoint_replace(ReplaceFault::Before);
        assert!(store.commit_retest_success(&running).is_err());
        assert_eq!(store.inspect_retest_document().unwrap().raw, running.raw, "failed commit keeps old evidence");

        let (_temp, store, _) = published_store();
        let running = prepare_running(&store);
        fail_next_checkpoint_replace(ReplaceFault::After);
        assert!(store.commit_retest_success(&running).is_err(), "an uncertain commit is never success");
        // The caller must reconcile the record instead of releasing ownership.
        assert!(store.inspect_retest_document().unwrap().document.retest.as_ref()
            .unwrap().transaction.as_ref().unwrap().committed_success);
    }

    #[test]
    fn settle_retest_restore_requires_the_exact_pre_tuple_read() {
        let prepare_restoring = |store: &TuningCheckpointStore| {
            let migrated = store.migrate_retest_schema(&store.inspect_retest_document().unwrap()).unwrap();
            let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
            let intent = store.begin_retest(&migrated, "txn", "offer", "rev", &binding(1),
                &recovery_provenance(RecoveryKind::Journal), &mut reader, 1000).unwrap();
            store.transition_retest(&intent, RetestPhase::Restoring).unwrap()
        };
        let (_temp, store, _) = published_store();
        let restoring = prepare_restoring(&store);
        let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
        let settled = store.settle_retest_restore(&restoring, &mut reader, 2000).unwrap();
        assert!(settled.document.retest.as_ref().unwrap().transaction.is_none());

        let (_temp, store, _) = published_store();
        let restoring = prepare_restoring(&store);
        let mut changed = tuple();
        changed.power_limit_raw = Some(changed.power_limit_raw.unwrap() + 25.0);
        let mut reader = ScriptedReader { reads: vec![Ok(changed)] };
        assert!(store.settle_retest_restore(&restoring, &mut reader, 2000).is_err());
        let kept = store.inspect_retest_document().unwrap();
        assert_eq!(kept.raw, restoring.raw, "a mismatched read never claims a restore");
        assert_eq!(kept.document.retest.unwrap().transaction.unwrap().phase, RetestPhase::Restoring);
    }

    #[test]
    fn recovery_settlement_projects_only_actual_host_evidence() {
        use super::super::tuning_takeover::{
            TakeoverPhase, TakeoverReason, TakeoverRecord, TakeoverRecoveryReport,
        };
        let (_temp, store, _) = published_store();
        let document = store.read().unwrap().unwrap();
        let baseline_digest = document.pre_sweep.as_ref().unwrap().tuple.digest();
        assert_eq!(recovery_settlement(&document, &BootJournalEvidence::None),
            RecoverySettlement::Verified { kind: RecoveryKind::Journal,
                run_id: Some("run-abc".into()), device_key: identity().device_key,
                target_digest: baseline_digest });
        // Pending and unreadable journals are never overruled.
        for journal in [BootJournalEvidence::Pending { run_id: None }, BootJournalEvidence::Unreadable] {
            assert_eq!(recovery_settlement(&document, &journal), RecoverySettlement::Pending);
        }
        // An old journal for another run is a mismatch, not evidence.
        assert_eq!(recovery_settlement(&document,
            &BootJournalEvidence::Settled { run_id: Some("other-run".into()) }),
            RecoverySettlement::Mismatched);
        // Absent: no candidate/baseline pair to bind.
        let mut absent = document.clone();
        absent.pre_sweep = None;
        absent.last_passing = None;
        assert_eq!(recovery_settlement(&absent, &BootJournalEvidence::None), RecoverySettlement::Absent);
        // A takeover needs its own verified restore report.
        let takeover = |verified: bool| {
            let mut record = TakeoverRecord::new("takeover-1", "run-abc", 1,
                TakeoverReason::LivenessTimeout, 5).unwrap();
            record.phase = TakeoverPhase::Restored;
            record.recovery = Some(TakeoverRecoveryReport {
                authority: "checkpoint".into(), target_axes: [Axis::Power].into(),
                verified, mismatched_axes: Vec::new(), error: None, settled_at_ms: 6,
            });
            record
        };
        let mut failed = document.clone();
        failed.takeover = Some(takeover(false));
        assert_eq!(recovery_settlement(&failed, &BootJournalEvidence::None), RecoverySettlement::Failed);
        let mut restored = document.clone();
        restored.takeover = Some(takeover(true));
        assert_eq!(recovery_settlement(&restored, &BootJournalEvidence::None),
            RecoverySettlement::Verified { kind: RecoveryKind::Takeover,
                run_id: Some("run-abc".into()), device_key: identity().device_key,
                target_digest: document.last_passing.as_ref().unwrap().tuple.digest() });
    }

    fn issued_offer(store: &TuningCheckpointStore) -> (InspectedCheckpoint, RetestOffer) {
        let migrated = store.migrate_retest_schema(&store.inspect_retest_document().unwrap()).unwrap();
        let issued = store.issue_retest_offer(&migrated, proven_gates()).unwrap();
        let offer = issued.document.retest.as_ref().unwrap().offer.clone().unwrap();
        (issued, offer)
    }

    #[test]
    fn a_failed_intent_replace_is_classified_from_the_record_not_the_error() {
        use super::super::sidecar_file::{fail_next_checkpoint_replace, ReplaceFault};
        // The replace landed but the call reports an error: the record decides.
        let (_temp, store, _) = published_store();
        let (issued, offer) = issued_offer(&store);
        let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
        fail_next_checkpoint_replace(ReplaceFault::After);
        assert!(store.begin_retest(&issued, "txn", &offer.offer_id, &offer.revision, &binding(1),
            &recovery_provenance(RecoveryKind::Journal), &mut reader, 1000).is_err());
        assert!(matches!(store.classify_retest_intent_after_error(&issued.document,
            &offer.offer_id, &offer.revision), RetestIntentWrite::Recorded(_)));
        // A pre-replace failure leaves the exact record.
        let (_temp, store, _) = published_store();
        let (issued, offer) = issued_offer(&store);
        let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
        fail_next_checkpoint_replace(ReplaceFault::Before);
        assert!(store.begin_retest(&issued, "txn", &offer.offer_id, &offer.revision, &binding(1),
            &recovery_provenance(RecoveryKind::Journal), &mut reader, 1000).is_err());
        assert!(matches!(store.classify_retest_intent_after_error(&issued.document,
            &offer.offer_id, &offer.revision), RetestIntentWrite::Unchanged));
        // A record that moved past the intent cannot be reconciled here.
        let (_temp, store, _) = published_store();
        let (issued, offer) = issued_offer(&store);
        let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
        let intent = store.begin_retest(&issued, "txn", &offer.offer_id, &offer.revision,
            &binding(1), &recovery_provenance(RecoveryKind::Journal), &mut reader, 1000).unwrap();
        store.transition_retest(&intent, RetestPhase::Applying).unwrap();
        assert!(matches!(store.classify_retest_intent_after_error(&issued.document,
            &offer.offer_id, &offer.revision), RetestIntentWrite::Uncertain));
    }

    #[test]
    fn a_settled_retest_keeps_its_terminal_outcome_for_status_reads() {
        let (_temp, store, _) = published_store();
        let (issued, offer) = issued_offer(&store);
        let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
        let intent = store.begin_retest(&issued, "txn", &offer.offer_id, &offer.revision,
            &binding(1), &recovery_provenance(RecoveryKind::Journal), &mut reader, 1000).unwrap();
        let applying = store.transition_retest(&intent, RetestPhase::Applying).unwrap();
        let running = store.transition_retest(&applying, RetestPhase::Running).unwrap();
        let success = store.transition_retest(&running, RetestPhase::CommittedSuccess).unwrap();
        let cleared = store.clear_retest_with_terminal(&success, RetestTerminalOutcome::Committed, 2000)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(cleared.document.retest.as_ref().unwrap().terminal.as_ref().unwrap().outcome,
            RetestTerminalOutcome::Committed);
        assert_eq!(retest_offer_status(Ok(Some(cleared.document.clone())), proven_gates()),
            json!({"state":"committed"}));
        // A verified restore publishes the other terminal outcome.
        let (_temp, store, _) = published_store();
        let (issued, offer) = issued_offer(&store);
        let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
        let intent = store.begin_retest(&issued, "txn", &offer.offer_id, &offer.revision,
            &binding(1), &recovery_provenance(RecoveryKind::Journal), &mut reader, 1000).unwrap();
        let restoring = store.transition_retest(&intent, RetestPhase::Restoring).unwrap();
        let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
        let settled = store.settle_retest_restore(&restoring, &mut reader, 2000).unwrap();
        assert_eq!(settled.document.retest.as_ref().unwrap().terminal.as_ref().unwrap().outcome,
            RetestTerminalOutcome::Restored);
        assert_eq!(retest_offer_status(Ok(Some(settled.document)), proven_gates()),
            json!({"state":"restored"}));
    }

    fn proven_gates() -> RetestOfferGates {
        RetestOfferGates { recovery_settled_verified: true, pre_tuple_complete: true,
            flight_free: true, admission_proven: true, candidate_eligible: true }
    }

    fn boot_transaction(phase: RetestPhase, restored_read: bool) -> BootRetestTransaction {
        BootRetestTransaction {
            run_id: "retest-run".into(), phase, restored_read,
            pre_tuple: tuple(), device_match: true,
        }
    }

    fn boot_evidence(phase: RetestPhase) -> BootRetestEvidence {
        BootRetestEvidence {
            document_readable: true, transaction: Some(boot_transaction(phase, false)),
            journal: BootJournalEvidence::None, takeover_blocks: false,
        }
    }

    #[test]
    fn boot_restores_uncommitted_records_and_only_clears_committed_ones() {
        for phase in [RetestPhase::Intent, RetestPhase::Applying, RetestPhase::Running] {
            assert_eq!(boot_retest_action(&boot_evidence(phase)), BootRetestAction::RestorePreTuple, "{phase:?}");
        }
        // A recorded restore without its clear is settled already.
        assert_eq!(boot_retest_action(&BootRetestEvidence {
            transaction: Some(boot_transaction(RetestPhase::Restoring, true)),
            ..boot_evidence(RetestPhase::Restoring) }), BootRetestAction::ClearCommitted);
        assert_eq!(boot_retest_action(&BootRetestEvidence {
            transaction: Some(boot_transaction(RetestPhase::Restoring, false)),
            ..boot_evidence(RetestPhase::Restoring) }), BootRetestAction::RestorePreTuple);
        assert_eq!(boot_retest_action(&boot_evidence(RetestPhase::CommittedSuccess)),
            BootRetestAction::ClearCommitted);
        // Nothing recorded means nothing is touched.
        assert_eq!(boot_retest_action(&BootRetestEvidence {
            transaction: None, ..boot_evidence(RetestPhase::Running) }), BootRetestAction::Nothing);
    }

    #[test]
    fn boot_never_guesses_precedence_between_conflicting_records() {
        // Unreadable document or journal preserves everything and blocks.
        for evidence in [
            BootRetestEvidence { document_readable: false, ..boot_evidence(RetestPhase::Running) },
            BootRetestEvidence { journal: BootJournalEvidence::Unreadable, ..boot_evidence(RetestPhase::Running) },
        ] {
            assert_eq!(boot_retest_action(&evidence), BootRetestAction::Block(BootRetestBlock::Unreadable));
        }
        // A pending journal with NO retest record is the journal's own
        // recovery, not a retest conflict.
        assert_eq!(boot_retest_action(&BootRetestEvidence { transaction: None,
            journal: BootJournalEvidence::Pending { run_id: None },
            ..boot_evidence(RetestPhase::Running) }), BootRetestAction::Nothing);
        // A pending journal, an unresolved takeover, or an old settled journal
        // for another run is a conflict, never a precedence guess.
        for evidence in [
            BootRetestEvidence { journal: BootJournalEvidence::Pending { run_id: Some("retest-run".into()) },
                ..boot_evidence(RetestPhase::Running) },
            BootRetestEvidence { takeover_blocks: true, ..boot_evidence(RetestPhase::CommittedSuccess) },
            BootRetestEvidence { journal: BootJournalEvidence::Settled { run_id: Some("other-run".into()) },
                ..boot_evidence(RetestPhase::Running) },
        ] {
            assert_eq!(boot_retest_action(&evidence), BootRetestAction::Block(BootRetestBlock::Conflict));
        }
        // The same run's settled journal is not a conflict.
        assert_eq!(boot_retest_action(&BootRetestEvidence {
            journal: BootJournalEvidence::Settled { run_id: Some("retest-run".into()) },
            ..boot_evidence(RetestPhase::Running) }), BootRetestAction::RestorePreTuple);
        // A changed adapter never authorizes a restore.
        let mut changed = boot_evidence(RetestPhase::Running);
        changed.transaction.as_mut().unwrap().device_match = false;
        assert_eq!(boot_retest_action(&changed), BootRetestAction::Block(BootRetestBlock::DeviceMismatch));
        assert_eq!(BootRetestBlock::Conflict.as_str(), "retest-recovery-conflict");
    }

    #[test]
    fn retest_offer_requires_every_retest_gate_and_never_the_live_window_proof() {
        let (_temp, store, _) = published_store();
        let settled = store.read().unwrap().unwrap();
        let mut gates = RetestOfferGates::default();
        for name in ["recoverySettledVerified", "preTupleComplete", "flightFree", "admissionProven", "candidateEligible"] {
            assert_eq!(retest_offer_status(Ok(Some(settled.clone())), gates),
                json!({"state":"blocked","reason":format!("gate_{name}_unproven")}));
            match name {
                "recoverySettledVerified" => gates.recovery_settled_verified = true,
                "preTupleComplete" => gates.pre_tuple_complete = true,
                "flightFree" => gates.flight_free = true,
                "admissionProven" => gates.admission_proven = true,
                _ => gates.candidate_eligible = true,
            }
        }
        // The unverified-LKG retest contract has no live-window gate.
        assert_eq!(gates, proven_gates());
        assert_eq!(retest_offer_status(Ok(Some(settled)), gates),
            json!({"state":"blocked","reason":"offer_missing"}));
    }

    #[test]
    fn checkpoint_derivable_gates_name_the_host_only_blockers_instead_of_guessing() {
        let (_temp, store, _) = published_store();
        let document = store.read().unwrap().unwrap();
        let gates = RetestOfferGates::from_checkpoint(&document);
        assert!(gates.recovery_settled_verified);
        assert!(gates.pre_tuple_complete);
        assert!(gates.admission_proven, "proven by the Phase 2 fake tests");
        assert!(!gates.flight_free, "the service context owns no StabilityRuntime");
        assert!(!gates.candidate_eligible, "live fan/VRAM/capability facts are not available here");
        assert_eq!(retest_offer_status(Ok(Some(document)), gates),
            json!({"state":"blocked","reason":"gate_flightFree_unproven"}));
    }

    #[test]
    fn durable_phases_map_honestly_and_never_claim_success_early() {
        assert_eq!(retest_phase_status(RetestPhase::Intent, false),
            json!({"state":"in_progress","phase":"intent"}));
        assert_eq!(retest_phase_status(RetestPhase::Applying, false),
            json!({"state":"in_progress","phase":"applying"}));
        assert_eq!(retest_phase_status(RetestPhase::Running, false),
            json!({"state":"in_progress","phase":"running"}));
        assert_eq!(retest_phase_status(RetestPhase::CommittedSuccess, false),
            json!({"state":"committed"}));
        assert_eq!(retest_phase_status(RetestPhase::Restoring, false),
            json!({"state":"recovery_blocked","reason":"recovery_pending"}));
        assert_eq!(retest_phase_status(RetestPhase::Restoring, true),
            json!({"state":"recovery_blocked","reason":"restore_verified_pending_clear"}));
    }

    fn eligible_facts() -> RetestEligibility {
        RetestEligibility {
            device_match: true, cap_fingerprint_match: true, fan_mode: Some("auto".into()),
            recorded_vram: Some(125.0), live_vram: Some(125.0), lkg_valid: true,
        }
    }

    #[test]
    fn retest_eligibility_accepts_only_the_fully_proven_candidate() {
        assert_eq!(retest_candidate_eligibility(&eligible_facts()), Ok(()));
        // The float tolerance every tuple read uses: a driver read-back equal
        // to the recorded value is eligible, a real change is not.
        assert_eq!(retest_candidate_eligibility(&RetestEligibility {
            live_vram: Some(125.0 + RETEST_VRAM_TOLERANCE / 2.0), ..eligible_facts() }), Ok(()));
        assert_eq!(retest_candidate_eligibility(&RetestEligibility {
            live_vram: Some(125.5), ..eligible_facts() }), Err(RetestBlock::VramChanged));
        // No VRAM control on either side compares nothing and writes nothing.
        assert_eq!(retest_candidate_eligibility(&RetestEligibility {
            recorded_vram: None, live_vram: None, ..eligible_facts() }), Ok(()));
    }

    #[test]
    fn retest_eligibility_refuses_each_unproven_fact_in_proof_order() {
        // The first failing fact names itself, and no later fact can mask it.
        let cases = [
            (RetestEligibility { lkg_valid: false, device_match: false, ..eligible_facts() },
                RetestBlock::NoProvenCandidate),
            (RetestEligibility { device_match: false, cap_fingerprint_match: false, ..eligible_facts() },
                RetestBlock::DeviceUnavailable),
            (RetestEligibility { cap_fingerprint_match: false, fan_mode: None, ..eligible_facts() },
                RetestBlock::CapabilityChanged),
            (RetestEligibility { fan_mode: Some("fixed".into()), ..eligible_facts() },
                RetestBlock::FanNotAuto),
            (RetestEligibility { fan_mode: None, ..eligible_facts() },
                RetestBlock::FanNotAuto),
            (RetestEligibility { recorded_vram: Some(125.0), live_vram: None, ..eligible_facts() },
                RetestBlock::VramUnreadable),
            (RetestEligibility { recorded_vram: None, live_vram: Some(125.0), ..eligible_facts() },
                RetestBlock::VramUnreadable),
            (RetestEligibility { recorded_vram: Some(f64::NAN), live_vram: Some(125.0), ..eligible_facts() },
                RetestBlock::VramUnreadable),
        ];
        for (facts, expected) in cases {
            assert_eq!(retest_candidate_eligibility(&facts), Err(expected), "{expected:?}");
        }
        assert_eq!(RetestBlock::DeviceUnavailable.reason(), "device_unavailable");
        assert_eq!(RetestBlock::NoProvenCandidate.reason(), "no_proven_candidate");
        for block in [RetestBlock::CapabilityChanged, RetestBlock::FanNotAuto,
            RetestBlock::VramUnreadable, RetestBlock::VramChanged] {
            assert_eq!(block.reason(), "authority_unproven", "{block:?}");
        }
    }

    #[test]
    fn host_offer_is_durable_identical_on_reread_and_stale_after_a_write() {
        let (_temp, store, _) = published_store();
        let migrated = store.migrate_retest_schema(&store.inspect_retest_document().unwrap()).unwrap();
        assert!(store.issue_retest_offer(&migrated, RetestOfferGates::default()).is_err());
        assert!(store.inspect_retest_document().unwrap().document.retest.unwrap().offer.is_none(),
            "an unproven gate writes no offer");
        let issued = store.issue_retest_offer(&migrated, proven_gates()).unwrap();
        let status = retest_offer_status(Ok(Some(store.read().unwrap().unwrap())), proven_gates());
        assert_eq!(status["state"], json!("available"));
        assert_eq!(status["offerId"], json!(format!("retest-{}", &tuple().digest()[..16])));
        let again = store.issue_retest_offer(&issued, proven_gates()).unwrap();
        assert_eq!(again.raw, issued.raw, "a re-read returns the same offer");
        let generation = issued.document.ledger.generation;
        let write = store.begin_write(begin_request(generation)).unwrap();
        store.complete_write(&write, WriteOutcome::Completed, Some(&tuple()), 300).unwrap();
        assert_eq!(retest_offer_status(Ok(Some(store.read().unwrap().unwrap())), proven_gates()),
            json!({"state":"stale"}));
    }

    #[test]
    fn dispatch_consumes_the_offer_once_and_rejects_duplicates_and_stale_requests() {
        let (_temp, store, _) = published_store();
        let migrated = store.migrate_retest_schema(&store.inspect_retest_document().unwrap()).unwrap();
        let issued = store.issue_retest_offer(&migrated, proven_gates()).unwrap();
        let offer = issued.document.retest.as_ref().unwrap().offer.clone().unwrap();
        let recovery = recovery_provenance(RecoveryKind::Journal);
        let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
        let intent = store.begin_retest(&issued, "txn-1", &offer.offer_id, &offer.revision,
            &binding(offer.write_generation), &recovery, &mut reader, 1000).unwrap();
        let journal = intent.document.retest.clone().unwrap();
        assert!(journal.offer.is_none());
        assert_eq!(retest_offer_status(Ok(Some(intent.document.clone())), proven_gates()),
            json!({"state":"in_progress","phase":"intent"}), "consumed is never offered again");
        assert!(journal.consumed_offers.contains(&ConsumedOffer { offer_id: offer.offer_id.clone(), revision: offer.revision.clone() }));
        // Duplicate: the offer is gone and the pair is already consumed.
        let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
        assert!(store.begin_retest(&intent, "txn-2", &offer.offer_id, &offer.revision,
            &binding(offer.write_generation), &recovery, &mut reader, 1001).is_err());

        // Stale: a generation change after issuance refuses the old offer.
        let (_temp, store, _) = published_store();
        let migrated = store.migrate_retest_schema(&store.inspect_retest_document().unwrap()).unwrap();
        let issued = store.issue_retest_offer(&migrated, proven_gates()).unwrap();
        let offer = issued.document.retest.as_ref().unwrap().offer.clone().unwrap();
        let generation = issued.document.ledger.generation;
        let write = store.begin_write(begin_request(generation)).unwrap();
        store.complete_write(&write, WriteOutcome::Completed, Some(&tuple()), 300).unwrap();
        let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
        assert!(store.begin_retest(&store.inspect_retest_document().unwrap(), "txn-3",
            &offer.offer_id, &offer.revision, &binding(offer.write_generation), &recovery, &mut reader, 1002).is_err());
    }

    #[test]
    fn schema_one_host_parser_and_write_refuse_migrated_document() {
        let (temp, store) = prepared_store();
        let migrated = store.migrate_retest_schema(&store.inspect_retest_document().unwrap()).unwrap();
        let old_host = schema1_host::TuningCheckpointStore::new(temp.0.clone()).unwrap();
        assert!(old_host.read().is_err());
        assert!(old_host.takeover().is_err());
        let request = schema1_host::BeginWriteRequest {
            axes: schema1_host::Axis::ALL.into_iter().collect(),
            target: serde_json::from_value(serde_json::to_value(tuple()).unwrap()).unwrap(),
            reason: "old host write".into(),
            binding: serde_json::from_value(serde_json::to_value(binding(0)).unwrap()).unwrap(),
            at_ms: 100,
        };
        assert!(old_host.begin_write(request).is_err());
        assert_eq!(store.inspect_retest_document().unwrap().raw, migrated.raw);
    }

    #[test]
    fn old_host_boot_and_reset_paths_are_not_a_downgrade_fence() {
        // These are the unchanged host paths from 3e55dd1. This is a source
        // ordering check, not a claim that a real old executable was run.
        let host = include_str!("../main.rs");
        let recovery = host.split("fn recover_auto_oc_journal(").nth(1).unwrap();
        let early_return = recovery.find("PendingJournal::None => return \"no-journal\"").unwrap();
        let checkpoint = recovery.find("tuning_checkpoint().takeover()").unwrap();
        assert!(early_return < checkpoint);
        let safety = include_str!("../native_tuning_safety.rs");
        let reset = safety.split("fn driver_reset_with_gates(").nth(1).unwrap();
        assert!(reset.find("reset_to_default_for_identity").unwrap()
            < reset.find("note_unaccounted_mutation").unwrap());
        let checkpoint_host = include_str!("../native_checkpoint.rs");
        let note = checkpoint_host.split("pub fn note_unaccounted_mutation(").nth(1).unwrap();
        assert!(note.contains("store.read().ok().flatten().is_none()"));
    }

    #[test]
    fn retest_rejects_malformed_documents_and_never_overwrites_them() {
        let (_temp, store, _) = published_store();
        let migrated = store.migrate_retest_schema(&store.inspect_retest_document().unwrap()).unwrap();
        let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
        let intent = store.begin_retest(&migrated, "txn", "offer", "rev", &binding(1), &recovery_provenance(RecoveryKind::Journal), &mut reader, 1000).unwrap();
        let mut variants = Vec::new();
        for (field, value) in [("phase", json!("future")), ("committedSuccess", json!(true)),
            ("unexpected", json!(true)), ("preRead", json!(null))] {
            let mut raw = intent.raw.clone();
            raw["retest"]["transaction"][field] = value;
            variants.push(serde_json::to_vec(&raw).unwrap());
        }
        for phase in ["applying", "running", "restoring"] {
            let mut raw = intent.raw.clone();
            raw["retest"]["transaction"]["phase"] = json!(phase);
            raw["retest"]["transaction"]["committedSuccess"] = json!(true);
            variants.push(serde_json::to_vec(&raw).unwrap());
        }
        let mut missing_marker = intent.raw.clone();
        missing_marker["retest"]["transaction"]["phase"] = json!("committed_success");
        variants.push(serde_json::to_vec(&missing_marker).unwrap());
        let mut missing = intent.raw.clone();
        missing["retest"]["transaction"].as_object_mut().unwrap().remove("restoredRead");
        variants.push(serde_json::to_vec(&missing).unwrap());
        variants.push(br#"{"schemaVersion":2,"retest":{"transaction":"#.to_vec());
        for bytes in variants {
            fs::write(store.path(), &bytes).unwrap();
            assert!(store.inspect_retest_document().is_err());
            assert!(store.transition_retest(&intent, RetestPhase::Applying).is_err());
            assert_eq!(fs::read(store.path()).unwrap(), bytes);
        }
    }

    #[test]
    fn retest_refuses_a_valid_same_id_replacement_with_changed_revision() {
        let (_temp, store, _) = published_store();
        let migrated = store.migrate_retest_schema(&store.inspect_retest_document().unwrap()).unwrap();
        let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
        let intent = store.begin_retest(&migrated, "txn", "offer", "rev", &binding(1), &recovery_provenance(RecoveryKind::Journal), &mut reader, 1000).unwrap();
        let mut replacements = Vec::new();
        let mut replacement = intent.raw.clone();
        replacement["retest"]["transaction"]["consumedOffer"]["revision"] = json!("other-revision");
        replacement["retest"]["consumedOffers"][0]["revision"] = json!("other-revision");
        replacements.push(replacement);
        for (field, value) in [("phase", json!("applying")), ("transactionId", json!("other-txn"))] {
            let mut replacement = intent.raw.clone();
            replacement["retest"]["transaction"][field] = value;
            replacements.push(replacement);
        }
        let mut replacement = intent.raw.clone();
        replacement["retest"]["transaction"]["preRead"]["readAtMs"] = json!(1001);
        replacements.push(replacement);
        let mut replacement = intent.raw.clone();
        replacement["retest"]["transaction"]["recoveryProvenance"]["recoveryOutcome"] = json!("already-stock");
        replacements.push(replacement);
        let mut replacement = intent.raw.clone();
        let mut other_tuple = tuple(); other_tuple.core_offset_mhz = Some(51.0);
        replacement["retest"]["transaction"]["preTuple"] = serde_json::to_value(&other_tuple).unwrap();
        replacement["retest"]["transaction"]["preRead"]["tupleDigest"] = json!(other_tuple.digest());
        replacements.push(replacement);
        for replacement in replacements {
            let bytes = serde_json::to_vec(&replacement).unwrap();
            fs::write(store.path(), &bytes).unwrap();
            assert!(store.inspect_retest_document().is_ok());
            assert!(store.transition_retest(&intent, RetestPhase::Applying).is_err());
            assert_eq!(fs::read(store.path()).unwrap(), bytes);
        }
    }

    #[test]
    fn retest_restore_needs_complete_verified_read_before_clear() {
        let (_temp, store, _) = published_store();
        let migrated = store.migrate_retest_schema(&store.inspect_retest_document().unwrap()).unwrap();
        let mut reader = ScriptedReader { reads: vec![Ok(tuple())] };
        let intent = store.begin_retest(&migrated, "txn", "offer", "rev", &binding(1), &recovery_provenance(RecoveryKind::Journal), &mut reader, 1000).unwrap();
        let restoring = store.transition_retest(&intent, RetestPhase::Restoring).unwrap();
        assert!(store.clear_retest(&restoring).is_err());
        let mut changed = tuple(); changed.core_offset_mhz = Some(51.0);
        let mut reader = ScriptedReader { reads: vec![Ok(changed), Ok(tuple())] };
        assert!(store.verify_retest_restore(&restoring, &mut reader, 1001).is_err());
        assert_eq!(store.inspect_retest_document().unwrap().raw, restoring.raw);
        let verified = store.verify_retest_restore(&restoring, &mut reader, 1002).unwrap();
        assert!(store.clear_retest(&verified).is_ok());
    }

    #[test]
    fn retest_before_intent_read_failure_never_consumes_offer() {
        let (_temp, store, _) = published_store();
        let old = store.inspect_retest_document().unwrap();
        let mut reader = ScriptedReader { reads: vec![Err("read failed".into())] };
        assert!(store.begin_retest(&old, "txn", "offer", "rev", &binding(1), &recovery_provenance(RecoveryKind::Journal), &mut reader, 1000).is_err());
        assert_eq!(store.inspect_retest_document().unwrap().raw, old.raw);
        let migrated = store.migrate_retest_schema(&old).unwrap();
        let mut reader = ScriptedReader { reads: vec![Err("read failed".into())] };
        assert!(store.begin_retest(&migrated, "txn", "offer", "rev", &binding(1), &recovery_provenance(RecoveryKind::Journal), &mut reader, 1000).is_err());
        assert_eq!(store.inspect_retest_document().unwrap().raw, migrated.raw);
    }

    fn checkpoint_at(store: &TuningCheckpointStore, generation: u64) -> TuningCheckpoint {
        let mut checkpoint = qualify_candidate(observation(generation), &store.current().unwrap().ledger).unwrap();
        checkpoint.pre_sweep_digest = tuple().digest();
        checkpoint
    }

    fn published_store() -> (Temp, TuningCheckpointStore, TuningCheckpoint) {
        let (temp, store) = prepared_store();
        let intent = store.begin_write(begin_request(0)).unwrap();
        store.complete_write(&intent, WriteOutcome::Completed, Some(&tuple()), 200).unwrap();
        let checkpoint = checkpoint_at(&store, 1);
        store.publish(&checkpoint).unwrap();
        store.enable_accepted_tuple_recovery().unwrap();
        (temp, store, checkpoint)
    }

    #[test]
    fn accepted_tuple_recovery_stays_disabled_until_mediation_is_complete() {
        let (_temp, store) = prepared_store();
        let intent = store.begin_write(begin_request(0)).unwrap();
        store.complete_write(&intent, WriteOutcome::Completed, Some(&tuple()), 200).unwrap();
        let checkpoint = checkpoint_at(&store, 1);
        store.publish(&checkpoint).unwrap();
        // A stored checkpoint alone is not authority: an unaccounted mutation
        // path would make it unsound, so the default is baseline-only.
        assert!(matches!(store.restore_authority(&identity(), true, Some(journal_ref())),
            RestoreAuthority::BaselineOnly { tuple: Some(_), .. }));
        store.enable_accepted_tuple_recovery().unwrap();
        assert!(matches!(store.restore_authority(&identity(), true, Some(journal_ref())),
            RestoreAuthority::Checkpoint { current_proof: true, .. }));
    }

    #[test]
    fn only_a_qualifying_host_window_becomes_a_checkpoint() {
        let ledger = WriteLedger { generation: 1, ..Default::default() };
        assert!(qualify_candidate(observation(1), &ledger).is_ok());
        for (outcome, run_outcome) in [
            (HostOutcome::Benign, "warning"), (HostOutcome::Inconclusive, "warning"),
            (HostOutcome::Setting, "passed"), (HostOutcome::Fatal, "aborted"),
        ] {
            let mut candidate = observation(1);
            candidate.stability.outcome = outcome;
            candidate.stability.run_outcome = run_outcome.into();
            assert_eq!(qualify_candidate(candidate, &ledger).unwrap_err(),
                CheckpointRefusal::StabilityNotQualifying, "{outcome:?}");
        }
        // Missing VRAM coverage and zero artifact coverage are refused even
        // when the classifier called the run a pass.
        let mut candidate = observation(1);
        candidate.stability.coverage.observed_axes.remove(&Axis::Vram);
        assert_eq!(qualify_candidate(candidate, &ledger).unwrap_err(),
            CheckpointRefusal::StabilityCoverage);
        let mut candidate = observation(1);
        candidate.stability.coverage.artifact_checks = 0;
        assert_eq!(qualify_candidate(candidate, &ledger).unwrap_err(),
            CheckpointRefusal::StabilityCoverage);
    }

    #[test]
    fn a_window_that_does_not_cover_every_checkpoint_axis_is_refused() {
        // A core-only window is internally valid (required is a subset of
        // observed) but it cannot prove a five-axis checkpoint.
        let ledger = WriteLedger { generation: 1, ..Default::default() };
        let mut candidate = observation(1);
        candidate.stability.coverage.required_axes = [Axis::Core].into();
        assert_eq!(qualify_candidate(candidate, &ledger).unwrap_err(),
            CheckpointRefusal::StabilityCoverage);
    }

    #[test]
    fn renderer_asserted_evidence_is_never_authority() {
        let ledger = WriteLedger { generation: 1, ..Default::default() };
        let mut observation = observation(1);
        observation.stability.source = EvidenceSource::Renderer;
        assert_eq!(qualify_candidate(observation, &ledger).unwrap_err(),
            CheckpointRefusal::StabilityNotHostSourced);

        // A renderer JSON document claiming a pass deserializes into the same
        // shape and is still refused: provenance is checked, not trusted.
        let value = serde_json::to_value(window(&binding(1), &identity())).unwrap();
        let mut forged_value = value;
        forged_value["source"] = json!("renderer");
        let forged: StabilityWindow = serde_json::from_value(forged_value).unwrap();
        assert_eq!(forged.qualifies(&identity(), &binding(1), &axes()).unwrap_err(),
            CheckpointRefusal::StabilityNotHostSourced);

        // The native classifier ignores a renderer "passed" hint when the run
        // actually saw a TDR.
        let report = json!({"sampleCount": 10, "workloadEvidence": true, "artifactChecks": 12,
            "tdrCount": 1, "outcomeHint": "passed"});
        assert_eq!(qualify_host_window(host_facts(), &report).unwrap_err(),
            CheckpointRefusal::StabilityNotQualifying);
    }

    #[test]
    fn a_deserialized_host_source_is_not_host_authority() {
        // The persisted text says "host", but deserialization alone is not a
        // native observation: a document supplied from outside the host must
        // not mint host authority.
        let value = serde_json::to_value(window(&binding(1), &identity())).unwrap();
        assert_eq!(value["source"], json!("host"));
        let deserialized: StabilityWindow = serde_json::from_value(value).unwrap();
        assert_eq!(deserialized.qualifies(&identity(), &binding(1), &axes()).unwrap_err(),
            CheckpointRefusal::StabilityNotHostSourced);

        let mut candidate = observation(1);
        candidate.before = serde_json::from_value(
            serde_json::to_value(ReadProvenance::host(&tuple(), &binding(1), 1_000)).unwrap()).unwrap();
        assert_eq!(qualify_candidate(candidate, &WriteLedger { generation: 1, ..Default::default() }).unwrap_err(),
            CheckpointRefusal::StabilityNotHostSourced);

        // The store's own host-owned read path re-adopts persisted evidence,
        // so a real published checkpoint still restores after a restart.
        let (_temp, store, _checkpoint) = published_store();
        assert!(matches!(store.restore_authority(&identity(), true, Some(journal_ref())),
            RestoreAuthority::Checkpoint { .. }));
    }

    fn host_facts() -> HostWindowFacts {
        HostWindowFacts {
            window_id: "window-host-1".into(), identity: identity(), binding: binding(1),
            observed_axes: axes(), required_axes: axes(),
            artifact_checks: 12, required_artifact_checks: 1,
            whea_available: true, other_coverage_complete: true,
            duration_ms: 30_000, required_duration_ms: 30_000,
            started_at_ms: 1_000, finished_at_ms: 31_000,
        }
    }

    #[test]
    fn native_window_qualification_extends_to_vram_and_multi_axis_windows() {
        let report = json!({"sampleCount": 10, "workloadEvidence": true,
            "artifactChecks": 12, "wheaAvailable": true});
        let window = qualify_host_window(host_facts(), &report).unwrap();
        assert_eq!(window.source(), EvidenceSource::Host);
        assert_eq!(window.outcome, HostOutcome::Pass);
        assert!(window.coverage.required_axes.contains(&Axis::Vram));
        assert_eq!(required_axes_for(&axes()), axes());

        let mut missing_vram = host_facts();
        missing_vram.observed_axes.remove(&Axis::Vram);
        assert_eq!(qualify_host_window(missing_vram, &report).unwrap_err(),
            CheckpointRefusal::StabilityWindowInvalid);

        let mut no_artifact_proof = host_facts();
        no_artifact_proof.artifact_checks = 0;
        assert_eq!(qualify_host_window(no_artifact_proof, &report).unwrap_err(),
            CheckpointRefusal::StabilityWindowInvalid);

        // A report the classifier calls inconclusive can never qualify even
        // though the host facts look complete.
        let inconclusive = json!({"sampleCount": 10, "workloadEvidence": true,
            "artifactChecks": 12, "wheaAvailable": true, "allocationComplete": false});
        assert_eq!(qualify_host_window(host_facts(), &inconclusive).unwrap_err(),
            CheckpointRefusal::StabilityNotQualifying);
    }

    #[test]
    fn missing_stale_or_changed_device_checkpoints_grant_no_authority() {
        let (_temp, store, checkpoint) = published_store();
        assert!(matches!(store.restore_authority(&identity(), true, Some(journal_ref())),
            RestoreAuthority::Checkpoint { current_proof: true, .. }));

        // A changed physical identity or capability fingerprint refuses it.
        let mut moved = identity();
        moved.device_key = "pci:0x8086:0xe20b@4:0.0".into();
        assert!(matches!(store.restore_authority(&moved, true, Some(journal_ref())),
            RestoreAuthority::BaselineOnly { tuple: None, .. }));
        let changed_caps = CheckpointIdentity::from_capabilities(
            &identity().device_key, &json!({"ranges": {}})).unwrap();
        assert!(matches!(store.restore_authority(&changed_caps, true, Some(journal_ref())),
            RestoreAuthority::BaselineOnly { .. }));

        // No journal, a different journal run, or a fatal policy refuses it.
        assert!(matches!(store.restore_authority(&identity(), true, None),
            RestoreAuthority::BaselineOnly { .. }));
        let other = JournalRef { run_id: "run-other", ..journal_ref() };
        assert!(matches!(store.restore_authority(&identity(), true, Some(other)),
            RestoreAuthority::BaselineOnly { .. }));
        assert!(matches!(store.restore_authority(&identity(), false, Some(journal_ref())),
            RestoreAuthority::BaselineOnly { .. }));

        // The stored checkpoint itself is the one proven above.
        assert_eq!(store.current().unwrap().last_passing, Some(checkpoint));
    }

    #[test]
    fn takeover_journal_selection_respects_real_settlement_and_identity() {
        use super::super::auto_oc_journal::{AutoOcJournalStore, fail_next_journal_read};
        let (temp, store, _) = published_store();
        let journal = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        assert!(takeover_journal_association(&journal).unwrap().is_none());
        assert!(matches!(store.restore_authority(&identity(), true, None), RestoreAuthority::BaselineOnly { .. }));
        let mut record = json!({
            "schemaVersion": 1, "runId": "run-abc", "deviceKey": "pci:0x8086:0xe20b@3:0.0",
            "phase": "applying", "attempt": 1, "targetMhz": 50, "lastVerifiedMhz": 25,
            "stockPowerLimit": 100.0, "stockTempLimit": 90.0, "stockFanMode": "auto",
            "startedAt": "2026-11-30T00:00:00Z", "updatedAt": "2026-11-30T00:01:00Z"
        });
        journal.write(&record).unwrap();
        let pending = takeover_journal_association(&journal).unwrap().unwrap();
        assert!(matches!(store.restore_authority(&identity(), true, Some(JournalRef::from_journal(&pending))),
            RestoreAuthority::BaselineOnly { .. }));
        record["phase"] = json!("completed");
        journal.write(&record).unwrap();
        let settled = takeover_journal_association(&journal).unwrap().unwrap();
        assert!(matches!(store.restore_authority(&identity(), true, Some(JournalRef::from_journal(&settled))),
            RestoreAuthority::Checkpoint { .. }));
        let mut changed = identity();
        changed.device_key = "pci:0x8086:0xe20b@4:0.0".into();
        assert!(matches!(store.restore_authority(&changed, true, Some(JournalRef::from_journal(&settled))),
            RestoreAuthority::BaselineOnly { .. }));
        record["runId"] = json!("different-run");
        journal.write(&record).unwrap();
        let wrong_run = takeover_journal_association(&journal).unwrap().unwrap();
        assert!(matches!(store.restore_authority(&identity(), true, Some(JournalRef::from_journal(&wrong_run))),
            RestoreAuthority::BaselineOnly { .. }));
        record["runId"] = json!("run-abc");
        record["deviceKey"] = json!("pci:0x8086:0xe20b@4:0.0");
        journal.write(&record).unwrap();
        let wrong_device = takeover_journal_association(&journal).unwrap().unwrap();
        assert!(matches!(store.restore_authority(&identity(), true, Some(JournalRef::from_journal(&wrong_device))),
            RestoreAuthority::BaselineOnly { .. }));
        fail_next_journal_read();
        assert!(takeover_journal_association(&journal).is_err());
    }

    #[test]
    fn a_pending_journal_withdraws_checkpoint_authority() {
        let (_temp, store, _checkpoint) = published_store();
        // The Auto-OC journal is mid-apply or crashed-pending: a write may have
        // landed that is not the checkpoint, so the accepted tuple is not
        // authority until the journal settles (the candidate rule refuses the
        // same state as a competing operation).
        let pending = JournalRef { pending: true, ..journal_ref() };
        assert!(matches!(store.restore_authority(&identity(), true, Some(pending)),
            RestoreAuthority::BaselineOnly { tuple: Some(_), .. }));
        // The same journal once settled still grants the checkpoint.
        assert!(matches!(store.restore_authority(&identity(), true, Some(journal_ref())),
            RestoreAuthority::Checkpoint { .. }));
    }

    #[test]
    fn intervening_and_unaccounted_mutations_invalidate_the_candidate() {
        let ledger = WriteLedger { generation: 1, ..Default::default() };
        for event in [
            InterveningEvent::Write { generation: 1 }, InterveningEvent::DeviceChange,
            InterveningEvent::Reset, InterveningEvent::UnknownMutation,
            InterveningEvent::Timeout, InterveningEvent::CompetingOperation,
        ] {
            let mut observation = observation(1);
            observation.events = vec![event.clone()];
            assert_eq!(qualify_candidate(observation, &ledger).unwrap_err(),
                event.refusal(), "{event:?}");
        }
        // A checkpoint proven at an older generation is stale for the current
        // candidate: the write ledger moved on.
        let stale = WriteLedger { generation: 2, ..Default::default() };
        assert_eq!(qualify_candidate(observation(1), &stale).unwrap_err(),
            CheckpointRefusal::BindingStale);

        // A dispatched-but-unrecorded write blocks publication...
        let (_temp, store) = prepared_store();
        store.begin_write(begin_request(0)).unwrap();
        let document = store.current().unwrap();
        assert_eq!(qualify_candidate(observation(1), &document.ledger).unwrap_err(),
            CheckpointRefusal::WritePending);
        // ...and an explicitly unaccounted mutation invalidates the checkpoint.
        store.note_unaccounted("driver reset observed", 500).unwrap();
        assert!(matches!(store.restore_authority(&identity(), true, Some(journal_ref())),
            RestoreAuthority::BaselineOnly { .. }));
    }

    #[test]
    fn a_write_intent_is_persisted_before_dispatch_and_a_crash_leaves_no_authority() {
        let (temp, store) = prepared_store();
        let intent = store.begin_write(begin_request(0)).unwrap();
        // The intent is on disk before any setter could run.
        let reopened = TuningCheckpointStore::new(temp.0.clone()).unwrap();
        assert_eq!(reopened.current().unwrap().ledger.pending, Some(intent.clone()));
        assert!(matches!(reopened.restore_authority(&identity(), true, Some(journal_ref())),
            RestoreAuthority::BaselineOnly { .. }));
        // A second write is refused while the first is dispatched.
        assert!(reopened.begin_write(begin_request(1)).is_err());
        // A forged or stale completion is refused and never clears the intent.
        let mut forged = intent.clone();
        forged.reason = "something else".into();
        assert!(reopened.complete_write(&forged, WriteOutcome::Completed, None, 1).is_err());
        assert!(reopened.current().unwrap().ledger.pending.is_some());
        // A fresh complete read resolves the crash; the generation stays
        // advanced, so an older tuple can never look untouched.
        reopened.resolve_pending_after_crash(&tuple(), 400).unwrap();
        let document = reopened.current().unwrap();
        assert!(document.ledger.pending.is_none());
        assert_eq!(document.ledger.generation, 1);
        assert_eq!(document.ledger.records[0].observed, Some(tuple()));
    }

    #[test]
    fn a_write_requires_the_pre_sweep_capture_of_its_own_run() {
        let temp = Temp::new();
        let store = TuningCheckpointStore::new(temp.0.clone()).unwrap();
        // No pre-sweep evidence: no GPU mutation may be dispatched.
        assert!(store.begin_write(begin_request(0)).is_err());
        store.capture_pre_sweep(&identity(), &binding(0), &tuple(), 50).unwrap();
        // Another run's capture is not this run's baseline.
        let other = CheckpointBinding { run_id: "run-other".into(), ..binding(0) };
        assert!(store.begin_write(BeginWriteRequest { binding: other, ..begin_request(0) }).is_err());
        // The bound run proceeds.
        assert!(store.begin_write(begin_request(0)).is_ok());
    }

    #[test]
    fn every_persistence_transition_keeps_authority_honest() {
        let (_temp, store) = prepared_store();
        // After the pre-sweep capture: baseline tuple only.
        assert!(matches!(store.restore_authority(&identity(), true, Some(journal_ref())),
            RestoreAuthority::BaselineOnly { tuple: Some(ref tuple), .. } if *tuple == self::tuple()));
        // After the write intent: no tuple authority at all.
        let intent = store.begin_write(begin_request(0)).unwrap();
        assert!(matches!(store.restore_authority(&identity(), true, Some(journal_ref())),
            RestoreAuthority::BaselineOnly { .. }));
        // After the write completed but before publication: still baseline.
        store.complete_write(&intent, WriteOutcome::Completed, Some(&tuple()), 200).unwrap();
        assert!(matches!(store.restore_authority(&identity(), true, Some(journal_ref())),
            RestoreAuthority::BaselineOnly { .. }));
        // After publication: current proof.
        let checkpoint = checkpoint_at(&store, 1);
        store.publish(&checkpoint).unwrap();
        store.enable_accepted_tuple_recovery().unwrap();
        assert!(matches!(store.restore_authority(&identity(), true, Some(journal_ref())),
            RestoreAuthority::Checkpoint { current_proof: true, .. }));
        // A later dispatched write withdraws current proof...
        let second = store.begin_write(begin_request(1)).unwrap();
        assert!(matches!(store.restore_authority(&identity(), true, Some(journal_ref())),
            RestoreAuthority::BaselineOnly { .. }));
        // ...and after a crash resolution it is a historical candidate.
        store.resolve_pending_after_crash(&tuple(), 400).unwrap();
        assert!(matches!(store.restore_authority(&identity(), true, Some(journal_ref())),
            RestoreAuthority::Checkpoint { current_proof: false, .. }));
        let _ = second;
    }

    #[test]
    fn a_failed_rung_never_replaces_the_last_passing_checkpoint() {
        let (_temp, store, checkpoint) = published_store();
        store.record_failure(FailedCandidate {
            rung: 3, reason: "the Stability window failed".into(),
            tuple: None, stability_window_id: Some("window-3".into()), at_ms: 900,
        }).unwrap();
        let document = store.current().unwrap();
        assert_eq!(document.last_passing, Some(checkpoint));
        assert_eq!(document.last_failure.unwrap().rung, 3);
    }

    #[test]
    fn torn_corrupt_and_old_documents_are_refused_and_never_overwritten() {
        let temp = Temp::new();
        let store = TuningCheckpointStore::new(temp.0.clone()).unwrap();
        let path = store.path();
        for bytes in [
            br#"{"schemaVersion":1,"#.as_slice(),
            b"not json".as_slice(),
            br#"{"schemaVersion":999}"#.as_slice(),
            br#"{"schemaVersion":1,"ledger":{"generation":2,"pending":{"generation":1}}}"#.as_slice(),
        ] {
            fs::write(&path, bytes).unwrap();
            assert!(store.current().is_err());
            assert!(store.begin_write(begin_request(0)).is_err());
            assert_eq!(fs::read(&path).unwrap(), bytes, "unreadable evidence was overwritten");
        }
    }

    #[test]
    fn an_incomplete_or_partial_tuple_refuses_the_sweep_and_the_restore() {
        let temp = Temp::new();
        let store = TuningCheckpointStore::new(temp.0.clone()).unwrap();
        // A retained axis whose read failed is not a baseline absence.
        let mut partial = tuple();
        partial.vram_freq_raw = None;
        assert!(partial.validate().is_err());
        assert!(store.capture_pre_sweep(&identity(), &binding(0), &partial, 1).is_err());
        assert!(store.current().unwrap().pre_sweep.is_none());

        struct Failing;
        impl TupleReader for Failing {
            fn read_complete_tuple(&mut self) -> Result<RawTuple, String> { Err("IGCL read failed".into()) }
        }
        assert!(capture_pre_sweep_from_reader(&store, &mut Failing, &identity(), &binding(0), 1).is_err());

        // A persisted checkpoint whose tuple lost an axis is refused whole.
        let (_temp2, published, _checkpoint) = published_store();
        let mut value: Value = serde_json::from_slice(&fs::read(published.path()).unwrap()).unwrap();
        value["lastPassing"]["tuple"]["vramFreqRaw"] = Value::Null;
        fs::write(published.path(), serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(published.current().is_err());
        assert!(matches!(published.restore_authority(&identity(), true, Some(journal_ref())),
            RestoreAuthority::BaselineOnly { tuple: None, .. }));
    }

    #[test]
    fn an_explicit_default_is_not_a_baseline_absence() {
        let mut explicit = tuple();
        explicit.vram_freq_raw = Some(0.0);
        let mut baseline = tuple();
        baseline.vram_freq_raw = None;
        baseline.retained_axes.remove(&Axis::Vram);
        assert!(!explicit.matches(&baseline));
        assert_ne!(explicit.digest(), baseline.digest());
        let round_trip: RawTuple = serde_json::from_value(serde_json::to_value(&explicit).unwrap()).unwrap();
        assert_eq!(round_trip.vram_freq_raw, Some(0.0));
        // A value on a non-retained axis is invalid, never silently baseline.
        let mut invalid = baseline;
        invalid.vram_freq_raw = Some(0.0);
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn checkpoint_reads_do_not_borrow_the_lkg_adoption_allowance() {
        // tuning_lkg adopts an LKG curve within max(50 MHz, one device step).
        // A checkpoint is exact: the same 50 MHz re-solve is a read mismatch.
        let ledger = WriteLedger { generation: 1, ..Default::default() };
        let mut observation = observation(1);
        observation.read_after.vf_curve = Some(curve().into_iter()
            .map(|point| VfCurvePoint { freq_mhz: point.freq_mhz - 50.0, ..point }).collect());
        assert_eq!(qualify_candidate(observation, &ledger).unwrap_err(),
            CheckpointRefusal::ReadMismatch);
    }

    #[test]
    fn persisted_records_hold_correlation_ids_only() {
        let (_temp, store, _checkpoint) = published_store();
        let text = fs::read_to_string(store.path()).unwrap().to_lowercase();
        for forbidden in ["token", "secret", "password", "credential", "privatekey"] {
            assert!(!text.contains(forbidden), "persisted session material: {forbidden}");
        }
        assert!(text.contains("session-1-42"), "the correlation id is expected");
    }

    struct ScriptedReader { reads: Vec<Result<RawTuple, String>> }
    impl TupleReader for ScriptedReader {
        fn read_complete_tuple(&mut self) -> Result<RawTuple, String> {
            if self.reads.is_empty() { return Err("no more reads".into()); }
            self.reads.remove(0)
        }
    }
    struct ScriptedWindows { windows: Vec<Result<StabilityWindow, String>> }
    impl StabilityWindowRunner for ScriptedWindows {
        fn run_qualifying_window(&mut self, _identity: &CheckpointIdentity,
            _binding: &CheckpointBinding, _axes: &BTreeSet<Axis>)
            -> Result<StabilityWindow, String> {
            if self.windows.is_empty() { return Err("no window".into()); }
            self.windows.remove(0)
        }
    }

    #[test]
    fn the_candidate_sequence_reads_runs_the_window_and_rereads() {
        let (_temp, store) = prepared_store();
        let binding = binding(0);
        let mut reader = ScriptedReader { reads: vec![Ok(tuple()), Ok(tuple())] };
        let mut windows = ScriptedWindows { windows: vec![Ok(window(&binding, &identity()))] };
        let checkpoint = run_candidate(&store, &mut reader, &mut windows, &identity(),
            &binding, 1, "checkpoint-seq", 900).unwrap();
        assert_eq!(checkpoint.tuple, tuple());
        assert_eq!(checkpoint.pre_sweep_digest, tuple().digest());

        // The second complete read must match the first.
        let mut changed = tuple();
        changed.core_offset_mhz = Some(75.0);
        let mut reader = ScriptedReader { reads: vec![Ok(tuple()), Ok(changed)] };
        let mut windows = ScriptedWindows { windows: vec![Ok(window(&binding, &identity()))] };
        assert_eq!(run_candidate(&store, &mut reader, &mut windows, &identity(),
            &binding, 1, "checkpoint-mismatch", 900).unwrap_err(),
            CheckpointRefusal::ReadMismatch);

        // A window the runner did not observe as host evidence is refused.
        let mut reader = ScriptedReader { reads: vec![Ok(tuple()), Ok(tuple())] };
        let mut forged = window(&binding, &identity());
        forged.source = EvidenceSource::Renderer;
        let mut windows = ScriptedWindows { windows: vec![Ok(forged)] };
        assert_eq!(run_candidate(&store, &mut reader, &mut windows, &identity(),
            &binding, 1, "checkpoint-forged", 900).unwrap_err(),
            CheckpointRefusal::StabilityNotHostSourced);

        // A competing write during the window is intervening evidence.
        struct WritingWindows<'a> {
            store: &'a TuningCheckpointStore, binding: CheckpointBinding,
            identity: CheckpointIdentity,
        }
        impl StabilityWindowRunner for WritingWindows<'_> {
            fn run_qualifying_window(&mut self, _identity: &CheckpointIdentity,
                _binding: &CheckpointBinding, _axes: &BTreeSet<Axis>)
                -> Result<StabilityWindow, String> {
                let intent = self.store.begin_write(BeginWriteRequest {
                    axes: axes(), target: tuple(), reason: "competing apply".into(),
                    binding: self.binding.clone(), at_ms: 950,
                }).unwrap();
                self.store.complete_write(&intent, WriteOutcome::Completed, Some(&tuple()), 960).unwrap();
                Ok(window(&self.binding, &self.identity))
            }
        }
        let mut reader = ScriptedReader { reads: vec![Ok(tuple()), Ok(tuple())] };
        let mut windows = WritingWindows { store: &store, binding: binding.clone(), identity: identity() };
        assert_eq!(run_candidate(&store, &mut reader, &mut windows, &identity(),
            &binding, 1, "checkpoint-intervened", 900).unwrap_err(),
            CheckpointRefusal::InterveningWrite);
    }

    use super::super::tuning_takeover::{TakeoverPhase, TakeoverReason};

    fn takeover_record(id: &str, run: &str) -> TakeoverRecord {
        TakeoverRecord::new(id, run, 2, TakeoverReason::LivenessTimeout, 100).unwrap()
    }

    fn recovery_report(verified: bool) -> TakeoverRecoveryReport {
        TakeoverRecoveryReport {
            authority: "pre-sweep-baseline".into(), target_axes: axes(),
            verified, mismatched_axes: if verified { vec![] } else { vec![Axis::Vram] },
            error: if verified { None } else { Some("read-back mismatch".into()) },
            settled_at_ms: 500,
        }
    }

    #[test]
    fn a_takeover_is_durable_blocking_and_settles_only_on_a_verified_restore() {
        let (_temp, store) = prepared_store();
        let record = takeover_record("takeover-1", "run-abc");
        assert_eq!(store.record_takeover(&record).unwrap(), record);
        // Persisted and blocking.
        assert!(store.takeover().unwrap().unwrap().blocks_tuning());
        // A competing takeover never replaces it.
        assert!(store.record_takeover(&takeover_record("takeover-2", "run-abc")).is_err());
        // A proven drain is recorded.
        let record = store.record_takeover_drain("takeover-1",
            DrainReport { drained: true, waited_ms: 5, outstanding_at_deadline: 0 }).unwrap();
        assert_eq!(record.phase, TakeoverPhase::Drained);
        // An unverified restore is kept visible and cannot be cleared.
        let failed = store.record_takeover_recovery("takeover-1", recovery_report(false)).unwrap();
        assert_eq!(failed.phase, TakeoverPhase::Failed);
        assert!(store.clear_takeover("takeover-1").is_err());
        assert!(store.takeover().unwrap().unwrap().blocks_tuning());
    }

    #[test]
    fn a_verified_restore_is_durable_before_the_takeover_is_cleared() {
        let (_temp, store) = prepared_store();
        store.record_takeover(&takeover_record("takeover-1", "run-abc")).unwrap();
        store.record_takeover_drain("takeover-1",
            DrainReport { drained: true, waited_ms: 1, outstanding_at_deadline: 0 }).unwrap();
        let restored = store.record_takeover_recovery("takeover-1", recovery_report(true)).unwrap();
        assert!(restored.may_clear());
        // The durable document already carries the verification.
        assert!(store.takeover().unwrap().unwrap().may_clear());
        store.clear_takeover("takeover-1").unwrap();
        assert!(store.takeover().unwrap().is_none());
        // The pre-sweep baseline is kept as evidence.
        assert!(store.current().unwrap().pre_sweep.is_some());
    }

    #[test]
    fn a_new_sweep_supersedes_only_a_settled_run_and_keeps_the_generation() {
        let (_temp, store) = prepared_store();
        let intent = store.begin_write(begin_request(0)).unwrap();
        store.complete_write(&intent, WriteOutcome::Completed, Some(&tuple()), 200).unwrap();
        let next = CheckpointBinding { run_id: "run-next".into(), ..binding(1) };
        // The previous run is still live: refused.
        assert!(store.begin_sweep(&identity(), &next, &tuple(), 300, false).is_err());
        // Settled: the new baseline may replace it, but the ledger keeps its
        // monotonic generation.
        let record = store.begin_sweep(&identity(), &next, &tuple(), 300, true).unwrap();
        assert_eq!(record.binding.run_id, "run-next");
        let document = store.current().unwrap();
        assert_eq!(document.ledger.generation, 1);
        assert_eq!(document.journal_run_id.as_deref(), Some("run-next"));
    }

    #[test]
    fn an_unresolved_takeover_blocks_a_new_sweep() {
        let (_temp, store) = prepared_store();
        store.record_takeover(&takeover_record("takeover-1", "run-abc")).unwrap();
        let next = CheckpointBinding { run_id: "run-next".into(), ..binding(0) };
        let refusal = store.begin_sweep(&identity(), &next, &tuple(), 300, true).unwrap_err();
        assert!(refusal.contains("takeover"));
    }
}

