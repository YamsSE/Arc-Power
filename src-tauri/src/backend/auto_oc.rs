//! Auto Tuning for Battlemage: the pure planning layer.
//!
//! This is the fixture-testable half of `docs/auto-oc-b-series.md`: preflight
//! refusals, the bounded +step plan, the durable journal record and the sweep
//! state machine. It never touches a GPU. The renderer-run staged sweep is the
//! live path; the native `auto-oc-gate` only decides whether it may run.

use super::vf_curve::{VfCurvePoint, VF_MIN_POINTS};
use serde::{Deserialize, Serialize};

pub const OFFSET_STEP_MHZ: i64 = 25;

/// Pure Auto Tuning live-gate decision used by the native `auto-oc-gate`
/// command. A mock host never runs live; otherwise elevation is the only
/// switch, so a release build runs the sweep when elevated. Hardware support,
/// idle Stability Lab, AC power, stock core and the journal stay enforced by
/// the preflight and the runner, not here.
pub fn auto_oc_live_enabled(mock: bool, elevated: bool) -> bool {
    !mock && elevated
}
pub const OFFSET_CAP_MHZ: i64 = 150;
pub const SOAK_WINDOW_SEC: u32 = 75;
pub const ABORT_TEMP_C: f64 = 85.0;
const MAX_STEPS: usize = 24;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Architecture { Alchemist, Battlemage, Other }

/// Everything the preflight needs, supplied by the caller (no hardware reads
/// live here). `on_ac` is `None` when the probe is unavailable, which refuses.
#[derive(Clone, Debug)]
pub struct DeviceFacts {
    pub architecture: Architecture,
    pub integrated: bool,
    pub mobile: bool,
    pub device_keys: usize,
    pub identity_ambiguous: bool,
    pub freq_offset_supported: bool,
    pub freq_offset_min: Option<i64>,
    pub freq_offset_max: Option<i64>,
    pub freq_offset_step: Option<i64>,
    pub fan_mode: Option<String>,
    pub elevated: bool,
    pub on_ac: Option<bool>,
    pub arc_sleep_active: bool,
    pub stability_running: bool,
    pub manual_profile_active: bool,
    pub live_offset_mhz: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refusal { pub code: &'static str, pub message: &'static str }

fn refuse(code: &'static str, message: &'static str) -> Refusal { Refusal { code, message } }

pub const NOT_B_SERIES: Refusal = Refusal { code: "not-b-series", message:
    "Auto Tuning is available on Intel Arc B-series graphics only. Nothing was changed." };
pub const INTEGRATED_OR_MOBILE: Refusal = Refusal { code: "integrated-mobile", message:
    "Auto Tuning does not run on integrated, mobile or hybrid graphics. Nothing was changed." };
pub const AMBIGUOUS_IDENTITY: Refusal = Refusal { code: "ambiguous-identity", message:
    "This GPU could not be identified unambiguously. Nothing was changed." };
pub const NO_FREQUENCY_OFFSET: Refusal = Refusal { code: "no-frequency-offset", message:
    "This GPU does not expose a writable frequency offset. Nothing was changed." };
pub const FAN_NOT_AUTO: Refusal = Refusal { code: "fan-not-auto", message:
    "Auto Tuning requires the fan in Auto mode. Set the fan to Auto and try again. Nothing was changed." };
pub const ON_BATTERY: Refusal = Refusal { code: "ac-power-required", message:
    "Auto Tuning runs on AC power only. Connect the power adapter. Nothing was changed." };
pub const ARC_SLEEP_ACTIVE: Refusal = Refusal { code: "arc-sleep-active", message:
    "Arc Sleep is currently changing the frame limiter. Stop Arc Sleep before running Auto Tuning. Nothing was changed." };
pub const STABILITY_ACTIVE: Refusal = Refusal { code: "stability-active", message:
    "A Stability test run is already active. Wait for it to finish. Nothing was changed." };
pub const NOT_ELEVATED: Refusal = Refusal { code: "not-elevated", message:
    "Auto Tuning needs an elevated Arc Power host. Restart Arc Power as administrator. Nothing was changed." };
pub const MANUAL_PROFILE_ACTIVE: Refusal = Refusal { code: "manual-profile-active", message:
    "A manual profile is active on this GPU. Deactivate it, or reset to stock, before running Auto Tuning. Nothing was changed." };

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoOcPlan {
    /// 0 (stock verification) followed by one entry per +step.
    pub steps_mhz: Vec<i64>,
    pub soak_seconds: u32,
    pub abort_temperature_c: u32,
    pub step_mhz: i64,
    pub cap_mhz: i64,
}

/// Refuse before any journal write or setter, in the design document's order.
pub fn preflight(facts: &DeviceFacts) -> Result<AutoOcPlan, Refusal> {
    if facts.architecture != Architecture::Battlemage { return Err(NOT_B_SERIES); }
    if facts.integrated || facts.mobile { return Err(INTEGRATED_OR_MOBILE); }
    if facts.identity_ambiguous || facts.device_keys != 1 { return Err(AMBIGUOUS_IDENTITY); }
    let (Some(min), Some(max)) = (facts.freq_offset_min, facts.freq_offset_max) else { return Err(NO_FREQUENCY_OFFSET); };
    if !facts.freq_offset_supported || max <= 0 || min >= max { return Err(NO_FREQUENCY_OFFSET); }
    if facts.fan_mode.as_deref() != Some("auto") { return Err(FAN_NOT_AUTO); }
    if facts.on_ac != Some(true) { return Err(ON_BATTERY); }
    if facts.arc_sleep_active { return Err(ARC_SLEEP_ACTIVE); }
    if facts.stability_running { return Err(STABILITY_ACTIVE); }
    if !facts.elevated { return Err(NOT_ELEVATED); }
    if facts.manual_profile_active || facts.live_offset_mhz.is_some_and(|offset| offset != 0) {
        return Err(MANUAL_PROFILE_ACTIVE);
    }
    let step = facts.freq_offset_step.unwrap_or(0).max(OFFSET_STEP_MHZ).max(1);
    let cap = max.min(OFFSET_CAP_MHZ);
    let steps_mhz = plan_steps(min, cap, step);
    Ok(AutoOcPlan { steps_mhz, soak_seconds: SOAK_WINDOW_SEC, abort_temperature_c: ABORT_TEMP_C as u32, step_mhz: step, cap_mhz: cap })
}

/// 0, then +step up to `cap`, never above the device maximum or the step cap.
pub fn plan_steps(min: i64, cap: i64, step: i64) -> Vec<i64> {
    let mut steps = vec![0];
    let mut next = step;
    while next <= cap && steps.len() < MAX_STEPS && next >= min {
        steps.push(next);
        next = match next.checked_add(step) { Some(value) => value, None => break };
    }
    steps
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase { Idle, Approved, Applying, Soaking, StepBack, Restoring, Completed, Aborted }

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SweepEvent { Approve, AppliedVerified, AppliedUnverified, SoakPassed, SoakFailed, SoakInconclusive, Cancel, Suspend, RestoreVerified }

/// The caller resolves every hardware action first; this only advances the
/// bookkeeping. A cancel/suspend never interrupts an in-flight setter.
pub fn advance(phase: Phase, event: SweepEvent) -> Phase {
    use Phase::*;
    use SweepEvent::*;
    match (phase, event) {
        (Completed | Aborted, _) => phase,
        (_, Cancel | Suspend) => Restoring,
        (Idle, Approve) => Approved,
        (Approved, AppliedVerified) => Soaking,
        (Approved | Applying | StepBack, AppliedUnverified) => Restoring,
        (Applying, AppliedVerified) => Soaking,
        (Soaking, SoakPassed) => Applying,
        (Soaking, SoakFailed) => StepBack,
        (Soaking, SoakInconclusive) => Restoring,
        (StepBack, AppliedVerified) => Completed,
        (Restoring, RestoreVerified) => Completed,
        _ => phase,
    }
}

pub const JOURNAL_SCHEMA_VERSION: u64 = 1;
/// Schema v2 adds the VF-curve journal block. v1 journals stay valid.
pub const JOURNAL_SCHEMA_VERSION_VF: u64 = 2;
const VF_JOURNAL_MAX_POINTS: usize = 32;
const VF_JOURNAL_MAX_FREQ_MHZ: f64 = 10_000.0;
/// The documented B580 voltage origin moves across 670-795 mV (+75 mV
/// observed). Recovery tolerates a common origin shift up to 150 mV while
/// requiring identical integer MHz and the same relative voltage shape.
pub const VF_RECOVERY_ORIGIN_TOLERANCE_V: f64 = 0.150;
pub const VF_RECOVERY_SHAPE_TOLERANCE_V: f64 = 0.001;
/// The documented adoption allowance for an LKG restore read-back.
///
/// A stock proof must be EXACT (identical integer MHz): the driver's own
/// defaults are the reference, so anything else is not stock. An LKG proof is
/// different: the recorded curve is a tuple the card already ran, and the
/// driver re-solves the voltage/frequency table when it is written again. The
/// accepted re-solve is therefore per point at most one device step - and never
/// stricter than this floor, so a quiet re-solve on a range that reports no
/// step is still adopted - with the documented 150 mV common-origin drift.
pub const VF_LKG_ADOPTION_FLOOR_MHZ: f64 = 50.0;

/// The adoption allowance for one recorded/live LKG comparison, given the
/// device's own VF frequency step when the caller knows it.
pub(crate) fn vf_lkg_adoption_mhz(step_mhz: f64) -> f64 {
    if step_mhz.is_finite() && step_mhz > 0.0 {
        VF_LKG_ADOPTION_FLOOR_MHZ.max(step_mhz)
    } else {
        VF_LKG_ADOPTION_FLOOR_MHZ
    }
}

/// Schema-v2 VF-curve journal block. The three curves are equal-length
/// snapshots of the stock reference, the exact restore target and the last
/// verified applied curve; they let boot recovery prove whether the live curve
/// still matches the restore target after a crash in the VF stage.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VfJournal {
    /// Selected point: -1 means "before the first point", otherwise an index
    /// into the curves' shared length.
    pub point_index: i64,
    pub point_voltage_v: f64,
    pub target_freq_mhz: f64,
    /// Voltage trial signed into the selected point, in millivolts.
    pub voltage_trial_mv: i64,
    /// Sweep step counter, bounded by the planner's 64-step ceiling.
    pub step: u32,
    pub stock_curve: Vec<VfCurvePoint>,
    pub restore_curve: Vec<VfCurvePoint>,
    pub verified_curve: Vec<VfCurvePoint>,
}

/// One sweep, written before every apply so a crash leaves evidence and the
/// next launch restores stock before the boot profile apply.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Journal {
    pub schema_version: u64,
    pub run_id: String,
    pub device_key: String,
    pub phase: String,
    pub attempt: u32,
    pub target_mhz: i64,
    pub last_verified_mhz: i64,
    /// Raw live power-limit control value captured before the first write
    /// (percent-shaped on Battlemage, not derived watts). Recovery compares it
    /// in this same raw unit.
    pub stock_power_limit: Option<f64>,
    pub stock_temp_limit: Option<f64>,
    pub stock_fan_mode: Option<String>,
    pub started_at: String,
    pub updated_at: String,
    /// Staged-sweep context: optional in v1, required in v2. Absent in
    /// journals written before the staged sweep, which stays valid.
    #[serde(default)]
    pub stage: Option<String>,
    /// Optional display-unit control value being written (W, V or MHz).
    #[serde(default)]
    pub target: Option<f64>,
    /// Raw live offsets captured before the first write; this is the restore
    /// baseline a crash recovery needs. The voltage is the RAW control value
    /// (millivolts on a percent-shaped B580), never volts.
    #[serde(default, alias = "stockVoltOffsetV")]
    pub stock_volt_offset_raw: Option<f64>,
    #[serde(default)]
    pub stock_freq_offset_mhz: Option<f64>,
    /// Raw VRAM clock captured before the first write (whole MHz on
    /// Battlemage). Optional so older journals keep their exact shape.
    #[serde(default)]
    pub stock_vram_freq_offset: Option<f64>,
    /// Schema-v2 VF block. Absent in v1 journals and omitted when serialized,
    /// so a v1 round-trip keeps its exact shape. A schema-v2 `manual` record
    /// (a tuning-safety revert lease) carries no `vf` block and uses
    /// `stock_vf_curve` instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vf: Option<VfJournal>,
    /// Schema-v2 manual-stage restore curve. The tuning-safety lease records
    /// the curve the card must be returned to, without claiming a VF sweep.
    /// Allowed only when `stage == "manual"`; omitted when absent so every
    /// pre-existing record keeps its exact shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stock_vf_curve: Option<Vec<VfCurvePoint>>,
    /// Renderer-recorded evidence that the user accepted a blocked TDR policy
    /// gate for this sweep. Optional and omitted when false, so journals
    /// written before the gate keep their exact shape.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tdr_policy_override: bool,
    /// The host TDR verdict the override accepted, persisted verbatim as
    /// evidence. `Value` keeps the renderer's shape without a second schema.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tdr_policy: Option<serde_json::Value>,
}

