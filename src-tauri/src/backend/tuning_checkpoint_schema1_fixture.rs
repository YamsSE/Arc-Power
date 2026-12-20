// Host-owned tuning checkpoint authority (VRAM-recovery Phase 2).
//
// Why this exists: a tuned tuple (power, core, voltage, VF, VRAM) may only be
// used as a recovery candidate when the NATIVE HOST proved it - not when the
// renderer says it did. This module owns that proof:
//
// - the complete raw supported tuple is read by the host, in native units;
// - the pre-sweep tuple is captured and durably recorded BEFORE the first
//   sweep write, or the sweep is refused;
// - each candidate is published only after a qualifying, identity-bound host
//   Stability window and a complete post-window re-read that matches;
// - every GPU mutation path is expected to take a persisted write intent from
//   this coordinator BEFORE dispatching, so a crash cannot make a later tuple
//   look untouched;
// - the record is a versioned sidecar written with the existing atomic
//   temp-file + replace discipline, and an unreadable document is never
//   overwritten.
//
// IDs (run, session, window, checkpoint) are CORRELATION values, never
// authentication secrets: nothing here logs or persists session material.
//
// The checkpoint is NOT a last-known-good substitute. `tuning_lkg` keeps its
// own session-scoped adoption rules; a checkpoint never feeds it and never
// relaxes its VF adoption tolerance.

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

/// Sidecar schema of the checkpoint document. A different version is refused
/// and never overwritten: it may carry evidence this build cannot interpret.
pub const CHECKPOINT_SCHEMA_VERSION: u64 = 1;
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
}

impl Default for CheckpointDocument {
    fn default() -> Self {
        Self {
            schema_version: CHECKPOINT_SCHEMA_VERSION,
            journal_run_id: None, journal_device_key: None,
            mediation_complete: false,
            pre_sweep: None, last_passing: None, last_failure: None,
            ledger: WriteLedger::default(), takeover: None,
        }
    }
}

impl CheckpointDocument {
    /// Strict whole-document validation. Any failure means the document grants
    /// no checkpoint authority, and the store refuses to overwrite it.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != CHECKPOINT_SCHEMA_VERSION {
            return Err(format!("unsupported checkpoint schemaVersion {}", self.schema_version));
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
    }

    /// Whether the last passing checkpoint is still the CURRENT hardware proof
    /// (no write since it was published) or only a historical candidate.
    pub fn checkpoint_is_current(&self) -> bool {
        self.last_passing.as_ref().is_some_and(|checkpoint|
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
        let mut document: CheckpointDocument = serde_json::from_value(previous)
            .map_err(|error| format!("the tuning checkpoint has an invalid format: {error}"))?;
        // The sidecar is host-owned, so this read path may adopt its evidence
        // as host authority. A value deserialized anywhere else keeps none.
        document.adopt_host_evidence();
        document.validate()?;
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
            let mut document = Self::parse(previous)?;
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
            let mut document = Self::parse(previous)?;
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
            let mut document = Self::parse(previous)?;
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
            let mut document = Self::parse(previous)?;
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
            let mut document = Self::parse(previous)?;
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
            let mut document = Self::parse(previous)?;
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
            let mut document = Self::parse(previous)?;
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
            let mut document = Self::parse(previous)?;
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
            let mut document = Self::parse(previous)?;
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
            let mut document = Self::parse(previous)?;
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
            let mut document = Self::parse(previous)?;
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
            let mut document = Self::parse(previous)?;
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
            let mut document = Self::parse(previous)?;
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