const PHASES: [&str; 5] = ["applying", "soaking", "step-back", "restoring", "completed"];
const STAGES_V1: [&str; 4] = ["pl", "voltage", "core", "vram"];
const STAGES_V2: [&str; 5] = ["pl", "vf", "validate", "vram", "manual"];

/// Range-independent subset of `vf_curve::is_valid_native_vf_curve`: the
/// journal does not carry the device's VF range, so this enforces 2-32 points,
/// finite coordinates, strictly increasing voltage and non-decreasing integer
/// MHz. The live-range check happens at read/apply time.
pub(crate) fn validate_journal_vf_curve(points: &[VfCurvePoint], label: &str) -> Result<(), String> {
    if points.len() < VF_MIN_POINTS || points.len() > VF_JOURNAL_MAX_POINTS {
        return Err(format!("Invalid Auto-OC {label} curve point count"));
    }
    for (index, point) in points.iter().enumerate() {
        if !point.voltage_v.is_finite() || !point.freq_mhz.is_finite()
            || point.freq_mhz.fract() != 0.0
            || point.freq_mhz < 0.0 || point.freq_mhz > VF_JOURNAL_MAX_FREQ_MHZ {
            return Err(format!("Invalid Auto-OC {label} curve point"));
        }
        if index > 0 {
            let previous = &points[index - 1];
            if point.voltage_v <= previous.voltage_v || point.freq_mhz < previous.freq_mhz {
                return Err(format!("Auto-OC {label} curve is not ordered"));
            }
        }
    }
    Ok(())
}

fn validate_vf_journal(vf: &VfJournal) -> Result<(), String> {
    if !vf.point_voltage_v.is_finite() { return Err("Invalid Auto-OC VF point voltage".into()); }
    if !vf.target_freq_mhz.is_finite()
        || vf.target_freq_mhz < 0.0 || vf.target_freq_mhz > VF_JOURNAL_MAX_FREQ_MHZ {
        return Err("Invalid Auto-OC VF target frequency".into());
    }
    if !matches!(vf.voltage_trial_mv, 0 | 10 | 20 | 30) {
        return Err("Invalid Auto-OC VF voltage trial".into());
    }
    if vf.step > 64 { return Err("Invalid Auto-OC VF step".into()); }
    validate_journal_vf_curve(&vf.stock_curve, "stock")?;
    validate_journal_vf_curve(&vf.restore_curve, "restore")?;
    validate_journal_vf_curve(&vf.verified_curve, "verified")?;
    let length = vf.stock_curve.len();
    if vf.restore_curve.len() != length || vf.verified_curve.len() != length {
        return Err("Auto-OC VF curves must have equal lengths".into());
    }
    if vf.point_index < -1 || vf.point_index >= length as i64 {
        return Err("Invalid Auto-OC VF point index".into());
    }
    Ok(())
}

pub fn validate_journal(journal: &Journal) -> Result<(), String> {
    if journal.schema_version != JOURNAL_SCHEMA_VERSION && journal.schema_version != JOURNAL_SCHEMA_VERSION_VF {
        return Err("Unsupported Auto-OC journal schema".into());
    }
    if journal.run_id.is_empty() || journal.run_id.len() > 128
        || !journal.run_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_') {
        return Err("Invalid Auto-OC journal run id".into());
    }
    if journal.device_key.is_empty() || journal.device_key.len() > 256 || journal.device_key.contains('\0') {
        return Err("Invalid Auto-OC journal device key".into());
    }
    if !PHASES.contains(&journal.phase.as_str()) { return Err("Invalid Auto-OC journal phase".into()); }
    if journal.attempt > 1000 { return Err("Invalid Auto-OC journal attempt".into()); }
    if journal.target_mhz < -300 || journal.target_mhz > 400
        || journal.last_verified_mhz < -300 || journal.last_verified_mhz > 400 {
        return Err("Auto-OC journal offset is out of range".into());
    }
    let stages: &[&str] = if journal.schema_version == JOURNAL_SCHEMA_VERSION_VF { &STAGES_V2 } else { &STAGES_V1 };
    if let Some(stage) = journal.stage.as_deref() {
        if !stages.contains(&stage) { return Err("Invalid Auto-OC journal stage".into()); }
    }
    if journal.target.is_some_and(|target| !target.is_finite()) {
        return Err("Invalid Auto-OC journal target".into());
    }
    for value in [journal.stock_volt_offset_raw, journal.stock_freq_offset_mhz] {
        if value.is_some_and(|value| !value.is_finite() || value.abs() > 1000.0) {
            return Err("Invalid Auto-OC journal stock offset".into());
        }
    }
    if journal.stock_vram_freq_offset.is_some_and(|value| !value.is_finite() || value.abs() > 100_000.0) {
        return Err("Invalid Auto-OC journal stock VRAM clock".into());
    }
    for value in [journal.stock_power_limit, journal.stock_temp_limit] {
        if value.is_some_and(|value| !value.is_finite() || value < 0.0) {
            return Err("Invalid Auto-OC journal stock limit".into());
        }
    }
    // The tuning-safety lease's stock curve is only meaningful on a manual
    // record; any other stage owns its curve through the `vf` block.
    if let Some(curve) = journal.stock_vf_curve.as_deref() {
        if journal.schema_version != JOURNAL_SCHEMA_VERSION_VF || journal.stage.as_deref() != Some("manual") {
            return Err("An Auto-OC stock VF curve requires a schema v2 manual stage".into());
        }
        validate_journal_vf_curve(curve, "stock")?;
    }
    if journal.schema_version == JOURNAL_SCHEMA_VERSION_VF {
        if journal.stage.is_none() {
            return Err("A schema v2 Auto-OC journal requires a stage".into());
        }
        if journal.stage.as_deref() == Some("manual") {
            // A manual (tuning-safety revert) record describes an end state,
            // not a VF sweep: it must not carry the sweep's `vf` block.
            if journal.vf.is_some() {
                return Err("A manual Auto-OC journal cannot carry a VF block".into());
            }
            // B1 cannot compare temperature/fan in recovery, so the schema
            // refuses to record them rather than silently ignoring them.
            if journal.stock_temp_limit.is_some() || journal.stock_fan_mode.is_some() {
                return Err("A manual Auto-OC journal cannot carry temperature or fan restore values".into());
            }
        } else {
            let Some(vf) = journal.vf.as_ref() else {
                return Err("A schema v2 Auto-OC journal requires a VF block".into());
            };
            if journal.stage.as_deref() == Some("vf")
                && (journal.target_mhz != 0 || journal.last_verified_mhz != 0) {
                return Err("A VF Auto-OC journal must keep the scalar offsets at zero".into());
            }
            validate_vf_journal(vf)?;
        }
    } else if journal.vf.is_some() {
        return Err("A schema v1 Auto-OC journal cannot carry a VF block".into());
    }
    Ok(())
}

pub fn journal_pending(journal: &Journal) -> bool { journal.phase != "completed" }

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RecoveryAction { Clear, RestoreStock }

/// The live control values read at recovery time. Every field is optional so
/// an unreadable control is distinguishable from a matching one: an unreadable
/// value can never prove stock. Units must match the journal: the power limit
/// is the RAW control value (percent-shaped on Battlemage, not derived watts),
/// the voltage is the raw control unit, and the core offset is MHz.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LiveRecoveryState<'a> {
    pub core_offset_mhz: Option<i64>,
    pub power_limit_raw: Option<f64>,
    pub volt_offset_raw: Option<f64>,
    /// Live VRAM clock in the journal's raw unit (whole MHz on Battlemage).
    pub vram_freq_offset_mhz: Option<f64>,
    /// Live VF curve when readable. Only a schema-v2 journal consults it; an
    /// unreadable curve cannot prove the restore target.
    pub vf_curve: Option<&'a [VfCurvePoint]>,
}

/// Relative tolerance for a "recorded stock matches live" comparison. Driver
/// read-backs can carry float noise; a changed control is orders of magnitude
/// larger than this.
const STOCK_MATCH_TOLERANCE: f64 = 1e-6;

pub(crate) fn stock_matches(recorded: f64, live: f64) -> bool {
    recorded.is_finite() && live.is_finite()
        && (recorded - live).abs() <= STOCK_MATCH_TOLERANCE * recorded.abs().max(live.abs()).max(1.0)
}

/// A v2 journal clears only when the live curve matches the recorded restore
/// target: equal length, identical integer MHz per point, and one common
/// voltage-origin shift no larger than VF_RECOVERY_ORIGIN_TOLERANCE_V. The
/// verified curve is evidence; a live curve that matches it (rather than the
/// restore target) is still off-stock and restores.
pub(crate) fn vf_restore_curve_matches(restore: &[VfCurvePoint], live: &[VfCurvePoint]) -> bool {
    if restore.len() < VF_MIN_POINTS || restore.len() != live.len() { return false; }
    let shift = live[0].voltage_v - restore[0].voltage_v;
    shift.is_finite() && shift.abs() <= VF_RECOVERY_ORIGIN_TOLERANCE_V + 1e-9
        && restore.iter().zip(live).all(|(target, actual)| {
            target.voltage_v.is_finite() && actual.voltage_v.is_finite()
                && target.freq_mhz.is_finite() && actual.freq_mhz.is_finite()
                && target.freq_mhz == actual.freq_mhz
                && ((actual.voltage_v - target.voltage_v) - shift).abs() <= VF_RECOVERY_SHAPE_TOLERANCE_V + 1e-9
        })
}

/// The LKG read-back proof: the documented adoption allowance, NOT the exact
/// stock rule.
///
/// Writing an LKG curve back is a reference write (the recorded curve rebased
/// onto a fresh LIVE baseline), and the driver re-solves the simplified table
/// on the way in: a point may land one device step away from the recorded
/// frequency and the common voltage origin may drift by the documented 150 mV.
/// Refusing that with the stock rule reported a verifiably restored card as a
/// failed revert. So the LKG proof accepts:
/// - equal point counts and a VALID ordered native curve on the live side
///   (2-32 points, strictly increasing voltage, non-decreasing integer MHz);
/// - every point, the top one included, within max(50 MHz, one device step) of
///   the recorded frequency;
/// - one common voltage-origin shift within VF_RECOVERY_ORIGIN_TOLERANCE_V;
/// - the 1 mV relative-shape residual only where the frequency matched
///   exactly, because a re-solved point legitimately carries a new voltage.
///
/// The stock proof (tuning_recovery's exact-MHz rule and
/// vf_restore_curve_matches) deliberately keeps its exact integer-MHz rule:
/// stock is the driver's own table, not an adopted variant of it.
pub(crate) fn vf_lkg_curve_matches(recorded: &[VfCurvePoint], live: &[VfCurvePoint],
    step_mhz: f64) -> bool {
    if recorded.len() < VF_MIN_POINTS || recorded.len() != live.len() { return false; }
    if validate_journal_vf_curve(live, "live").is_err() { return false; }
    let shift = live[0].voltage_v - recorded[0].voltage_v;
    let allowance = vf_lkg_adoption_mhz(step_mhz);
    shift.is_finite() && shift.abs() <= VF_RECOVERY_ORIGIN_TOLERANCE_V + 1e-9
        && recorded.iter().zip(live).all(|(want, actual)| {
            want.voltage_v.is_finite() && actual.voltage_v.is_finite()
                && want.freq_mhz.is_finite() && actual.freq_mhz.is_finite()
                && (want.freq_mhz - actual.freq_mhz).abs() <= allowance + 1e-9
                // The residual is only evidence about shape when the
                // frequency did not move; a re-solved point already changed
                // its voltage by design.
                && (want.freq_mhz != actual.freq_mhz
                    || ((actual.voltage_v - want.voltage_v) - shift).abs()
                        <= VF_RECOVERY_SHAPE_TOLERANCE_V + 1e-9)
        })
}

/// A manual lease whose only recorded stock field is the zero core offset.
/// B1 writes this shape for a whole-stock reset; the scalar tuple alone cannot
/// prove PL/VRAM/curve/fan are stock, so boot recovery must verify the full
/// supported default set before clearing it.
pub fn manual_zero_stock_lease(journal: &Journal) -> bool {
    journal.stage.as_deref() == Some("manual")
        && journal.stock_freq_offset_mhz.is_none_or(|value| value == 0.0)
        && journal.stock_power_limit.is_none()
        && journal.stock_temp_limit.is_none()
        && journal.stock_fan_mode.is_none()
        && journal.stock_volt_offset_raw.is_none()
        && journal.stock_vram_freq_offset.is_none()
        && journal.stock_vf_curve.is_none()
}

/// The manual (tuning-safety lease) comparison: every recorded field must be
/// readable and equal to the live tuple. An absent field is not invented, and
/// an unreadable one can never prove the restore.
fn manual_stock_matches(journal: &Journal, live: &LiveRecoveryState<'_>) -> bool {
    if journal.stock_freq_offset_mhz.is_some_and(|stock| {
        !live.core_offset_mhz.is_some_and(|live| stock_matches(stock, live as f64))
    }) { return false; }
    if journal.stock_power_limit.is_some_and(|stock| {
        !live.power_limit_raw.is_some_and(|live| stock_matches(stock, live))
    }) { return false; }
    if journal.stock_volt_offset_raw.is_some_and(|stock| {
        !live.volt_offset_raw.is_some_and(|live| stock_matches(stock, live))
    }) { return false; }
    if journal.stock_vram_freq_offset.is_some_and(|stock| {
        !live.vram_freq_offset_mhz.is_some_and(|live| stock_matches(stock, live))
    }) { return false; }
    if let Some(curve) = journal.stock_vf_curve.as_ref() {
        let Some(live_curve) = live.vf_curve else { return false; };
        if !vf_restore_curve_matches(curve, live_curve) { return false; }
    }
    true
}

/// True when the journal carries the staged restore baseline. Legacy journals
/// (written before the staged sweep) have no stage and no staged offsets; their
/// stock fields were not part of a staged recovery contract.
fn journal_has_staged_stock(journal: &Journal) -> bool {
    journal.stage.is_some()
        || journal.stock_volt_offset_raw.is_some()
        || journal.stock_freq_offset_mhz.is_some()
        || journal.stock_vram_freq_offset.is_some()
}

/// Decides what a crash recovery must do for a journal.
///
/// **Wired.** `auto_oc_journal` and `main.rs` execute this decision through
/// `recover_auto_oc_journal_bounded` on the elevated, non-mock boot path
/// (under the boot recovery admission, before `host_boot_apply`), on
/// shutdown/close-failure, and on WebView-fault takeover. An unelevated start
/// leaves a pending journal for a later elevated start; the boot gate still
/// blocks the profile apply while a journal remains pending.
///
/// Staged journals compare the whole restore baseline: the live core offset
/// must be exactly 0, and each recorded stock power limit, stock voltage raw
/// value and stock frequency offset must match the live value within
/// STOCK_MATCH_TOLERANCE. A recorded value with no readable live counterpart
/// cannot prove stock, so it restores. This is what prevents a crash during the
/// PL/voltage stage (core still 0) from clearing evidence.
///
/// Schema-v2 journals additionally require the live VF curve to match the
/// recorded `restore_curve` (common voltage origin within one millivolt,
/// identical MHz); an unreadable or mismatched curve restores. The
/// `verified_curve` is retained as evidence and never counts as restored.
///
/// Legacy journals without the staged fields keep the old core-only rule
/// (core non-zero or unreadable -> restore, core zero -> clear). A legacy crash
/// during a PL/voltage stage is therefore **not detectable**: the live core is
/// zero and the recorded PL/voltage changes are not part of its contract. That
/// is a documented limitation, not a supported recovery.
///
/// A completed (or absent) journal clears unconditionally.
pub fn recovery_action(journal: Option<&Journal>, live: &LiveRecoveryState<'_>) -> RecoveryAction {
    let Some(journal) = journal else { return RecoveryAction::Clear; };
    if !journal_pending(journal) { return RecoveryAction::Clear; }
    // A tuning-safety revert lease describes the intended end state directly.
    // Compare every recorded stock field (and the stock curve, when present);
    // an unreadable live value or any mismatch still needs the restore.
    if journal.stage.as_deref() == Some("manual") {
        // The zero/None shape cannot prove the rest of the tuple; only boot
        // recovery's full-default check may clear it.
        if manual_zero_stock_lease(journal) { return RecoveryAction::RestoreStock; }
        return if manual_stock_matches(journal, live) { RecoveryAction::Clear } else { RecoveryAction::RestoreStock };
    }
    if !journal_has_staged_stock(journal) {
        return if live.core_offset_mhz == Some(0) { RecoveryAction::Clear } else { RecoveryAction::RestoreStock };
    }
    // Any live core offset, or an unreadable one, needs a restore.
    if live.core_offset_mhz != Some(0) { return RecoveryAction::RestoreStock; }
    // The recorded stock frequency offset must equal the live (zero) core.
    if journal.stock_freq_offset_mhz.is_some_and(|stock| {
        !live.core_offset_mhz.is_some_and(|live| stock_matches(stock, live as f64))
    }) {
        return RecoveryAction::RestoreStock;
    }
    // A recorded limit/voltage with no live reading cannot prove stock.
    if journal.stock_power_limit.is_some_and(|stock| {
        !live.power_limit_raw.is_some_and(|live| stock_matches(stock, live))
    }) {
        return RecoveryAction::RestoreStock;
    }
    if journal.stock_volt_offset_raw.is_some_and(|stock| {
        !live.volt_offset_raw.is_some_and(|live| stock_matches(stock, live))
    }) {
        return RecoveryAction::RestoreStock;
    }
    if journal.stock_vram_freq_offset.is_some_and(|stock| {
        !live.vram_freq_offset_mhz.is_some_and(|live| stock_matches(stock, live))
    }) {
        return RecoveryAction::RestoreStock;
    }
    // Schema-v2 journals also have to prove the VF restore target is live.
    if let Some(vf) = journal.vf.as_ref() {
        let Some(live_curve) = live.vf_curve else { return RecoveryAction::RestoreStock; };
        if !vf_restore_curve_matches(&vf.restore_curve, live_curve) {
            return RecoveryAction::RestoreStock;
        }
    }
    RecoveryAction::Clear
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn facts() -> DeviceFacts {
        DeviceFacts {
            architecture: Architecture::Battlemage, integrated: false, mobile: false,
            device_keys: 1, identity_ambiguous: false, freq_offset_supported: true,
            freq_offset_min: Some(-100), freq_offset_max: Some(300), freq_offset_step: Some(10),
            fan_mode: Some("auto".into()), elevated: true, on_ac: Some(true),
            arc_sleep_active: false, stability_running: false, manual_profile_active: false,
            live_offset_mhz: Some(0),
        }
    }

    fn journal() -> Journal {
        Journal {
            schema_version: JOURNAL_SCHEMA_VERSION, run_id: "auto-oc-1".into(),
            device_key: "pci:0x8086:0xe20b".into(), phase: "soaking".into(), attempt: 3,
            target_mhz: 75, last_verified_mhz: 50, stock_power_limit: Some(100.0),
            stock_temp_limit: Some(90.0), stock_fan_mode: Some("auto".into()),
            started_at: "2026-11-30T00:00:00Z".into(), updated_at: "2026-11-30T00:02:00Z".into(),
            stage: Some("core".into()), target: Some(75.0),
            stock_volt_offset_raw: Some(-50.0), stock_freq_offset_mhz: Some(0.0),
            stock_vram_freq_offset: None, vf: None, stock_vf_curve: None,
            tdr_policy_override: false, tdr_policy: None,
        }
    }

    fn vf_curve() -> Vec<VfCurvePoint> {
        vec![
            VfCurvePoint { voltage_v: 0.7, freq_mhz: 1200.0 },
            VfCurvePoint { voltage_v: 0.9, freq_mhz: 2800.0 },
            VfCurvePoint { voltage_v: 1.0, freq_mhz: 2800.0 },
        ]
    }

    fn shifted_curve(shift: f64) -> Vec<VfCurvePoint> {
        vf_curve().into_iter().map(|point| VfCurvePoint { voltage_v: point.voltage_v + shift, ..point }).collect()
    }

    fn vf_journal() -> Journal {
        Journal {
            schema_version: JOURNAL_SCHEMA_VERSION_VF, run_id: "auto-oc-vf".into(),
            device_key: "pci:0x8086:0xe20b".into(), phase: "soaking".into(), attempt: 1,
            target_mhz: 0, last_verified_mhz: 0,
            stock_power_limit: Some(100.0), stock_temp_limit: Some(90.0),
            stock_fan_mode: Some("auto".into()),
            started_at: "2026-12-01T00:00:00Z".into(), updated_at: "2026-12-01T00:01:00Z".into(),
            stage: Some("vf".into()), target: Some(0.9),
            stock_volt_offset_raw: Some(0.0), stock_freq_offset_mhz: Some(0.0),
            stock_vram_freq_offset: None,
            stock_vf_curve: None,
            vf: Some(VfJournal {
                point_index: 1, point_voltage_v: 0.9, target_freq_mhz: 2800.0,
                voltage_trial_mv: 10, step: 2,
                stock_curve: vf_curve(), restore_curve: vf_curve(),
                verified_curve: shifted_curve(0.01),
            }),
            tdr_policy_override: false, tdr_policy: None,
        }
    }

    #[test]
    fn the_live_gate_needs_only_elevation_on_a_real_host() {
        // Mock hosts are always preview-only.
        assert!(!auto_oc_live_enabled(true, true));
        assert!(!auto_oc_live_enabled(true, false));
        // Release and debug hosts behave identically: elevation is the switch,
        // with no debug-build or environment-variable request.
        assert!(!auto_oc_live_enabled(false, false));
        assert!(auto_oc_live_enabled(false, true));
    }

    #[test]
    fn preflight_refuses_every_documented_condition() {
        let cases: Vec<(DeviceFacts, Refusal)> = vec![
            (DeviceFacts { architecture: Architecture::Alchemist, ..facts() }, NOT_B_SERIES),
            (DeviceFacts { integrated: true, ..facts() }, INTEGRATED_OR_MOBILE),
            (DeviceFacts { mobile: true, ..facts() }, INTEGRATED_OR_MOBILE),
            (DeviceFacts { device_keys: 2, ..facts() }, AMBIGUOUS_IDENTITY),
            (DeviceFacts { identity_ambiguous: true, ..facts() }, AMBIGUOUS_IDENTITY),
            (DeviceFacts { freq_offset_supported: false, ..facts() }, NO_FREQUENCY_OFFSET),
            (DeviceFacts { freq_offset_max: Some(0), ..facts() }, NO_FREQUENCY_OFFSET),
            (DeviceFacts { fan_mode: Some("curve".into()), ..facts() }, FAN_NOT_AUTO),
            (DeviceFacts { on_ac: None, ..facts() }, ON_BATTERY),
            (DeviceFacts { on_ac: Some(false), ..facts() }, ON_BATTERY),
            (DeviceFacts { arc_sleep_active: true, ..facts() }, ARC_SLEEP_ACTIVE),
            (DeviceFacts { stability_running: true, ..facts() }, STABILITY_ACTIVE),
            (DeviceFacts { elevated: false, ..facts() }, NOT_ELEVATED),
            (DeviceFacts { manual_profile_active: true, ..facts() }, MANUAL_PROFILE_ACTIVE),
            (DeviceFacts { live_offset_mhz: Some(25), ..facts() }, MANUAL_PROFILE_ACTIVE),
        ];
        for (facts, expected) in cases {
            assert_eq!(preflight(&facts).unwrap_err(), expected);
        }
    }

    #[test]
    fn the_plan_starts_at_stock_and_stops_at_the_cap() {
        let plan = preflight(&facts()).unwrap();
        assert_eq!(plan.steps_mhz, vec![0, 25, 50, 75, 100, 125, 150]);
        assert_eq!(plan.step_mhz, 25);
        assert_eq!(plan.cap_mhz, 150);
        assert_eq!(plan.soak_seconds, 75);
        assert_eq!(plan.abort_temperature_c, 85);
        // The device step wins when it is larger than the product default.
        let coarse = preflight(&DeviceFacts { freq_offset_step: Some(50), ..facts() }).unwrap();
        assert_eq!(coarse.steps_mhz, vec![0, 50, 100, 150]);
        // A stricter device maximum wins over the product cap.
        let narrow = preflight(&DeviceFacts { freq_offset_max: Some(60), ..facts() }).unwrap();
        assert_eq!(narrow.steps_mhz, vec![0, 25, 50]);
    }

    #[test]
    fn the_state_machine_steps_back_and_restores() {
        use Phase::*; use SweepEvent::*;
        let mut phase = advance(Idle, Approve);
        assert_eq!(phase, Approved);
        phase = advance(phase, AppliedVerified);
        assert_eq!(phase, Soaking);
        phase = advance(phase, SoakPassed);
        assert_eq!(phase, Applying);
        phase = advance(phase, AppliedVerified);
        assert_eq!(phase, Soaking);
        phase = advance(phase, SoakFailed);
        assert_eq!(phase, StepBack);
        phase = advance(phase, AppliedVerified);
        assert_eq!(phase, Completed);
        assert_eq!(advance(Completed, Approve), Completed);
        assert_eq!(advance(Soaking, Cancel), Restoring);
        assert_eq!(advance(Restoring, RestoreVerified), Completed);
        assert_eq!(advance(Approved, AppliedUnverified), Restoring);
        assert_eq!(advance(Soaking, SoakInconclusive), Restoring);
    }

    #[test]
    fn the_journal_validates_and_reports_pending_recovery() {
        let valid = journal();
        assert!(validate_journal(&valid).is_ok());
        assert!(journal_pending(&valid));
        let stock_live = LiveRecoveryState {
            core_offset_mhz: Some(0), power_limit_raw: Some(100.0), volt_offset_raw: Some(-50.0),
            vram_freq_offset_mhz: None, vf_curve: None,
        };
        assert_eq!(recovery_action(Some(&valid),
            &LiveRecoveryState { core_offset_mhz: Some(75), ..stock_live }), RecoveryAction::RestoreStock);
        assert_eq!(recovery_action(Some(&valid), &stock_live), RecoveryAction::Clear);
        assert_eq!(recovery_action(Some(&Journal { phase: "completed".into(), ..valid.clone() }),
            &stock_live), RecoveryAction::Clear);
        assert_eq!(recovery_action(None, &stock_live), RecoveryAction::Clear);
        for broken in [
            Journal { schema_version: 2, ..valid.clone() },
            Journal { run_id: String::new(), ..valid.clone() },
            Journal { device_key: String::new(), ..valid.clone() },
            Journal { phase: "sweeping".into(), ..valid.clone() },
            Journal { attempt: 5000, ..valid.clone() },
            Journal { target_mhz: 999, ..valid.clone() },
            Journal { stock_temp_limit: Some(f64::NAN), ..valid.clone() },
            Journal { stage: Some("corex".into()), ..valid.clone() },
            Journal { target: Some(f64::INFINITY), ..valid.clone() },
            Journal { stock_volt_offset_raw: Some(f64::NAN), ..valid.clone() },
            Journal { stock_freq_offset_mhz: Some(10_000.0), ..valid.clone() },
        ] {
            assert!(validate_journal(&broken).is_err(), "{broken:?}");
        }
    }

    #[test]
    fn journal_v2_round_trips_and_v1_rejects_a_vf_block() {
        let v2 = vf_journal();
        assert!(validate_journal(&v2).is_ok());
        let value = serde_json::to_value(&v2).unwrap();
        assert_eq!(value["schemaVersion"], json!(2));
        assert_eq!(value["vf"]["pointIndex"], json!(1));
        assert_eq!(value["vf"]["targetFreqMhz"], json!(2800.0));
        assert_eq!(value["vf"]["voltageTrialMv"], json!(10));
        assert_eq!(value["vf"]["stockCurve"][0]["voltageV"], json!(0.7));
        let parsed: Journal = serde_json::from_value(value).unwrap();
        assert_eq!(parsed, v2);

        // v1 keeps its shape and must not carry a vf block.
        let v1 = journal();
        assert!(validate_journal(&v1).is_ok());
        let v1_value = serde_json::to_value(&v1).unwrap();
        assert!(v1_value.get("vf").is_none(), "v1 must serialize without a vf key");
        let mut v1_with_vf_value = v1_value.clone();
        v1_with_vf_value["vf"] = serde_json::to_value(v2.vf.clone().unwrap()).unwrap();
        let v1_with_vf: Journal = serde_json::from_value(v1_with_vf_value).unwrap();
        assert!(validate_journal(&v1_with_vf).is_err());
    }

    #[test]
    fn v2_requires_the_vf_block_vf_stage_and_zero_scalars() {
        let mut no_vf = vf_journal();
        no_vf.vf = None;
        assert!(validate_journal(&no_vf).is_err());
        let mut no_stage = vf_journal();
        no_stage.stage = None;
        assert!(validate_journal(&no_stage).is_err());
        for stage in ["core", "voltage", ""] {
            let mut wrong = vf_journal();
            wrong.stage = Some(stage.into());
            assert!(validate_journal(&wrong).is_err(), "stage {stage}");
        }
        let mut target = vf_journal();
        target.target_mhz = 25;
        assert!(validate_journal(&target).is_err());
        let mut last = vf_journal();
        last.last_verified_mhz = 25;
        assert!(validate_journal(&last).is_err());
        // vram is a valid post-validation stage on the same session.
        let mut vram = vf_journal();
        vram.stage = Some("vram".into());
        assert!(validate_journal(&vram).is_ok());
        // pl/validate do not require zero scalars; they keep the existing range.
        let mut pl = vf_journal();
        pl.stage = Some("pl".into());
        pl.target_mhz = 25;
        assert!(validate_journal(&pl).is_ok());
        let mut validate = vf_journal();
        validate.stage = Some("validate".into());
        assert!(validate_journal(&validate).is_ok());
        // v1 still rejects the v2 stage names.
        let mut v1 = journal();
        v1.stage = Some("vf".into());
        assert!(validate_journal(&v1).is_err());
    }

    #[test]
    fn malformed_v2_journals_are_rejected() {
        let valid = vf_journal();
        let vf = valid.vf.clone().unwrap();
        let nonmonotone_voltage = { let mut curve = vf_curve(); curve.swap(1, 2); curve };
        let nonmonotone_freq = { let mut curve = vf_curve(); curve[2].freq_mhz = 2700.0; curve };
        let fractional = { let mut curve = vf_curve(); curve[0].freq_mhz = 1200.5; curve };
        let nan_voltage = { let mut curve = vf_curve(); curve[0].voltage_v = f64::NAN; curve };
        let too_many: Vec<_> = (0..33).map(|index| VfCurvePoint {
            voltage_v: 0.5 + index as f64 * 0.01, freq_mhz: 1000.0 + index as f64,
        }).collect();
        let cases: Vec<(&str, VfJournal)> = vec![
            ("unequal lengths", VfJournal { restore_curve: vf.restore_curve[..2].to_vec(), ..vf.clone() }),
            ("one point", VfJournal { restore_curve: vec![vf_curve()[0]], ..vf.clone() }),
            ("too many points", VfJournal { stock_curve: too_many, ..vf.clone() }),
            ("non-monotone voltage", VfJournal { stock_curve: nonmonotone_voltage, ..vf.clone() }),
            ("non-monotone freq", VfJournal { stock_curve: nonmonotone_freq, ..vf.clone() }),
            ("fractional freq", VfJournal { stock_curve: fractional, ..vf.clone() }),
            ("nan voltage", VfJournal { stock_curve: nan_voltage, ..vf.clone() }),
            ("point index below", VfJournal { point_index: -2, ..vf.clone() }),
            ("point index above", VfJournal { point_index: 3, ..vf.clone() }),
            ("trial mv", VfJournal { voltage_trial_mv: 15, ..vf.clone() }),
            ("step", VfJournal { step: 65, ..vf.clone() }),
            ("target freq", VfJournal { target_freq_mhz: 10_001.0, ..vf.clone() }),
            ("point voltage", VfJournal { point_voltage_v: f64::NAN, ..vf.clone() }),
        ];
        for (name, vf) in cases {
            let journal = Journal { vf: Some(vf), ..valid.clone() };
            assert!(validate_journal(&journal).is_err(), "{name}");
        }
        assert!(validate_journal(&Journal { schema_version: 3, ..valid.clone() }).is_err(),
            "future schema");
        // Unknown key and missing/null curves are serde errors, not silent defaults.
        let mut value = serde_json::to_value(&valid).unwrap();
        value["vf"]["bogus"] = json!(1);
        assert!(serde_json::from_value::<Journal>(value).is_err());
        let mut value = serde_json::to_value(&valid).unwrap();
        value["vf"].as_object_mut().unwrap().remove("restoreCurve");
        assert!(serde_json::from_value::<Journal>(value).is_err());
        let mut value = serde_json::to_value(&valid).unwrap();
        value["vf"]["restoreCurve"] = json!(null);
        assert!(serde_json::from_value::<Journal>(value).is_err());
    }

    #[test]
    fn recovery_checks_the_v2_vf_restore_curve_and_origin_tolerance() {
        let v2_journal = vf_journal();
        let curve = vf_curve();
        let live = LiveRecoveryState {
            core_offset_mhz: Some(0), power_limit_raw: Some(100.0), volt_offset_raw: Some(0.0),
            vram_freq_offset_mhz: None, vf_curve: Some(&curve),
        };
        assert_eq!(recovery_action(Some(&v2_journal), &live), RecoveryAction::Clear);
        // The verified curve is off-stock by frequency, not the restore target.
        let mut verified = curve.clone();
        verified[1].freq_mhz += 10.0;
        assert_eq!(recovery_action(Some(&v2_journal),
            &LiveRecoveryState { vf_curve: Some(&verified), ..live }), RecoveryAction::RestoreStock);
        // An unreadable curve cannot prove the restore target.
        assert_eq!(recovery_action(Some(&v2_journal),
            &LiveRecoveryState { vf_curve: None, ..live }), RecoveryAction::RestoreStock);
        // Documented common-origin movement (75/150 mV) still matches.
        let small = shifted_curve(0.0005);
        assert_eq!(recovery_action(Some(&v2_journal),
            &LiveRecoveryState { vf_curve: Some(&small), ..live }), RecoveryAction::Clear);
        let observed = shifted_curve(0.075);
        assert_eq!(recovery_action(Some(&v2_journal),
            &LiveRecoveryState { vf_curve: Some(&observed), ..live }), RecoveryAction::Clear);
        let at_limit = shifted_curve(0.150);
        assert_eq!(recovery_action(Some(&v2_journal),
            &LiveRecoveryState { vf_curve: Some(&at_limit), ..live }), RecoveryAction::Clear);
        let too_large = shifted_curve(0.151);
        assert_eq!(recovery_action(Some(&v2_journal),
            &LiveRecoveryState { vf_curve: Some(&too_large), ..live }), RecoveryAction::RestoreStock);
        let mut broken = curve.clone();
        broken[1].voltage_v += 0.005;
        assert_eq!(recovery_action(Some(&v2_journal),
            &LiveRecoveryState { vf_curve: Some(&broken), ..live }), RecoveryAction::RestoreStock);
        let mut freq = curve.clone();
        freq[1].freq_mhz = 2750.0;
        assert_eq!(recovery_action(Some(&v2_journal),
            &LiveRecoveryState { vf_curve: Some(&freq), ..live }), RecoveryAction::RestoreStock);
        // Completed v2 clears regardless of the curve.
        let completed = Journal { phase: "completed".into(), ..v2_journal.clone() };
        assert_eq!(recovery_action(Some(&completed),
            &LiveRecoveryState { vf_curve: None, ..live }), RecoveryAction::Clear);
        // v1 ignores the live VF curve and keeps the scalar checks.
        let v1 = journal();
        let v1_live = LiveRecoveryState {
            core_offset_mhz: Some(0), power_limit_raw: Some(100.0), volt_offset_raw: Some(-50.0),
            vram_freq_offset_mhz: None, vf_curve: Some(&verified),
        };
        assert_eq!(recovery_action(Some(&v1), &v1_live), RecoveryAction::Clear);
    }

    #[test]
    fn recovery_compares_the_whole_staged_stock_tuple() {
        let staged = journal();
        // The journal records stock raw PL 100, raw voltage -50 and freq 0.
        // On Battlemage the PL control is percent-shaped, so 100 is the stock
        // percentage, not 100 W; recovery compares the same raw unit.
        let stock_live = LiveRecoveryState {
            core_offset_mhz: Some(0), power_limit_raw: Some(100.0), volt_offset_raw: Some(-50.0),
            vram_freq_offset_mhz: None, vf_curve: None,
        };
        assert_eq!(recovery_action(Some(&staged), &stock_live), RecoveryAction::Clear,
            "all recorded stock values match");

        // A percent-shaped PL change (100 -> 110 points) is still a change.
        let percent_journal = Journal { stock_power_limit: Some(100.0), ..staged.clone() };
        assert_eq!(recovery_action(Some(&percent_journal),
            &LiveRecoveryState { power_limit_raw: Some(110.0), ..stock_live }), RecoveryAction::RestoreStock);
        // A crash during the PL stage leaves core at zero but PL changed.
        assert_eq!(recovery_action(Some(&staged),
            &LiveRecoveryState { power_limit_raw: Some(140.0), ..stock_live }), RecoveryAction::RestoreStock);
        // A crash during the voltage stage leaves core at zero but voltage changed.
        assert_eq!(recovery_action(Some(&staged),
            &LiveRecoveryState { volt_offset_raw: Some(-30.0), ..stock_live }), RecoveryAction::RestoreStock);
        // A live core offset is never stock, even when PL/voltage match.
        assert_eq!(recovery_action(Some(&staged),
            &LiveRecoveryState { core_offset_mhz: Some(25), ..stock_live }), RecoveryAction::RestoreStock);
        // The recorded stock frequency offset itself differs from a live zero.
        let recorded_freq_10 = Journal { stock_freq_offset_mhz: Some(10.0), ..staged.clone() };
        assert_eq!(recovery_action(Some(&recorded_freq_10), &stock_live), RecoveryAction::RestoreStock);

        // An unreadable live control cannot prove stock.
        assert_eq!(recovery_action(Some(&staged),
            &LiveRecoveryState { core_offset_mhz: None, ..stock_live }), RecoveryAction::RestoreStock);
        assert_eq!(recovery_action(Some(&staged),
            &LiveRecoveryState { power_limit_raw: None, ..stock_live }), RecoveryAction::RestoreStock);
        assert_eq!(recovery_action(Some(&staged),
            &LiveRecoveryState { volt_offset_raw: None, ..stock_live }), RecoveryAction::RestoreStock);

        // Float noise inside the tolerance stays clean; a real change does not.
        assert_eq!(recovery_action(Some(&staged),
            &LiveRecoveryState { power_limit_raw: Some(100.0000005), ..stock_live }), RecoveryAction::Clear);
        assert_eq!(recovery_action(Some(&staged),
            &LiveRecoveryState { power_limit_raw: Some(100.01), ..stock_live }), RecoveryAction::RestoreStock);

        // Completed journals clear regardless of the live tuple.
        let completed = Journal { phase: "completed".into(), ..staged.clone() };
        assert_eq!(recovery_action(Some(&completed),
            &LiveRecoveryState { core_offset_mhz: Some(150), ..stock_live }), RecoveryAction::Clear);
    }

    #[test]
    fn a_vram_stage_journal_records_and_restores_the_stock_clock() {
        let mut vram = journal();
        vram.stage = Some("vram".into());
        vram.target = Some(2445.0);
        vram.stock_vram_freq_offset = Some(2375.0);
        assert!(validate_journal(&vram).is_ok());
        let stock_live = LiveRecoveryState {
            core_offset_mhz: Some(0), power_limit_raw: Some(100.0), volt_offset_raw: Some(-50.0),
            vram_freq_offset_mhz: Some(2375.0), vf_curve: None,
        };
        assert_eq!(recovery_action(Some(&vram), &stock_live), RecoveryAction::Clear);
        assert_eq!(recovery_action(Some(&vram),
            &LiveRecoveryState { vram_freq_offset_mhz: Some(2445.0), ..stock_live }),
            RecoveryAction::RestoreStock);
        assert_eq!(recovery_action(Some(&vram),
            &LiveRecoveryState { vram_freq_offset_mhz: None, ..stock_live }),
            RecoveryAction::RestoreStock);
        // The wire shape keeps the optional field only when present.
        let value = serde_json::to_value(&vram).unwrap();
        assert_eq!(value["stockVramFreqOffset"], json!(2375.0));
    }

    #[test]
    fn a_legacy_journal_keeps_the_core_only_recovery_rule() {
        // No stage and no staged stock offsets: the old schema cannot describe
        // a PL/voltage write, so only the core offset is recoverable.
        let legacy: Journal = serde_json::from_str(r#"{
            "schemaVersion": 1, "runId": "auto-oc-1", "deviceKey": "pci:0x8086:0xe20b",
            "phase": "soaking", "attempt": 3, "targetMhz": 75, "lastVerifiedMhz": 50,
            "stockPowerLimit": 100.0, "stockTempLimit": 90.0, "stockFanMode": "auto",
            "startedAt": "2026-11-30T00:00:00Z", "updatedAt": "2026-11-30T00:02:00Z"
        }"#).unwrap();
        let changed_pl_voltage = LiveRecoveryState {
            core_offset_mhz: Some(0), power_limit_raw: Some(140.0), volt_offset_raw: Some(-30.0),
            vram_freq_offset_mhz: None, vf_curve: None,
        };
        // Documented limitation: the legacy journal clears even though PL and
        // voltage differ, because it has no staged stock contract.
        assert_eq!(recovery_action(Some(&legacy), &changed_pl_voltage), RecoveryAction::Clear);
        assert_eq!(recovery_action(Some(&legacy),
            &LiveRecoveryState { core_offset_mhz: Some(25), ..changed_pl_voltage }), RecoveryAction::RestoreStock);
        assert_eq!(recovery_action(Some(&legacy),
            &LiveRecoveryState { core_offset_mhz: None, ..changed_pl_voltage }), RecoveryAction::RestoreStock);
    }

    #[test]
    fn a_legacy_journal_without_stage_fields_still_parses() {
        let legacy = r#"{
            "schemaVersion": 1, "runId": "auto-oc-1", "deviceKey": "pci:0x8086:0xe20b",
            "phase": "soaking", "attempt": 3, "targetMhz": 75, "lastVerifiedMhz": 50,
            "stockPowerLimit": 100.0, "stockTempLimit": 90.0, "stockFanMode": "auto",
            "startedAt": "2026-11-30T00:00:00Z", "updatedAt": "2026-11-30T00:02:00Z"
        }"#;
        let parsed: Journal = serde_json::from_str(legacy).unwrap();
        assert_eq!(parsed.stage, None);
        assert_eq!(parsed.target, None);
        assert_eq!(parsed.stock_volt_offset_raw, None);
        assert_eq!(parsed.stock_freq_offset_mhz, None);
        assert!(validate_journal(&parsed).is_ok());
    }

    fn manual_journal() -> Journal {
        Journal {
            schema_version: JOURNAL_SCHEMA_VERSION_VF, run_id: "run-1".into(),
            device_key: "pci:0x8086:0xe20b".into(), phase: "applying".into(), attempt: 0,
            target_mhz: 0, last_verified_mhz: 0,
            stock_power_limit: None, stock_temp_limit: None, stock_fan_mode: None,
            started_at: "2026-12-08T00:00:00Z".into(), updated_at: "2026-12-08T00:00:01Z".into(),
            stage: Some("manual".into()), target: None,
            stock_volt_offset_raw: None, stock_freq_offset_mhz: Some(0.0),
            stock_vram_freq_offset: None, vf: None, stock_vf_curve: None,
            tdr_policy_override: false, tdr_policy: None,
        }
    }

    #[test]
    fn a_schema_two_manual_record_needs_no_vf_block_and_validates() {
        let manual = manual_journal();
        assert!(validate_journal(&manual).is_ok());
        let value = serde_json::to_value(&manual).unwrap();
        assert_eq!(value["stage"], json!("manual"));
        assert!(value.get("vf").is_none());
        assert!(value.get("stockVfCurve").is_none());
        let parsed: Journal = serde_json::from_value(value).unwrap();
        assert_eq!(parsed, manual);
        // The sweep stages still require their VF block; manual cannot carry one.
        let mut with_vf = manual_journal();
        with_vf.vf = vf_journal().vf;
        assert!(validate_journal(&with_vf).is_err());
        let mut v1_manual = journal();
        v1_manual.stage = Some("manual".into());
        assert!(validate_journal(&v1_manual).is_err());
    }

    #[test]
    fn the_stock_curve_is_only_allowed_on_a_manual_record() {
        let mut manual = manual_journal();
        manual.stock_vf_curve = Some(vf_curve());
        assert!(validate_journal(&manual).is_ok());
        let value = serde_json::to_value(&manual).unwrap();
        assert_eq!(value["stockVfCurve"][1]["freqMhz"], json!(2800.0));
        // The same curve on a sweep stage, a v1 record, or malformed is refused.
        let mut pl = manual_journal();
        pl.stage = Some("pl".into());
        pl.stock_vf_curve = Some(vf_curve());
        assert!(validate_journal(&pl).is_err());
        let mut v1 = journal();
        v1.stock_vf_curve = Some(vf_curve());
        assert!(validate_journal(&v1).is_err());
        let mut broken = manual_journal();
        let mut curve = vf_curve(); curve[1].freq_mhz = 1000.0;
        broken.stock_vf_curve = Some(curve);
        assert!(validate_journal(&broken).is_err());
    }

    #[test]
    fn a_manual_record_clears_only_when_every_recorded_stock_field_matches() {
        // Record the whole tuple, not the zero/None stock lease: only then can
        // the scalar comparison decide without the boot full-default check.
        let mut manual = manual_journal();
        manual.stock_power_limit = Some(100.0);
        manual.stock_volt_offset_raw = Some(0.0);
        manual.stock_vram_freq_offset = Some(2375.0);
        let stock = LiveRecoveryState {
            core_offset_mhz: Some(0), power_limit_raw: Some(100.0), volt_offset_raw: Some(0.0),
            vram_freq_offset_mhz: Some(2375.0), vf_curve: None,
        };
        assert_eq!(recovery_action(Some(&manual), &stock), RecoveryAction::Clear);
        // A live core offset needs the restore.
        assert_eq!(recovery_action(Some(&manual),
            &LiveRecoveryState { core_offset_mhz: Some(25), ..stock }), RecoveryAction::RestoreStock);
        // An unreadable recorded field can never prove stock.
        assert_eq!(recovery_action(Some(&manual),
            &LiveRecoveryState { core_offset_mhz: None, ..stock }), RecoveryAction::RestoreStock);
        // Completed and non-pending manual records clear unconditionally.
        let completed = Journal { phase: "completed".into(), ..manual.clone() };
        assert_eq!(recovery_action(Some(&completed),
            &LiveRecoveryState { core_offset_mhz: Some(150), ..stock }), RecoveryAction::Clear);
        // A recorded curve competes with the live one; an absent curve does not.
        let curve = vf_curve();
        let mut with_curve = manual.clone();
        with_curve.stock_vf_curve = Some(curve.clone());
        assert_eq!(recovery_action(Some(&with_curve),
            &LiveRecoveryState { vf_curve: Some(&curve), ..stock }), RecoveryAction::Clear);
        assert_eq!(recovery_action(Some(&with_curve),
            &LiveRecoveryState { vf_curve: None, ..stock }), RecoveryAction::RestoreStock);
        let mut shifted = curve.clone(); shifted[1].freq_mhz = 2750.0;
        assert_eq!(recovery_action(Some(&with_curve),
            &LiveRecoveryState { vf_curve: Some(&shifted), ..stock }), RecoveryAction::RestoreStock);
    }

    #[test]
    fn a_manual_record_rejects_temperature_and_fan_restore_values() {
        let mut manual = manual_journal();
        manual.stock_temp_limit = Some(90.0);
        assert!(validate_journal(&manual).is_err(), "temp restore values are not compared in B1");
        manual.stock_temp_limit = None;
        manual.stock_fan_mode = Some("auto".into());
        assert!(validate_journal(&manual).is_err(), "fan restore values are not compared in B1");
    }

    #[test]
    fn a_zero_stock_manual_lease_restores_because_scalars_cannot_prove_other_controls() {
        // Even a live zero core with plausible PL/voltage/VRAM does not prove
        // the curve/fan/temp are stock: the zero/None lease must restore.
        let manual = manual_journal();
        let curve = vf_curve();
        let live = LiveRecoveryState {
            core_offset_mhz: Some(0), power_limit_raw: Some(100.0), volt_offset_raw: Some(0.0),
            vram_freq_offset_mhz: Some(2375.0), vf_curve: Some(&curve),
        };
        assert_eq!(recovery_action(Some(&manual), &live), RecoveryAction::RestoreStock);
        assert!(manual_zero_stock_lease(&manual));
        // A manual record that records other fields is not a zero/None lease
        // and keeps the recorded-tuple comparison.
        let mut lkg = manual.clone();
        lkg.stock_power_limit = Some(100.0);
        assert!(!manual_zero_stock_lease(&lkg));
        assert_eq!(recovery_action(Some(&lkg),
            &LiveRecoveryState { power_limit_raw: Some(100.0), ..live }), RecoveryAction::Clear);
    }
}
