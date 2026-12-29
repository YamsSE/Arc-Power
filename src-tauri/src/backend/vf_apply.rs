//! Native VF curve write core (mock-verified first slice).
//! Validates the canonical curve, requires the driver's current point count,
//! refuses active core offsets, writes once, and verifies the LIVE read-back.
//! A failed pre-write bracket gets one complete fresh capture and bracket:
//! the request and rollback snapshot are rebuilt from that capture. The
//! original offsets must still match. Equal STOCK/LIVE origin shifts and
//! the 1 mV shape residual remain required; live evidence is insufficient
//! to relax either rule. This is bounded recovery of a transient mismatch,
//! not an atomic compare-and-set; an external writer can still race it.
//! The retry checks the physical binding again under the existing apply lock,
//! revalidates the request and captures, and rebuilds target and rollback state.
//! With the renderer's single retry, at most four native brackets are attempted.
use super::diagnostics::{VfDiagnostic, VfDiagnosticPoint, VfRollbackDiagnostic};
use super::gpu_apply::igcl_error_code;
use super::vf_curve::{
    is_valid_native_vf_curve, matches_vf_curve_reference, prepare_vf_curve_for_driver,
    proven_vf_request, rebase_vf_curve_to_reference, same_vf_curve, ProvenVfRequest, VfCurvePoint,
    VfCurveRange, VF_PROFILE_REFERENCE_ORIGIN_TOLERANCE_V,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

/// Bounded retries for a transient native read error while a restore is being
/// verified: one flaky LIVE read must not latch a cleanup-pending device.
const RESTORE_READ_RETRIES: usize = 2;

/// Sub-grid read-back noise floor for the core offsets: the driver's voltage
/// grid is 1 mV, so anything strictly below it is noise. A full 1 mV is a real
/// offset and counts as active in the zero-offset bracket and the stock
/// recovery proof (both use a strict comparison).
const OFFSET_ACTIVE_EPSILON: f64 = 0.001;

/// Post-write read policy. Electron uses 21 reads with a 15-read quorum and a
/// 100 ms cadence; B580/Battlemage accepts a driver-normalized uniform voltage
/// origin shift after a stable quorum.
#[derive(Clone, Copy, Debug)]
pub struct VfVerifyOptions {
    pub max_attempts: usize,
    pub quorum: usize,
    pub poll_ms: u64,
    pub driver_authoritative: bool,
    /// Explicit SEARCH admission: accept a shape-valid read-back whose every
    /// point is within the adoption allowance of the request (|delta| <= 50
    /// MHz) and record the upward deltas. Every other caller keeps the strict
    /// no-upward policy.
    pub search_admission: bool,
    /// Explicit manual (direct, non-profile, non-search) adaptive
    /// normalization admission. Services sets this only for a direct apply
    /// whose settings carry vfCurveAdaptiveNormalization === true; the VF
    /// core re-checks the settings value, so an absent/invalid flag, a
    /// reset, an autotuned marker, or a search admission never qualify.
    pub manual_adaptive_normalization: bool,
    /// Explicit manual strict (exact-only) normalization opt-in. Services
    /// sets this only for a direct apply whose settings carry
    /// vfCurveStrictNormalization === true; the core re-checks it. Absent
    /// means the bounded default (MD1), never strict.
    pub manual_strict_normalization: bool,
    /// Restore-leg admission (UD1): services sets this only for the
    /// stock-reset leg, a vfCurveRestoreWrite baseline restore, or the
    /// journal-restore curve leg; the core re-checks the settings marker
    /// (or the reset intent it already validated), so a profile, search,
    /// or autotuned apply can never inherit it.
    pub restore_normalization: bool,
}
impl Default for VfVerifyOptions {
    fn default() -> Self {
        Self {
            max_attempts: 21,
            quorum: 15,
            poll_ms: 100,
            driver_authoritative: false,
            search_admission: false,
            manual_adaptive_normalization: false,
            manual_strict_normalization: false,
            restore_normalization: false,
        }
    }
}

/// The search adoption allowance: per-point and top, in MHz.
pub const VF_SEARCH_ADOPTION_MHZ: i64 = 50;

/// Manual adaptive normalization is session-only and direct-only: the
/// caller option and the explicit settings boolean must both be true, and
/// reset, search-admission, autotuned, strict-opt-in, and restore applies
/// never qualify. Every other combination (absent key, false, non-boolean,
/// profile-routed settings without the option) stays off adaptive; the
/// default is the bounded verdict (MD1), not strict.
pub(crate) fn manual_adaptive_enabled(
    settings: &Value,
    options: &VfVerifyOptions,
    reset: bool,
) -> bool {
    options.manual_adaptive_normalization
        && !options.search_admission
        && !reset
        && settings.get("vfCurveAdaptiveNormalization") == Some(&Value::Bool(true))
        && settings.get("vfCurveAutoTuned") != Some(&Value::Bool(true))
        && settings.get("vfCurveSearchAdmission") != Some(&Value::Bool(true))
        && settings.get("vfCurveStrictNormalization") != Some(&Value::Bool(true))
        && settings.get("vfCurveRestoreWrite") != Some(&Value::Bool(true))
}

/// Manual strict normalization is an explicit editor-session opt-in only:
/// the caller option and vfCurveStrictNormalization === true must both
/// hold, and reset, search-admission, autotuned, and restore applies never
/// qualify. Restore wins over strict when both markers are present.
pub(crate) fn manual_strict_enabled(
    settings: &Value,
    options: &VfVerifyOptions,
    reset: bool,
) -> bool {
    options.manual_strict_normalization
        && !options.search_admission
        && !reset
        && settings.get("vfCurveStrictNormalization") == Some(&Value::Bool(true))
        && settings.get("vfCurveAutoTuned") != Some(&Value::Bool(true))
        && settings.get("vfCurveSearchAdmission") != Some(&Value::Bool(true))
        && settings.get("vfCurveRestoreWrite") != Some(&Value::Bool(true))
}

/// Restore admission (UD1/B1): the caller option plus a restore-classified
/// settings shape — the reset intent this core already validated as
/// Bool(true) (its target is replaced below by a freshly read STOCK
/// curve, never the caller's), or the explicit vfCurveRestoreWrite
/// marker. The option itself is set by services ONLY when native journal
/// authorization bound to this device and the captured target passes
/// (or the stock-reset leg above); the marker/shape alone never
/// suffices. Search-admission and autotuned applies never qualify, so
/// no search shortcut can turn a restore into an adoption.
pub(crate) fn restore_enabled(
    settings: &Value,
    options: &VfVerifyOptions,
    reset: bool,
) -> bool {
    if !options.restore_normalization || options.search_admission { return false; }
    if settings.get("vfCurveAutoTuned") == Some(&Value::Bool(true))
        || settings.get("vfCurveSearchAdmission") == Some(&Value::Bool(true)) {
        return false;
    }
    if reset { return true; }
    if settings.get("vfCurveRestoreWrite") != Some(&Value::Bool(true)) { return false; }
    // S4 context proof: the marker boolean alone is NOT trusted. Only
    // the exact validated restore shape qualifies -- a vfCurve write,
    // optionally with its vfCurveBaseline reference, and no other keys
    // (no scalars, mode flags, reset/profile/search metadata). A
    // manual or profile payload carrying the marker outside that shape
    // fails closed to the bounded/strict verdicts instead of taking
    // the bracket-relaxed restore verdict.
    let Some(map) = settings.as_object() else { return false; };
    map.contains_key("vfCurve")
        && map.keys().all(|key| matches!(
            key.as_str(),
            "vfCurve" | "vfCurveBaseline" | "vfCurveRestoreWrite"))
}

/// The STOCK-normalized verdict mode for one apply. Restore outranks the
/// manual opt-ins (a crafted payload carrying both markers still gets the
/// restore verdict, and services strips the manual options for restore
/// legs), strict outranks adaptive (fail-closed), and absent markers are
/// the bounded default.
pub(crate) fn resolve_envelope_mode(
    settings: &Value,
    options: &VfVerifyOptions,
    reset: bool,
) -> EnvelopeMode {
    if restore_enabled(settings, options, reset) {
        EnvelopeMode::Restore
    } else if manual_strict_enabled(settings, options, reset) {
        EnvelopeMode::Strict
    } else if manual_adaptive_enabled(settings, options, reset) {
        EnvelopeMode::Adaptive
    } else {
        EnvelopeMode::Bounded
    }
}

/// Which normalized-read-back verdict an apply is judged under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnvelopeMode {
    /// HEAD 802ce75 default, restored by MD1: accept a shape-verified
    /// read-back within |deltaF| <= 10 MHz / |deltaV| <= 1 mV at every
    /// point (neighbor spill flagged), with upward-vs-STOCK points exact
    /// and stock-equal upward frequency refused; ignored edits, direction
    /// reversals, and plateau clamps still refuse.
    Bounded,
    /// Explicit editor opt-in only: every normalized point exact.
    Strict,
    /// Explicit editor opt-in only: edited points may sit 0..10 MHz below
    /// the requested normalized frequency; untouched points stay exact.
    Adaptive,
    /// Restore legs only (UD1): bounded acceptance plus exact-to-target
    /// read-backs accepted regardless of STOCK-bracket coherence. The
    /// renderer/driver final restoration checks still gate success.
    Restore,
}

impl EnvelopeMode {
    fn proof_segment(self) -> &'static str {
        match self {
            EnvelopeMode::Bounded => "bounded",
            EnvelopeMode::Strict => "strict",
            EnvelopeMode::Adaptive => "adaptive",
            EnvelopeMode::Restore => "restore",
        }
    }
}

fn shape_key(points: &[VfCurvePoint]) -> Vec<(i64, i64)> {
    let base = points.first().map(|point| point.voltage_v).unwrap_or(0.0);
    points
        .iter()
        .map(|point| {
            (
                (point.freq_mhz * 1000.0).round() as i64,
                ((point.voltage_v - base) * 1000.0).round() as i64,
            )
        })
        .collect()
}

/// A voltage-only shift is a whole-curve voltage edit, but the driver still
/// re-solves the frequency table after the write (the documented B580
/// behavior every other post-write policy tolerates). Judge that read-back by
/// the same acceptance policy as the apply instead of exact relative-shape
/// equality: search admission judges the resolved top against the adoption
/// allowance, strict stays exact, and the bounded/adaptive modes allow the
/// documented 10 MHz per-point re-solve. Voltage residuals stay with the
/// envelope verdict, which keeps the upward/plateau refusals.
fn voltage_only_readback_accepted(
    after: &[VfCurvePoint],
    prepared: &[VfCurvePoint],
    mode: EnvelopeMode,
    search_admission: bool,
) -> bool {
    if after.len() != prepared.len() {
        return false;
    }
    if search_admission {
        let top = |points: &[VfCurvePoint]| {
            points
                .iter()
                .map(|point| point.freq_mhz)
                .fold(f64::NEG_INFINITY, f64::max)
        };
        return ((top(after) - top(prepared)).round() as i64) <= VF_SEARCH_ADOPTION_MHZ;
    }
    // Compare whole MHz like the envelope verdict, so a fractional driver
    // read-back is judged by the same rounded deltas.
    let tolerance_mhz = if mode == EnvelopeMode::Strict { 0 } else { 10 };
    after
        .iter()
        .zip(prepared)
        .all(|(got, want)| (mh_i64(got) - mh_i64(want)).abs() <= tolerance_mhz)
}

fn uniform_voltage_shift_mv(left: &[VfCurvePoint], right: &[VfCurvePoint]) -> Option<i64> {
    if left.len() != right.len() || left.len() < 2 {
        return None;
    }
    let shift = ((left[0].voltage_v - right[0].voltage_v) * 1000.0).round() as i64;
    left.iter()
        .zip(right)
        .all(|(point, other)| {
            point.freq_mhz == other.freq_mhz
                && (((point.voltage_v - other.voltage_v) * 1000.0).round() as i64) == shift
        })
        .then_some(shift)
}

#[derive(Clone, Debug)]
struct SessionProof {
    effective: String,
    source: String,
    /// Mode the proof was accepted under; a proof never replays cross-mode.
    mode: EnvelopeMode,
    /// Pre-LIVE normalized (freq MHz, voltage mV) deltas vs the STOCK at
    /// acceptance, so replay re-derives edited vs untouched points on the
    /// original basis instead of mistaking the resolved LIVE for the edit.
    pre_norm: Vec<(i64, i64)>,
    stock_after_shift_mv: i64,
}

fn session_proofs() -> &'static Mutex<HashMap<String, SessionProof>> {
    static PROOFS: OnceLock<Mutex<HashMap<String, SessionProof>>> = OnceLock::new();
    PROOFS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cleanup_latches() -> &'static Mutex<HashSet<String>> {
    static LATCHES: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    LATCHES.get_or_init(|| Mutex::new(HashSet::new()))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn caps_text(caps: &Value, key: &str) -> String {
    match caps.get(key) {
        Some(Value::String(text)) => text.clone(),
        Some(value) => value.to_string(),
        None => String::new(),
    }
}

fn device_key_for(caps: &Value) -> String {
    let device_key = caps_text(caps, "deviceKey");
    if !device_key.is_empty() {
        return device_key;
    }
    let pci_device_id = caps_text(caps, "pciDeviceId");
    if pci_device_id.is_empty() {
        return String::new();
    }
    format!(
        "{}|{}|{}|{}|{}",
        device_key,
        pci_device_id,
        caps_text(caps, "luid"),
        caps_text(caps, "driverVersion"),
        caps_text(caps, "deviceName")
    )
}

fn scalar_key_for(settings: &Value, offsets: (f64, f64)) -> String {
    let field = |key: &str| match settings.get(key) {
        Some(value) => value.to_string(),
        None => "null".to_string(),
    };
    format!(
        "{}|{}|{}|{}|{:.3}|{:.3}",
        field("gpuFreqOffsetMhz"),
        field("gpuVoltOffsetV"),
        field("powerLimitW"),
        field("tempLimitC"),
        offsets.0,
        offsets.1
    )
}

fn points_to_json(points: &[VfCurvePoint]) -> Value {
    json!(points
        .iter()
        .map(|point| json!({
            "Voltage": mv_i64(point),
            "Frequency": mh_i64(point),
        }))
        .collect::<Vec<_>>())
}

fn proven_for(
    prepared: &[VfCurvePoint],
    stock: &[VfCurvePoint],
    effective: &[VfCurvePoint],
) -> Option<ProvenVfRequest> {
    proven_vf_request(
        &points_to_json(prepared),
        &points_to_json(stock),
        &points_to_json(effective),
    )
}

fn proof_key(device_key: &str, scalar_key: &str, request_key: &str, mode: EnvelopeMode) -> String {
    format!("{device_key}|{scalar_key}|{}|{request_key}", mode.proof_segment())
}

fn invalidate_proofs_for_device(device_key: &str) {
    if device_key.is_empty() {
        return;
    }
    let prefix = format!("{device_key}|");
    lock(session_proofs()).retain(|key, _| !key.starts_with(&prefix));
}

fn record_proof_acceptance(
    device_key: &str,
    scalar_key: &str,
    prepared: &[VfCurvePoint],
    stock: &[VfCurvePoint],
    effective: &[VfCurvePoint],
    pre_live: &[VfCurvePoint],
    stock_after_shift_mv: i64,
    mode: EnvelopeMode,
    reset: bool,
) {
    if device_key.is_empty() {
        return;
    }
    if reset {
        invalidate_proofs_for_device(device_key);
        return;
    }
    // Restore accepts are never recorded: replay is skipped for restore
    // applies (UD3), so a restore proof could only ever be replayed by a
    // manual apply — exactly the cross-mode leak the mode segments forbid.
    if mode == EnvelopeMode::Restore {
        return;
    }
    if let Some(proven) = proven_for(prepared, stock, effective) {
        if pre_live.len() != stock.len() {
            return;
        }
        let pre_norm = pre_live
            .iter()
            .zip(stock)
            .map(|(point, base)| (mh_i64(point) - mh_i64(base), mv_i64(point) - mv_i64(base)))
            .collect();
        let key = proof_key(device_key, scalar_key, &proven.request, mode);
        lock(session_proofs()).insert(
            key,
            SessionProof {
                effective: proven.live,
                source: proven.source,
                mode,
                pre_norm,
                stock_after_shift_mv,
            },
        );
    }
}

fn cleanup_latched(device_key: &str) -> bool {
    !device_key.is_empty() && lock(cleanup_latches()).contains(device_key)
}

fn set_cleanup_latch(device_key: &str) {
    if !device_key.is_empty() {
        lock(cleanup_latches()).insert(device_key.to_string());
    }
}

pub(crate) fn set_cleanup_latch_for_device(device_key: &str) {
    set_cleanup_latch(device_key);
}

pub(crate) fn cleanup_latched_for_device(device_key: &str) -> bool {
    cleanup_latched(device_key)
}

/// Clear the cleanup latch and that device's session proofs. Returns true
/// when a latch was actually set. An empty device key never clears a real
/// device's latch.
pub(crate) fn clear_cleanup_latch_for_device(device_key: &str) -> bool {
    if device_key.is_empty() {
        return false;
    }
    let was_latched = cleanup_latched(device_key);
    clear_cleanup_latch_and_proofs(device_key);
    was_latched
}

fn clear_cleanup_latch_and_proofs(device_key: &str) {
    if device_key.is_empty() {
        return;
    }
    lock(cleanup_latches()).remove(device_key);
    invalidate_proofs_for_device(device_key);
}

/// Normalized curve equality, judged like recovery's vf_matches: identical
/// frequency at every point, one common voltage-origin shift within the
/// existing profile-reference origin tolerance, and every point's residual
/// from that shift within 1 mV. The driver legitimately re-solves a restored
/// curve onto a shifted voltage origin; that is the same curve, not a
/// mismatch.
fn normalized_points_match(expected: &[VfCurvePoint], actual: &[VfCurvePoint]) -> bool {
    if expected.is_empty() || expected.len() != actual.len() {
        return false;
    }
    let shift = mv_i64(&actual[0]) - mv_i64(&expected[0]);
    let origin_tolerance_mv = (VF_PROFILE_REFERENCE_ORIGIN_TOLERANCE_V * 1000.0).round() as i64;
    shift.abs() <= origin_tolerance_mv
        && expected.iter().zip(actual).all(|(want, got)| {
            want.freq_mhz == got.freq_mhz && ((mv_i64(got) - mv_i64(want)) - shift).abs() <= 1
        })
}

/// The same normalized judgement for native (mV, MHz) curve pairs,
/// returning the common voltage-origin shift it accepted.
fn normalized_native_shift_mv(expected: &[(u32, u32)], actual: &[(u32, u32)]) -> Option<i64> {
    if native_shape_mismatch(expected, actual).is_some() { return None; }
    Some(i64::from(actual[0].0) - i64::from(expected[0].0))
}

fn normalized_native_match(expected: &[(u32, u32)], actual: &[(u32, u32)]) -> bool {
    normalized_native_shift_mv(expected, actual).is_some()
}

fn native_mismatch_reason(expected: &[(u32, u32)], actual: Result<&Vec<(u32, u32)>, &u32>) -> Option<&'static str> {
    let Ok(actual) = actual else { return Some("read_error"); };
    native_shape_mismatch(expected, actual)
}

fn native_shape_mismatch(expected: &[(u32, u32)], actual: &[(u32, u32)]) -> Option<&'static str> {
    if expected.is_empty() || expected.len() != actual.len() { return Some("point_count"); }
    let shift = i64::from(actual[0].0) - i64::from(expected[0].0);
    if shift.abs() > (VF_PROFILE_REFERENCE_ORIGIN_TOLERANCE_V * 1000.0).round() as i64 {
        return Some("origin_limit");
    }
    if expected.iter().zip(actual).any(|(a, b)| a.1 != b.1) { return Some("frequency"); }
    if expected.iter().zip(actual).any(|(a, b)| ((i64::from(b.0) - i64::from(a.0)) - shift).abs() > 1) {
        return Some("voltage_residual");
    }
    None
}

fn native_top(curve: &[(u32, u32)]) -> Value {
    curve.last().map(|(voltage, frequency)| json!({"voltageMv": voltage, "frequencyMhz": frequency})).unwrap_or(Value::Null)
}

fn curve_read_info(read: Result<&Vec<(u32, u32)>, &u32>) -> Value {
    match read {
        Ok(curve) => json!({"status": "ok", "code": 0, "error": null, "count": curve.len(),
            "firstVoltageMv": curve.first().map(|point| point.0), "top": native_top(curve)}),
        Err(code) => json!({"status": "error", "code": code, "error": code, "count": null,
            "firstVoltageMv": null, "top": null}),
    }
}

fn curve_compare(initial: &[(u32, u32)], recheck: Result<&Vec<(u32, u32)>, &u32>) -> Value {
    let mut output = json!({"initial": curve_read_info(Ok(&initial.to_vec())),
        "recheck": curve_read_info(recheck), "rawShiftMv": null,
        "worstFrequencyDeltaMhz": null, "worstFrequencyIndex": null,
        "worstResidualMv": null, "worstResidualIndex": null});
    if let Ok(actual) = recheck {
        if let (Some(first), Some(next)) = (initial.first(), actual.first()) {
            let shift = i64::from(next.0) - i64::from(first.0);
            output["rawShiftMv"] = json!(shift);
            let pairs = initial.iter().zip(actual).enumerate();
            if let Some((index, delta)) = pairs.clone().map(|(i, (a, b))| (i, i64::from(b.1) - i64::from(a.1))).max_by_key(|(_, d)| d.abs()) {
                output["worstFrequencyDeltaMhz"] = json!(delta);
                output["worstFrequencyIndex"] = json!(index);
            }
            if let Some((index, delta)) = pairs.map(|(i, (a, b))| (i, i64::from(b.0) - i64::from(a.0) - shift)).max_by_key(|(_, d)| d.abs()) {
                output["worstResidualMv"] = json!(delta);
                output["worstResidualIndex"] = json!(index);
            }
        }
    }
    output
}

fn offset_read_info(read: Result<(f64, f64), u32>) -> Value {
    match read {
        Ok((frequency, voltage)) => json!({"status":"ok", "code":0, "error":null, "frequencyMhz":frequency, "voltageV":voltage}),
        Err(code) => json!({"status":"error", "code":code, "error":code, "frequencyMhz":null, "voltageV":null}),
    }
}

fn curve_top(curve: &Value) -> Value {
    curve.as_array().and_then(|points| points.last()).map(|point| json!({
        "voltageV": point.get("voltageV").and_then(Value::as_f64),
        "frequencyMhz": point.get("freqMhz").and_then(Value::as_f64)
    })).unwrap_or(Value::Null)
}

/// One fixed-shape, bounded, secret-free record for the existing Auto OC log.
pub(crate) fn apply_diagnostic(settings: &Value, result: &Value, search_admission: bool) -> Value {
    let entry = &result["perControl"]["vfCurve"];
    let short_code = entry["vfDiagnostic"]["code"].as_str()
        .or_else(|| entry["errorCode"].as_str())
        .unwrap_or(if entry["ok"] == true { "ok" } else { "unknown" })
        .chars().take(64).collect::<String>();
    let trace = &entry["applyTrace"];
    let attempts = trace["attempts"].as_array().map(|items| items.iter().take(2).cloned().collect::<Vec<_>>()).unwrap_or_default();
    json!({
        "event": "vf_apply", "code": short_code,
        "searchAdmission": search_admission,
        "driverAdjusted": entry["driverAdjusted"].as_bool(),
        "topDeltaMhz": entry["topDeltaMhz"].as_f64(),
        "maxFrequencyDeltaMhz": entry["maxFrequencyDeltaMhz"].as_f64(),
        "originDriftMv": entry["originDriftMv"].as_f64(),
        "requestedTop": curve_top(&settings["vfCurve"]),
        "preLiveTop": trace["preLiveTop"],
        "readBackTop": curve_top(if entry["readBackCurve"].is_array() { &entry["readBackCurve"] } else { &entry["rejectedCurve"] }),
        "captureStockTop": trace["captureStockTop"],
        "captureOffsets": trace["captureOffsets"],
        "bracketAttempts": attempts,
        "recaptureFailure": trace["recaptureFailure"],
        "postBracketFailure": trace["postBracketFailure"],
        "forwardSetter": trace["forwardSetter"],
        "rollback": trace["rollback"],
    })
}

pub(crate) fn append_apply_diagnostic(root: &std::path::Path, settings: &Value, result: &Value, search_admission: bool) {
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(root.join("auto-oc.log")) {
        let _ = writeln!(file, "{}", apply_diagnostic(settings, result, search_admission));
    }
}

/// The core offsets are one control state: a re-read that stays inside the
/// active epsilon did not move them. Anything at or above it is a real change.
fn offsets_unchanged(captured: (f64, f64), fresh: Result<(f64, f64), u32>) -> bool {
    let Ok(fresh) = fresh else { return false; };
    (captured.0 - fresh.0).abs() < OFFSET_ACTIVE_EPSILON
        && (captured.1 - fresh.1).abs() < OFFSET_ACTIVE_EPSILON
}

fn offsets_zero(offsets: (f64, f64)) -> bool {
    offsets.0.is_finite() && offsets.1.is_finite()
        && offsets.0.abs() < OFFSET_ACTIVE_EPSILON
        && offsets.1.abs() < OFFSET_ACTIVE_EPSILON
}

enum StockRecovery {
    Proven(Vec<VfCurvePoint>),
    NonStock,
    Unsafe(&'static str, Option<u32>),
}

fn stock_recovery_verdict(backend: &mut dyn VfBackend, range: &VfCurveRange, samples: &mut Vec<Value>) -> StockRecovery {
    let mut proof_stock = Vec::new();
    for _ in 0..2 {
        samples.push(json!({"stockBefore":null,"live":null,"stockAfter":null,"offsets":null}));
        let sample = samples.last_mut().unwrap();
        let read = backend.read_stock();
        sample["stockBefore"] = curve_read_info(read.as_ref());
        let stock_before = match read {
            Ok(value) => value, Err(code) => return StockRecovery::Unsafe("stock_read_error", Some(code)),
        };
        let read = backend.read_live();
        sample["live"] = curve_read_info(read.as_ref());
        let live = match read {
            Ok(value) => value, Err(code) => return StockRecovery::Unsafe("live_read_error", Some(code)),
        };
        let read = backend.read_stock();
        sample["stockAfter"] = curve_read_info(read.as_ref());
        let stock_after = match read {
            Ok(value) => value, Err(code) => return StockRecovery::Unsafe("stock_read_error", Some(code)),
        };
        let read = backend.read_offsets();
        sample["offsets"] = offset_read_info(read);
        let offsets = match read {
            Ok(value) => value, Err(code) => return StockRecovery::Unsafe("offsets_read_error", Some(code)),
        };
        if !offsets_zero(offsets) {
            return StockRecovery::Unsafe("active_offsets", None);
        }
        let before = canonical(&stock_before);
        let after = canonical(&stock_after);
        let live_points = canonical(&live);
        if !is_valid_native_vf_curve(Some(&before), range)
            || !is_valid_native_vf_curve(Some(&after), range)
            || !is_valid_native_vf_curve(Some(&live_points), range)
            || !normalized_points_match(&before, &after)
        {
            return StockRecovery::Unsafe("invalid_or_unstable_capture", None);
        }
        if !normalized_points_match(&before, &live_points) { return StockRecovery::NonStock; }
        proof_stock = after;
    }
    StockRecovery::Proven(proof_stock)
}

fn verify_stock_recovery(backend: &mut dyn VfBackend, range: &VfCurveRange) -> bool {
    matches!(stock_recovery_verdict(backend, range, &mut Vec::new()), StockRecovery::Proven(_))
}

pub const VF_VERDICT_EXACT: &str = "exact";
pub const VF_VERDICT_SMALL: &str = "normalized-small";
pub const VF_VERDICT_DIVERGENT: &str = "normalized-divergent";
pub const VF_VERDICT_UPWARD: &str = "refused-upward";

#[derive(Clone, Debug, PartialEq)]
pub struct VfFrequencyVerdict {
    pub verdict: &'static str,
    pub deltas: Vec<i64>,
    pub max_abs_mhz: i64,
}

/// Classify the driver read-back frequencies against the requested curve.
/// Any point above the request is refused; a divergence above one driver step
/// needs revalidation; a smaller divergence is origin noise.
pub fn classify_vf_frequency(
    readback: &[VfCurvePoint],
    requested: &[VfCurvePoint],
    step_mhz: f64,
) -> VfFrequencyVerdict {
    let step = if step_mhz.is_finite() && step_mhz > 0.0 {
        step_mhz.round().max(1.0) as i64
    } else {
        10
    };
    if readback.len() != requested.len() {
        return VfFrequencyVerdict {
            verdict: VF_VERDICT_DIVERGENT,
            deltas: Vec::new(),
            max_abs_mhz: i64::MAX,
        };
    }
    let deltas: Vec<i64> = readback
        .iter()
        .zip(requested)
        .map(|(point, requested)| (point.freq_mhz - requested.freq_mhz).round() as i64)
        .collect();
    let max_abs = deltas.iter().map(|delta| delta.abs()).max().unwrap_or(0);
    let verdict = if deltas.iter().any(|delta| *delta > 0) {
        VF_VERDICT_UPWARD
    } else if max_abs == 0 {
        VF_VERDICT_EXACT
    } else if max_abs <= step {
        VF_VERDICT_SMALL
    } else {
        VF_VERDICT_DIVERGENT
    };
    VfFrequencyVerdict {
        verdict,
        deltas,
        max_abs_mhz: max_abs,
    }
}

struct EnvelopeOutcome {
    code: &'static str,
    accept: bool,
    flags: Vec<String>,
    points: Vec<VfDiagnosticPoint>,
    verify_reason: String,
}

fn uniform_translation_mv(from: &[VfCurvePoint], to: &[VfCurvePoint]) -> Option<i64> {
    if from.len() != to.len() {
        return None;
    }
    let delta = mv_i64(to.first()?).checked_sub(mv_i64(from.first()?))?;
    from.iter()
        .zip(to)
        .all(|(a, b)| a.freq_mhz == b.freq_mhz && mv_i64(a).checked_add(delta) == Some(mv_i64(b)))
        .then_some(delta)
}

fn stock_bracket_coherent(
    stock_at_apply: &[VfCurvePoint],
    stock_before: &[VfCurvePoint],
    stock_after: &[VfCurvePoint],
    range: &VfCurveRange,
) -> bool {
    is_valid_native_vf_curve(Some(stock_before), range)
        && is_valid_native_vf_curve(Some(stock_after), range)
        && uniform_translation_mv(stock_before, stock_after).is_some()
        && uniform_translation_mv(stock_at_apply, stock_before).is_some()
        && uniform_translation_mv(stock_at_apply, stock_after).is_some()
}

fn mv_i64(point: &VfCurvePoint) -> i64 {
    (point.voltage_v * 1000.0).round() as i64
}

fn mh_i64(point: &VfCurvePoint) -> i64 {
    point.freq_mhz.round() as i64
}

fn envelope_verdict(
    prepared: &[VfCurvePoint],
    stock_at_apply: &[VfCurvePoint],
    effective: &[VfCurvePoint],
    stock_before: &[VfCurvePoint],
    stock_after: &[VfCurvePoint],
    range: &VfCurveRange,
) -> EnvelopeOutcome {
    // Legacy wrapper: bounded mode (the MD1 default), with STOCK as the
    // pre-LIVE reference (edited = differs from STOCK). The apply path
    // calls envelope_verdict_mode with the real pre-LIVE curve and mode.
    envelope_verdict_mode(
        prepared, stock_at_apply, stock_at_apply, effective, stock_before, stock_after, range,
        EnvelopeMode::Bounded,
    )
}

/// Battlemage verdict on STOCK-normalized coordinates, by mode.
///
/// Bounded (default, MD1): every point within |deltaF| <= 10 MHz /
/// |deltaV| <= 1 mV accepts (neighbor spill flagged), except a point
/// requested above STOCK must be exact and a stock-equal point may not
/// read back above requested. Strict (explicit opt-in): every point
/// exact. Adaptive (explicit opt-in): an edited point's effective
/// normalized frequency may sit in [requested-10, requested] MHz for
/// either edit direction (+50 -> +40 and -50 -> -60 accept; +50 -> +60
/// and -50 -> -40 refuse), untouched points (prepared == pre-LIVE) stay
/// exact, and voltage keeps its safeguard: |delta| <= 1 mV generally and
/// exact for an upward-voltage point. Restore (UD1): bounded rules, plus
/// an absolute-exact read-back accepted through an incoherent STOCK
/// bracket. Every mode refuses a plateau-clamped edit, an ignored edit
/// (edited point back at pre-LIVE), a direction reversal vs pre-LIVE, and
/// — except that restore-exact case — an incoherent STOCK bracket.
/// Search applies never reach this verdict.
#[allow(clippy::too_many_arguments)]
fn envelope_verdict_mode(
    prepared: &[VfCurvePoint],
    stock_at_apply: &[VfCurvePoint],
    pre_live: &[VfCurvePoint],
    effective: &[VfCurvePoint],
    stock_before: &[VfCurvePoint],
    stock_after: &[VfCurvePoint],
    range: &VfCurveRange,
    mode: EnvelopeMode,
) -> EnvelopeOutcome {
    let adaptive = mode == EnvelopeMode::Adaptive;
    if stock_at_apply.len() != prepared.len()
        || pre_live.len() != prepared.len()
        || effective.len() != prepared.len()
        || stock_before.len() != prepared.len()
        || stock_after.len() != prepared.len()
    {
        return EnvelopeOutcome {
            code: "VF_RESIDUAL_EXCEEDS_TOLERANCE",
            accept: false,
            flags: Vec::new(),
            points: Vec::new(),
            verify_reason: "length mismatch".to_string(),
        };
    }
    let bracket_ok = stock_bracket_coherent(stock_at_apply, stock_before, stock_after, range);
    let len = prepared.len();
    let mut pre_norm_f = Vec::with_capacity(len);
    let mut pre_norm_v = Vec::with_capacity(len);
    let mut points = Vec::with_capacity(len);
    for index in 0..len {
        let req_f = mh_i64(&prepared[index]) - mh_i64(&stock_at_apply[index]);
        let req_v = mv_i64(&prepared[index]) - mv_i64(&stock_at_apply[index]);
        let pre_f = mh_i64(&pre_live[index]) - mh_i64(&stock_at_apply[index]);
        let pre_v = mv_i64(&pre_live[index]) - mv_i64(&stock_at_apply[index]);
        let eff_f = mh_i64(&effective[index]) - mh_i64(&stock_after[index]);
        let eff_v = mv_i64(&effective[index]) - mv_i64(&stock_after[index]);
        pre_norm_f.push(pre_f);
        pre_norm_v.push(pre_v);
        let edited = req_f != pre_f || req_v != pre_v;
        points.push(VfDiagnosticPoint {
            idx: index,
            req_norm_f_mhz: req_f,
            req_norm_v_mv: req_v,
            eff_norm_f_mhz: eff_f,
            eff_norm_v_mv: eff_v,
            delta_f_mhz: eff_f - req_f,
            delta_v_mv: eff_v - req_v,
            tolerance_f_mhz: match mode {
                EnvelopeMode::Bounded | EnvelopeMode::Restore => 10,
                EnvelopeMode::Adaptive if edited => 10,
                _ => 0,
            },
            tolerance_v_mv: match mode {
                EnvelopeMode::Bounded | EnvelopeMode::Restore => 1,
                EnvelopeMode::Adaptive if edited => 1,
                _ => 0,
            },
        });
    }
    let edits: Vec<(i64, i64, i64, i64)> = points
        .iter()
        .enumerate()
        .map(|(index, point)| {
            (
                point.req_norm_f_mhz - pre_norm_f[index],
                point.req_norm_v_mv - pre_norm_v[index],
                point.eff_norm_f_mhz - pre_norm_f[index],
                point.eff_norm_v_mv - pre_norm_v[index],
            )
        })
        .collect();
    let reject = |code: &'static str, reason: String| EnvelopeOutcome {
        code,
        accept: false,
        flags: Vec::new(),
        points: points.clone(),
        verify_reason: reason,
    };
    // Restore-only relaxation (UD1/MD3, B2): an absolute-exact-to-target
    // read-back is its own evidence. Its verdict is independent of every
    // STOCK-derived normalized residual (bracket, plateau, upward,
    // ignored-edit, reversal): with an incoherent STOCK bracket those
    // normalized values are noise, while the absolute target/read-back
    // equality (already shape/length-validated above, and admitted only
    // under journal/stock authorization at the services gate) is exact.
    // Every other mode — and every non-exact restore read-back — still
    // runs the full normalized checks below.
    let absolute_exact_early = prepared
        .iter()
        .zip(effective)
        .all(|(a, b)| mv_i64(a) == mv_i64(b) && mh_i64(a) == mh_i64(b));
    if mode == EnvelopeMode::Restore && absolute_exact_early {
        return EnvelopeOutcome {
            code: "VF_ACCEPTED_EXACT",
            accept: true,
            flags: Vec::new(),
            points,
            verify_reason: "restore absolute-exact".to_string(),
        };
    }
    if !bracket_ok {
        return reject(
            "VF_RESIDUAL_EXCEEDS_TOLERANCE",
            "stock-bracket-incoherent".to_string(),
        );
    }
    let common_req_v = points.get(1).map(|p| p.req_norm_v_mv).unwrap_or(0);
    for point in &points {
        if (point.idx == 0 || point.idx + 2 >= len)
            && (point.req_norm_f_mhz != 0 || point.req_norm_v_mv != common_req_v)
            && point.eff_norm_f_mhz == 0
            && point.eff_norm_v_mv == 0
        {
            return reject(
                "VF_PLATEAU_CLAMPED",
                format!("plateau idx={} clamped to stock", point.idx),
            );
        }
    }
    if points
        .iter()
        .any(|p| p.delta_f_mhz.abs() > 10 || p.delta_v_mv.abs() > 1)
    {
        return reject(
            "VF_RESIDUAL_EXCEEDS_TOLERANCE",
            "normalized residual exceeds tolerance".to_string(),
        );
    }
    if !adaptive
        && points.iter().any(|p| {
            (p.req_norm_f_mhz > 0 || p.req_norm_v_mv > 0) && (p.delta_f_mhz != 0 || p.delta_v_mv != 0)
        })
    {
        return reject(
            "VF_REFUSED_UPWARD",
            "upward point normalized residual".to_string(),
        );
    }
    if !adaptive
        && points
            .iter()
            .any(|p| p.req_norm_f_mhz == 0 && p.req_norm_v_mv == 0 && p.delta_f_mhz > 0)
    {
        return reject(
            "VF_REFUSED_UPWARD",
            "unedited point frequency above requested".to_string(),
        );
    }
    if edits.iter().any(|edit| {
        (edit.0 != 0 || edit.1 != 0) && edit.2 == 0 && edit.3 == 0
    }) {
        return reject(
            "VF_IGNORED_EDIT",
            "edited point returned at pre-LIVE value".to_string(),
        );
    }
    if edits.iter().any(|edit| {
        (edit.0 > 0 && edit.2 < 0)
            || (edit.0 < 0 && edit.2 > 0)
            || (edit.1 > 0 && edit.3 < 0)
            || (edit.1 < 0 && edit.3 > 0)
    }) {
        return reject(
            "VF_RESIDUAL_EXCEEDS_TOLERANCE",
            "direction reversal vs pre-LIVE edit".to_string(),
        );
    }
    if mode == EnvelopeMode::Strict {
        if points
            .iter()
            .any(|p| p.delta_f_mhz != 0 || p.delta_v_mv != 0)
        {
            return reject(
                "VF_RESIDUAL_EXCEEDS_TOLERANCE",
                "strict normalized residual".to_string(),
            );
        }
    } else if adaptive {
        for (point, edit) in points.iter().zip(&edits) {
            let (edit_f, edit_v) = (edit.0, edit.1);
            let untouched = edit_f == 0 && edit_v == 0;
            if untouched {
                if point.delta_f_mhz != 0 || point.delta_v_mv != 0 {
                    return reject(
                        if point.delta_f_mhz > 0 {
                            "VF_REFUSED_UPWARD"
                        } else {
                            "VF_RESIDUAL_EXCEEDS_TOLERANCE"
                        },
                        format!("untouched idx={} not exact", point.idx),
                    );
                }
                continue;
            }
            if edit_f == 0 {
                if point.delta_f_mhz != 0 {
                    return reject(
                        if point.delta_f_mhz > 0 {
                            "VF_REFUSED_UPWARD"
                        } else {
                            "VF_RESIDUAL_EXCEEDS_TOLERANCE"
                        },
                        format!("voltage-only idx={} frequency not exact", point.idx),
                    );
                }
            } else if !(-10..=0).contains(&point.delta_f_mhz) {
                return reject(
                    if point.delta_f_mhz > 0 {
                        "VF_REFUSED_UPWARD"
                    } else {
                        "VF_RESIDUAL_EXCEEDS_TOLERANCE"
                    },
                    format!("edited idx={} frequency outside [requested-10, requested]", point.idx),
                );
            }
            if point.delta_v_mv.abs() > 1 {
                return reject(
                    "VF_RESIDUAL_EXCEEDS_TOLERANCE",
                    format!("edited idx={} voltage residual exceeds 1 mV", point.idx),
                );
            }
            if edit_v > 0 && point.delta_v_mv != 0 {
                return reject(
                    "VF_REFUSED_UPWARD",
                    format!("upward-voltage idx={} not exact", point.idx),
                );
            }
        }
    }
    let mut flags = Vec::new();
    for (point, edit) in points.iter().zip(&edits) {
        if edit.0 == 0 && edit.1 == 0 && (point.delta_f_mhz != 0 || point.delta_v_mv != 0) {
            flags.push(format!(
                "VF_NEIGHBOR_SPILL idx={} deltaF={} deltaV={}",
                point.idx, point.delta_f_mhz, point.delta_v_mv
            ));
        }
    }
    let all_delta_zero = points
        .iter()
        .all(|p| p.delta_f_mhz == 0 && p.delta_v_mv == 0);
    let absolute_exact = prepared
        .iter()
        .zip(effective)
        .all(|(a, b)| mv_i64(a) == mv_i64(b) && mh_i64(a) == mh_i64(b));
    EnvelopeOutcome {
        code: if all_delta_zero && absolute_exact {
            "VF_ACCEPTED_EXACT"
        } else {
            "VF_ACCEPTED_NORMALIZED"
        },
        accept: true,
        flags,
        points,
        verify_reason: String::new(),
    }
}

/// The Auto Tuning marker/name is what opts a curve into the ±50 MHz adoption
/// allowance. Manual profiles keep the strict upward/one-step policy.
pub fn is_auto_tuned_profile(profile: &Value) -> bool {
    let settings = profile.get("settings").filter(|value| value.is_object());
    settings
        .and_then(|settings| settings.get("vfCurveAutoTuned"))
        .and_then(Value::as_bool)
        == Some(true)
        || profile
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| {
                name == "Auto Tuning"
                    || name.starts_with("Auto OC VFCurve")
                    || name.starts_with("Auto UV VFCurve")
                    || name.starts_with("Auto Tuning (VF ")
            })
}

fn valid_live_vf_shape(points: &[VfCurvePoint]) -> bool {
    points.len() >= 2
        && points.iter().enumerate().all(|(index, point)| {
            point.voltage_v.is_finite()
                && point.freq_mhz.is_finite()
                && point.freq_mhz.fract() == 0.0
                && (index == 0
                    || (point.voltage_v > points[index - 1].voltage_v
                        && point.freq_mhz >= points[index - 1].freq_mhz))
        })
}

/// Activation guard: a VF profile whose live curve is above the saved curve
/// is refused, and a divergence above one step is not committed. Auto Tuning
/// profiles opt into the ±50 MHz top allowance used by their writes.
pub fn vf_profile_activation_gate(profile: &Value, live: &Value, step_mhz: f64) -> Option<Value> {
    vf_profile_activation_gate_with_adoption(profile, live, step_mhz, false)
}

pub fn vf_profile_activation_gate_with_adoption(
    profile: &Value,
    live: &Value,
    step_mhz: f64,
    allow_adoption: bool,
) -> Option<Value> {
    let Some(curve_value) = profile
        .get("settings")
        .and_then(|settings| settings.get("vfCurve"))
    else {
        return None; // genuinely absent: not a VF profile
    };
    let requested = match serde_json::from_value::<Vec<VfCurvePoint>>(curve_value.clone()) {
        Ok(curve) => curve,
        Err(_) => {
            return Some(json!({"status":"error", "committed":false,
            "message":"The saved VF curve is not a valid native curve; the active profile mapping was not changed."}))
        }
    };
    let Some(live_curve) = live
        .get("vfCurve")
        .and_then(|curve| serde_json::from_value::<Vec<VfCurvePoint>>(curve.clone()).ok())
    else {
        return Some(json!({"status":"error", "committed":false,
            "message":"The live VF curve could not be verified; the active profile mapping was not changed."}));
    };
    let requested_json = curve_value.clone();
    if live_curve.len() != requested.len() {
        return Some(json!({"status":"normalized-divergent", "committed":false,
            "message":"The live VF curve point count changed; re-run Auto Tuning at this voltage origin to validate the curve here.",
            "requestedCurve": requested_json, "effectiveCurve": curve_json(&live_curve), "frequencyDeltas": []}));
    }
    if allow_adoption {
        // Hard gate first: an Auto Tuning curve must resolve to an ordered grid
        // with the same point count before the top allowance is considered.
        if !valid_live_vf_shape(&live_curve) {
            return Some(json!({"status":"normalized-divergent", "committed":false,
                "message":"The live VF curve is not a valid ordered grid; re-run Auto Tuning at this voltage origin to validate the curve here.",
                "requestedCurve": requested_json, "effectiveCurve": curve_json(&live_curve), "frequencyDeltas": []}));
        }
        let requested_top = requested
            .iter()
            .map(|point| point.freq_mhz)
            .fold(f64::NEG_INFINITY, f64::max);
        let effective_top = live_curve
            .iter()
            .map(|point| point.freq_mhz)
            .fold(f64::NEG_INFINITY, f64::max);
        if (effective_top - requested_top).abs() > VF_SEARCH_ADOPTION_MHZ as f64 + 1e-9 {
            let verdict = classify_vf_frequency(&live_curve, &requested, step_mhz);
            return Some(json!({
                "status": if effective_top > requested_top { VF_VERDICT_UPWARD } else { VF_VERDICT_DIVERGENT },
                "committed": false,
                "message": "The live VF curve drifted more than 50 MHz from the saved Auto Tuning curve; re-run Auto Tuning at this voltage origin to validate the curve here.",
                "requestedCurve": requested_json,
                "effectiveCurve": curve_json(&live_curve),
                "frequencyDeltas": verdict.deltas,
                "maxFrequencyDeltaMhz": verdict.max_abs_mhz,
                "topDeltaMhz": (effective_top - requested_top).round() as i64,
            }));
        }
        return None;
    }
    let verdict = classify_vf_frequency(&live_curve, &requested, step_mhz);
    if verdict.verdict != VF_VERDICT_UPWARD && verdict.verdict != VF_VERDICT_DIVERGENT {
        return None;
    }
    let message = if verdict.verdict == VF_VERDICT_UPWARD {
        "The live curve has a point above the saved profile. The profile was applied but is not activated; restore or re-run Auto Tuning."
    } else {
        "The driver normalized the live curve more than one frequency step from the saved profile. The profile was applied but is not activated. Re-run Auto Tuning at this voltage origin to validate the curve here."
    };
    Some(json!({
        "status": verdict.verdict,
        "committed": false,
        "message": message,
        "requestedCurve": requested_json,
        "effectiveCurve": curve_json(&live_curve),
        "frequencyDeltas": verdict.deltas,
        "maxFrequencyDeltaMhz": verdict.max_abs_mhz,
    }))
}

/// The commit note for an Auto Tuning activation whose live curve is the
/// driver's own re-solve within the ±50 MHz allowance.
pub fn vf_profile_activation_adoption(
    profile: &Value,
    live: &Value,
    step_mhz: f64,
) -> Option<Value> {
    if !is_auto_tuned_profile(profile) {
        return None;
    }
    let requested: Vec<VfCurvePoint> =
        serde_json::from_value(profile.get("settings")?.get("vfCurve")?.clone()).ok()?;
    let live_curve: Vec<VfCurvePoint> =
        serde_json::from_value(live.get("vfCurve")?.clone()).ok()?;
    if !valid_live_vf_shape(&live_curve) || live_curve.len() != requested.len() {
        return None;
    }
    let requested_top = requested
        .iter()
        .map(|point| point.freq_mhz)
        .fold(f64::NEG_INFINITY, f64::max);
    let effective_top = live_curve
        .iter()
        .map(|point| point.freq_mhz)
        .fold(f64::NEG_INFINITY, f64::max);
    let drift = (effective_top - requested_top).round() as i64;
    if drift == 0 || drift.abs() > VF_SEARCH_ADOPTION_MHZ {
        return None;
    }
    let verdict = classify_vf_frequency(&live_curve, &requested, step_mhz);
    Some(json!({
        "status": if drift > 0 { "adopted-upward" } else { VF_VERDICT_SMALL },
        "committed": true,
        "driftMhz": drift,
        "message": format!(
            "Activated with the driver's re-solved curve (adopted-upward, top {:+.0} MHz drift).",
            drift as f64,
        ),
        "requestedCurve": profile.get("settings").and_then(|settings| settings.get("vfCurve")).cloned(),
        "effectiveCurve": curve_json(&live_curve),
        "frequencyDeltas": verdict.deltas,
        "maxFrequencyDeltaMhz": verdict.max_abs_mhz,
    }))
}

#[derive(Clone, Debug)]
struct StableLive {
    points: Vec<VfCurvePoint>,
    origin_drift_mv: i64,
}

#[derive(Clone, Debug)]
struct StableError {
    /// Some(IGCL) for a read failure; None for a genuine quorum/shape failure.
    code: Option<u32>,
    detail: String,
}

fn same_frequency_shape(left: &[VfCurvePoint], right: &[VfCurvePoint]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(point, other)| point.freq_mhz == other.freq_mhz)
}

/// A uniform relative-voltage shift in whole mV, tolerant of one mV of
/// read-back rounding noise. Frequencies are compared separately and exactly.
fn uniform_relative_voltage_shift_mv(left: &[VfCurvePoint], right: &[VfCurvePoint]) -> Option<i64> {
    if left.len() != right.len() || left.len() < 2 {
        return None;
    }
    let shift = ((left[0].voltage_v - right[0].voltage_v) * 1000.0).round() as i64;
    left.iter()
        .zip(right)
        .all(|(point, other)| {
            let delta = (point.voltage_v - other.voltage_v) * 1000.0;
            (delta - shift as f64).abs() <= 1.0
        })
        .then_some(shift)
}

fn stable_live(
    backend: &mut dyn VfBackend,
    options: &VfVerifyOptions,
) -> Result<StableLive, StableError> {
    let attempts = options.max_attempts.max(1);
    let quorum = options.quorum.clamp(1, attempts);
    let mut observations: Vec<Vec<VfCurvePoint>> = Vec::new();
    let mut last_error = 0x4000_000b_u32;
    for attempt in 0..attempts {
        match backend.read_live() {
            Ok(points) => {
                observations.push(canonical(&points));
                if observations.len() >= quorum {
                    let latest = observations.last().expect("non-empty");
                    let matching = observations
                        .iter()
                        .filter(|points| {
                            same_frequency_shape(points, latest)
                                && uniform_relative_voltage_shift_mv(points, latest).is_some_and(
                                    |shift| {
                                        (shift as f64 / 1000.0).abs()
                                            <= VF_PROFILE_REFERENCE_ORIGIN_TOLERANCE_V + 1e-9
                                    },
                                )
                        })
                        .count();
                    if matching >= quorum {
                        let first_origin = observations[0]
                            .first()
                            .map(|point| point.voltage_v)
                            .unwrap_or(0.0);
                        let latest_origin =
                            latest.first().map(|point| point.voltage_v).unwrap_or(0.0);
                        return Ok(StableLive {
                            points: latest.clone(),
                            origin_drift_mv: ((latest_origin - first_origin) * 1000.0).round()
                                as i64,
                        });
                    }
                }
            }
            Err(result) => last_error = result,
        }
        if attempt + 1 < attempts && options.poll_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(options.poll_ms));
        }
    }
    if observations.len() < 2 {
        return Err(StableError {
            code: Some(last_error),
            detail: format!(
                "only {} successful LIVE read(s); no stable quorum",
                observations.len()
            ),
        });
    }
    let latest = observations.last().expect("non-empty");
    let max_freq_delta = observations
        .iter()
        .flat_map(|points| {
            points
                .iter()
                .zip(latest)
                .map(|(point, other)| (point.freq_mhz - other.freq_mhz).abs())
        })
        .fold(0.0_f64, f64::max);
    let origins: Vec<i64> = observations
        .iter()
        .filter_map(|points| {
            points
                .first()
                .map(|point| (point.voltage_v * 1000.0).round() as i64)
        })
        .collect();
    let min_origin = origins.iter().copied().min().unwrap_or(0);
    let max_origin = origins.iter().copied().max().unwrap_or(0);
    Err(StableError {
        code: None,
        detail: format!(
            "frequencies varied by up to {:.0} MHz and the voltage origin drifted {}..{} mV across {} reads",
            max_freq_delta, min_origin, max_origin, observations.len(),
        ),
    })
}

fn stable_live_with_retry(
    backend: &mut dyn VfBackend,
    options: &VfVerifyOptions,
) -> Result<StableLive, StableError> {
    match stable_live(backend, options) {
        Ok(value) => Ok(value),
        Err(first) => {
            // One transient quorum miss is retried with a longer settle before
            // the write is declared unstable.
            std::thread::sleep(std::time::Duration::from_millis(250));
            match stable_live(backend, options) {
                Ok(value) => Ok(value),
                Err(second) => Err(StableError {
                    code: second.code.or(first.code),
                    detail: format!("first attempt: {}; retry: {}", first.detail, second.detail),
                }),
            }
        }
    }
}

pub trait VfBackend {
    fn read_stock(&mut self) -> Result<Vec<(u32, u32)>, u32>;
    fn read_live(&mut self) -> Result<Vec<(u32, u32)>, u32>;
    fn write_curve(&mut self, points: &[(u32, u32)]) -> u32;
    /// Canonical core offsets (MHz, V).
    fn read_offsets(&mut self) -> Result<(f64, f64), u32>;
    /// Retry requires an independent physical-target check; unknown is denied.
    fn retry_binding_valid(&mut self) -> bool { false }
}

fn fail(error_code: &str, message: impl Into<String>) -> Value {
    json!({"ok": false, "perControl": {"vfCurve": {
        "ok": false, "errorCode": error_code, "message": message.into(),
    }}})
}

/// Stamp the authoritative per-device latch state onto an existing
/// perControl.vfCurve envelope. Additive only: the original diagnostic,
/// rollback record and curves are never touched.
fn stamp_vf_envelope(result: &mut Value, device_key: &str) {
    let Some(entry) = result
        .get_mut("perControl")
        .and_then(|per_control| per_control.get_mut("vfCurve"))
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    entry.insert("deviceKey".to_string(), json!(device_key));
    // Never downgrade an explicitly pending envelope (an unverified
    // rollback on a keyless fixture still reports cleanup-pending).
    let pending = entry
        .get("cleanupPending")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || cleanup_latched(device_key);
    entry.insert("cleanupPending".to_string(), json!(pending));
}

fn scalar_controls_ok(result: &Value) -> bool {
    ["gpuFreqOffsetMhz", "gpuVoltOffsetV"].iter().all(|key| {
        result["perControl"][key]["ok"] == json!(true)
            && result["perControl"][key]["readBackEqual"] == json!(true)
    })
}

/// Apply a legacy profile that carries a custom curve AND nonzero scalar offsets.
///
/// The driver only accepts a curve write with both core offsets at zero, so the
/// proven order is: zero offsets -> write curve -> re-apply the requested
/// offsets ONLY after the curve write is verified, checking each read-back.
/// Every failure path restores the ORIGINAL offsets (never the requested ones)
/// and returns an error envelope, so the profile is never committed from a
/// partial bracket.
fn apply_vf_curve_with_offsets_inner(
    settings: &Value,
    caps: &Value,
    backend: &mut dyn VfBackend,
    apply_offsets: &mut dyn FnMut(f64, f64) -> Value,
    options: &VfVerifyOptions,
) -> Value {
    // D-PTL: the legacy VF bracket is held whole for Panther Lake - neither
    // the offset zero/restore writes nor the curve write may run.
    if super::device_limits::is_panther_lake_device(caps) {
        let held = |control: &str| json!({control: {"ok": false, "errorCode": "unsupported", "message": super::device_limits::PANTHER_LAKE_TUNING_HELD_MESSAGE}});
        let mut per_control = held("vfCurve");
        per_control
            .as_object_mut()
            .unwrap()
            .extend(held("gpuFreqOffsetMhz").as_object().unwrap().clone());
        per_control
            .as_object_mut()
            .unwrap()
            .extend(held("gpuVoltOffsetV").as_object().unwrap().clone());
        return json!({"ok": false, "perControl": per_control});
    }
    let requested_frequency = settings.get("gpuFreqOffsetMhz").and_then(Value::as_f64);
    let requested_voltage = settings.get("gpuVoltOffsetV").and_then(Value::as_f64);
    let Ok((original_frequency, original_voltage)) = backend.read_offsets() else {
        return fail("dependency-failed", "The active GPU core offsets could not be read, so the legacy VF profile was not written.");
    };
    let zero = apply_offsets(0.0, 0.0);
    if !scalar_controls_ok(&zero) {
        // The zeroing step may have partially applied; put the ORIGINAL
        // offsets back before reporting the refusal.
        let restore = apply_offsets(original_frequency, original_voltage);
        return json!({"ok": false, "perControl": {
            "vfCurve": {"ok": false, "errorCode": "dependency-failed",
                "message": "The core offsets could not be zeroed before the legacy VF curve. No profile settings were written."},
            "gpuFreqOffsetMhz": restore["perControl"]["gpuFreqOffsetMhz"].clone(),
            "gpuVoltOffsetV": restore["perControl"]["gpuVoltOffsetV"].clone(),
        }});
    }
    let mut curve_settings = settings.clone();
    if let Some(map) = curve_settings.as_object_mut() {
        map.remove("gpuFreqOffsetMhz");
        map.remove("gpuVoltOffsetV");
    }
    let curve = apply_vf_curve(&curve_settings, caps, backend, options);
    if curve.get("ok") != Some(&Value::Bool(true)) {
        // The curve was not applied: restore the ORIGINAL offsets, never the
        // requested ones, and never report the profile as committed.
        let restore = apply_offsets(original_frequency, original_voltage);
        return json!({"ok": false, "perControl": {
            "vfCurve": curve["perControl"]["vfCurve"].clone(),
            "gpuFreqOffsetMhz": restore["perControl"]["gpuFreqOffsetMhz"].clone(),
            "gpuVoltOffsetV": restore["perControl"]["gpuVoltOffsetV"].clone(),
        }});
    }
    // The curve write is verified; only now write the requested offsets.
    let applied = apply_offsets(
        requested_frequency.unwrap_or(original_frequency),
        requested_voltage.unwrap_or(original_voltage),
    );
    if !scalar_controls_ok(&applied) {
        // The curve write succeeded and was verified; only the requested
        // offsets are unproven. Name that residual state instead of a bare
        // dependency error, and never report the profile as committed.
        return json!({"ok": false, "stateMayHaveChanged": true, "perControl": {
            "vfCurve": {
                "ok": false, "errorCode": "cleanup-pending",
                "stateMayHaveChanged": true, "silentNoop": false,
                "residualState": {"vfCurve": "applied", "coreOffsets": "unverified"},
                "applyTrace": curve["perControl"]["vfCurve"]["applyTrace"],
                "message": "The legacy VF curve was written and verified, but the stored core offsets did not read back. The curve stays applied and the core offsets are unverified; re-apply the offsets or reset the GPU before another write.",
            },
            "gpuFreqOffsetMhz": applied["perControl"]["gpuFreqOffsetMhz"].clone(),
            "gpuVoltOffsetV": applied["perControl"]["gpuVoltOffsetV"].clone(),
        }});
    }
    json!({"ok": true, "perControl": {
        "vfCurve": curve["perControl"]["vfCurve"].clone(),
        "gpuFreqOffsetMhz": applied["perControl"]["gpuFreqOffsetMhz"].clone(),
        "gpuVoltOffsetV": applied["perControl"]["gpuVoltOffsetV"].clone(),
    }})
}

pub fn apply_vf_curve_with_offsets(
    settings: &Value,
    caps: &Value,
    backend: &mut dyn VfBackend,
    apply_offsets: &mut dyn FnMut(f64, f64) -> Value,
    options: &VfVerifyOptions,
) -> Value {
    let device_key = device_key_for(caps);
    let mut result =
        apply_vf_curve_with_offsets_inner(settings, caps, backend, apply_offsets, options);
    stamp_vf_envelope(&mut result, &device_key);
    result
}

/// Battlemage-class adapter detection for driver-normalized VF acceptance.
pub fn is_battlemage(caps: &Value) -> bool {
    // D-PTL: Panther Lake PCI identity wins over the name tokens below.
    if super::device_limits::is_panther_lake_device(caps) {
        return false;
    }
    let name = caps
        .get("deviceName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    ["b580", "b570", "b50", "b60", "battlemage"]
        .iter()
        .any(|token| name.contains(token))
}

fn canonical(points: &[(u32, u32)]) -> Vec<VfCurvePoint> {
    points
        .iter()
        .map(|(voltage, frequency)| VfCurvePoint {
            voltage_v: f64::from(*voltage) / 1000.0,
            freq_mhz: f64::from(*frequency),
        })
        .collect()
}

fn curve_json(points: &[VfCurvePoint]) -> Value {
    Value::Array(
        points
            .iter()
            .map(|point| {
                json!({
                    "voltageV": point.voltage_v, "freqMhz": point.freq_mhz,
                })
            })
            .collect(),
    )
}

// Keep native coordinates on the same bound VfBackend throughout the transaction.
// A changed LIVE origin alone is never evidence that STOCK moved.
type NativeCurve = Vec<(u32, u32)>;

struct VfCapture<'a> {
    stock: &'a [(u32, u32)],
    live: &'a [(u32, u32)],
    offsets: (f64, f64),
    range: &'a VfCurveRange,
}

fn restore_mv(fresh: u32, live: u32, stock: u32) -> Option<u32> {
    u32::try_from(i64::from(fresh) + i64::from(live) - i64::from(stock)).ok()
}

impl VfCapture<'_> {
    fn target(&self, fresh: &[(u32, u32)]) -> Option<NativeCurve> {
        if fresh.len() != self.stock.len()
            || fresh.len() != self.live.len()
            || !is_valid_native_vf_curve(Some(&canonical(fresh)), self.range)
        {
            return None;
        }
        // The fresh STOCK grid must be the captured grid in normalized
        // shape: exact frequencies and at most a uniform origin shift
        // (plus 1 mV of read-back noise) away. A moved grid outside that
        // tolerance cannot be rebased safely, so no target is offered.
        if !normalized_points_match(&canonical(self.stock), &canonical(fresh)) {
            return None;
        }
        let mut target = Vec::with_capacity(fresh.len());
        for ((&(v, _f), &(old_v, _old_f)), &(live_v, live_f)) in
            fresh.iter().zip(self.stock).zip(self.live)
        {
            target.push((restore_mv(v, live_v, old_v)?, live_f));
        }
        prepare_vf_curve_for_driver(&canonical(&target), self.range)?;
        Some(target)
    }

    fn fresh_target(&self, backend: &mut dyn VfBackend) -> Option<NativeCurve> {
        if backend.read_offsets().ok()? != self.offsets {
            return None;
        }
        let stock = backend.read_stock().ok()?;
        let target = self.target(&stock)?;
        if backend.read_offsets().ok()? != self.offsets {
            return None;
        }
        // The bracket STOCK re-read is judged in normalized shape, not by
        // equality: a re-solved origin between the two reads is not a move.
        let stock_recheck = backend.read_stock().ok()?;
        if !normalized_native_match(&stock, &stock_recheck) {
            return None;
        }
        Some(target)
    }

    fn verify(
        &self,
        backend: &mut dyn VfBackend,
        options: &VfVerifyOptions,
        residual: &mut Option<NativeCurve>,
    ) -> bool {
        let offsets = backend.read_offsets();
        let stock = backend.read_stock();
        // A rollback quorum must agree in normalized shape: exact
        // frequencies, one common origin within tolerance, residual
        // within 1 mV. Keep the last observed LIVE even if another
        // getter invalidates the proof.
        let quorum = options.quorum.clamp(1, options.max_attempts.max(1)).max(2);
        let mut index = 0;
        let mut retries = 0;
        while index < quorum {
            if index != 0 && options.poll_ms != 0 {
                std::thread::sleep(std::time::Duration::from_millis(options.poll_ms));
            }
            let points = match backend.read_live() {
                Ok(points) => points,
                // A transient native read error is retried a bounded number
                // of times before the restore is declared unverified.
                Err(_) if retries < RESTORE_READ_RETRIES => {
                    retries += 1;
                    continue;
                }
                Err(_) => return false,
            };
            let unstable = residual
                .as_ref()
                .is_some_and(|previous| !normalized_native_match(previous, &points));
            *residual = Some(points);
            if unstable {
                return false;
            }
            index += 1;
        }
        let (Ok(stock), Some(points)) = (stock, residual.as_ref()) else {
            return false;
        };
        let stock_stable = backend
            .read_stock()
            .map(|recheck| normalized_native_match(&stock, &recheck))
            .unwrap_or(false);
        if offsets != Ok(self.offsets)
            || !stock_stable
            || backend.read_offsets() != Ok(self.offsets)
            || !is_valid_native_vf_curve(Some(&canonical(points)), self.range)
        {
            return false;
        }
        let Some(expected) = self.target(&stock) else {
            return false;
        };
        // Judge with the shared normalized model (exact MHz, one common origin
        // within the documented tolerance, 1 mV residual) and keep `residual`
        // as the recorded read-back when it still fails.
        normalized_points_match(&canonical(&expected), &canonical(points))
    }
}

/// A rejected apply stays rejected even after a verified compensation.
fn restore_previous_curve(
    backend: &mut dyn VfBackend,
    capture: &VfCapture<'_>,
    device_key: &str,
    rejected: Option<&[VfCurvePoint]>,
    options: &VfVerifyOptions,
    cause_code: &str,
    cause: String,
) -> Value {
    invalidate_proofs_for_device(device_key);
    let mut residual = None;
    let mut set_result = None;
    let restored = if let Some(target) = capture.fresh_target(backend) {
        let status = backend.write_curve(&target);
        set_result = Some(status);
        capture.verify(backend, options, &mut residual) && status == 0
    } else {
        false
    };
    if !restored {
        set_cleanup_latch(device_key);
    }
    let read_back_json = residual
        .as_deref()
        .map(|points| curve_json(&canonical(points)))
        .unwrap_or(Value::Null);
    let rollback_message = if restored {
        "the captured LIVE curve was restored and verified"
    } else if set_result.is_none() {
        "no restore write was sent: a safe target on a consistent STOCK grid could not be established"
    } else {
        "the restore write could not be verified; the GPU may still be running the rejected curve"
    };

    let mut entry = json!({
        "ok": false,
        "errorCode": if restored { cause_code } else { "cleanup-pending" },
        "deviceKey": device_key,
        "cleanupPending": cleanup_latched(device_key),
        "readBackEqual": false,
        "silentNoop": false,
        "restored": restored,
        "rollback": {
            "attempted": set_result.is_some(),
            "ok": restored,
            "setResult": set_result,
            "readBackCurve": read_back_json.clone(),
            "message": rollback_message,
        },
        "message": if restored {
            format!("{cause}; the previously applied LIVE curve was restored and verified, so no profile settings were committed")
        } else {
            format!("{cause}; the previous LIVE curve could NOT be restored or verified. The GPU may still be running the rejected curve; refresh the tuning page or apply a known-good curve before the next write")
        },
    });
    if let Some(rejected) = rejected {
        entry["rejectedCurve"] = curve_json(rejected);
    }
    if !restored {
        // The rejected curve can still be live, so any retry must be gated.
        entry["stateMayHaveChanged"] = json!(true);
        entry["cleanupPending"] = json!(true);
        entry["residualCurve"] = if set_result.is_none() {
            rejected.map(curve_json).unwrap_or(Value::Null)
        } else {
            read_back_json
        };
    }
    json!({"ok": false, "perControl": {"vfCurve": entry}})
}

pub fn apply_vf_curve(
    settings: &Value,
    caps: &Value,
    backend: &mut dyn VfBackend,
    options: &VfVerifyOptions,
) -> Value {
    let device_key = device_key_for(caps);
    let mut trace = json!({"attempts": []});
    let mut result = apply_vf_curve_inner(settings, caps, backend, options, None, &mut trace);
    let entry = &result["perControl"]["vfCurve"];
    trace["rollback"] = if entry["rollback"].is_object() {
        json!({"attempted": entry["rollback"]["attempted"], "status": entry["rollback"]["setResult"], "verified": entry["rollback"]["ok"]})
    } else { Value::Null };
    if let Some(attempt) = trace["attempts"].as_array_mut().and_then(|items| items.last_mut()) {
        if attempt["verdict"].is_null() {
            attempt["verdict"] = json!("refuse");
            if attempt["failure"].is_null() { attempt["failure"] = entry["errorCode"].clone(); }
        }
    }
    if let Some(entry) = result["perControl"]["vfCurve"].as_object_mut() {
        entry.insert("applyTrace".into(), trace);
    }
    stamp_vf_envelope(&mut result, &device_key);
    result
}

/// Apply one custom VF curve. Returns `{ok, perControl:{vfCurve:...}}`.
fn apply_vf_curve_inner(
    settings: &Value,
    caps: &Value,
    backend: &mut dyn VfBackend,
    options: &VfVerifyOptions,
    previous_offsets: Option<(f64, f64)>,
    trace: &mut Value,
) -> Value {
    // D-PTL: VF curve writes are held for Panther Lake laptop iGPUs before
    // any driver read/write in this function can run.
    if super::device_limits::is_panther_lake_device(caps) {
        return fail(
            "unsupported",
            super::device_limits::PANTHER_LAKE_TUNING_HELD_MESSAGE,
        );
    }
    let Some(range_value) = caps.get("vfCurveRange") else {
        return fail(
            "unsupported",
            "custom VF curve not supported on this device",
        );
    };
    let Ok(range) = serde_json::from_value::<VfCurveRange>(range_value.clone()) else {
        return fail("unsupported", "the VF curve range is malformed");
    };
    let Some(points) = settings.get("vfCurve").and_then(Value::as_array) else {
        return fail("invalid-argument", "vfCurve must be an array of points");
    };
    let mut curve = Vec::with_capacity(points.len());
    for point in points {
        let (Some(voltage), Some(frequency)) = (
            point
                .get("voltageV")
                .and_then(Value::as_f64)
                .filter(|value| value.is_finite()),
            point
                .get("freqMhz")
                .and_then(Value::as_f64)
                .filter(|value| value.is_finite()),
        ) else {
            return fail("out-of-range", "VF curve points must be finite");
        };
        curve.push(VfCurvePoint {
            voltage_v: voltage,
            freq_mhz: frequency,
        });
    }
    if curve.len() < 2 || curve.len() > range.max_points.max(2.0) as usize {
        return fail(
            "out-of-range",
            "VF curve point count is outside the supported range",
        );
    }
    if !curve
        .windows(2)
        .all(|pair| pair[1].voltage_v > pair[0].voltage_v && pair[1].freq_mhz >= pair[0].freq_mhz)
    {
        return fail("out-of-range", "VF curve points must be ordered");
    }
    let Some(mut prepared) = prepare_vf_curve_for_driver(&curve, &range) else {
        return fail("out-of-range", "VF curve voltages must match the driver voltage step, and frequencies must be whole MHz values within the supported range");
    };

    trace["attempts"].as_array_mut().unwrap().push(json!({
        "phase":"capture", "verdict":null, "failure":null,
        "stock":{"initial":null,"recheck":null}, "live":{"initial":null,"recheck":null},
        "offsets":{"initial":null,"recheck":null}
    }));
    let attempt_index = trace["attempts"].as_array().unwrap().len() - 1;
    let reset = settings.get("vfCurveResetToDefault") == Some(&Value::Bool(true));
    if settings.get("vfCurveResetToDefault").is_some() && !reset {
        return fail("invalid-argument", "VF reset intent must be true");
    }
    if reset && settings.get("vfCurveBaseline").is_some() {
        return fail("invalid-argument", "VF reset and baseline cannot be combined");
    }
    let device_key = device_key_for(caps);
    let mut latched_reset_pending_clear = false;
    let mut proof_stock = None;
    if reset && cleanup_latched(&device_key) {
        trace["attempts"][attempt_index]["phase"] = json!("cleanup_proof");
        let mut samples = Vec::new();
        let verdict = stock_recovery_verdict(backend, &range, &mut samples);
        trace["attempts"][attempt_index]["cleanupSamples"] = json!(samples);
        match verdict {
            StockRecovery::Proven(stock) => {
                trace["attempts"][attempt_index]["cleanupProof"] = json!({"verdict":"proven"});
                proof_stock = Some(stock);
                // The proof precedes the write-authorizing capture. Keep the
                // latch until that capture and bracket reconcile with it, or
                // a later setter has verified STOCK recovery.
                latched_reset_pending_clear = true;
            }
            StockRecovery::NonStock => {
                trace["attempts"][attempt_index]["cleanupProof"] = json!({"verdict":"non_stock"});
                latched_reset_pending_clear = true;
            }
            StockRecovery::Unsafe(reason, code) => {
                trace["attempts"][attempt_index]["cleanupProof"] = json!({"verdict":"unsafe", "failure":reason, "error":code});
                trace["attempts"][attempt_index]["failure"] = json!(reason);
                return json!({"ok":false, "perControl":{"vfCurve":{
                    "ok":false, "errorCode":"cleanup-pending", "cleanupPending":true,
                    "message":"VF cleanup proof encountered an unsafe or unreadable state; no curve write was sent."
                }}});
            }
        }
    }
    trace["attempts"][attempt_index]["phase"] = json!("capture");
    let offsets_read = backend.read_offsets();
    trace["attempts"][attempt_index]["offsets"]["initial"] = offset_read_info(offsets_read);
    let offsets = match offsets_read {
        Ok(offsets) if offsets_zero(offsets) => offsets,
        Ok(_) => { trace["attempts"][attempt_index]["failure"] = json!("active_offsets"); return fail("dependency-failed", "Reset the GPU core frequency and voltage offsets to zero before applying a custom VF curve. The driver uses both controls on the same tuning surface."); },
        Err(_) => { trace["attempts"][attempt_index]["failure"] = json!("offsets_read_error"); return fail("dependency-failed", "The active GPU core offsets could not be read, so the VF curve was not written. Verify both core offsets before applying a curve."); },
    };
    if previous_offsets.is_some_and(|previous| !offsets_unchanged(previous, Ok(offsets))) {
        trace["recaptureFailure"] = json!("offsets_changed");
        trace["attempts"][attempt_index]["failure"] = json!("offsets_changed");
        return fail("readback-unstable", "The VF capture or core offsets changed; no curve write was sent.");
    }
    let scalar_key = scalar_key_for(settings, offsets);
    let stock_read = backend.read_stock();
    trace["attempts"][attempt_index]["stock"]["initial"] = curve_read_info(stock_read.as_ref());
    let stock = match stock_read {
        Ok(points) => points,
        Err(result) => {
            trace["attempts"][attempt_index]["failure"] = json!("stock_read_error");
            return fail(
                igcl_error_code(result).unwrap_or("readback-unverified"),
                "the driver STOCK VF curve could not be read",
            )
        }
    };
    let live_read = backend.read_live();
    trace["attempts"][attempt_index]["live"]["initial"] = curve_read_info(live_read.as_ref());
    let live = match live_read {
        Ok(points) => points,
        Err(result) => {
            trace["attempts"][attempt_index]["failure"] = json!("live_read_error");
            return fail(
                igcl_error_code(result).unwrap_or("readback-unverified"),
                "the driver LIVE VF curve could not be read",
            )
        }
    };
    trace["preLiveTop"] = native_top(&live);
    trace["captureStockTop"] = native_top(&stock);
    trace["captureOffsets"] = json!({"frequencyMhz": offsets.0, "voltageV": offsets.1});
    if stock.len() != prepared.len() {
        trace["attempts"][attempt_index]["failure"] = json!("stock_point_count");
        return fail("out-of-range", format!(
            "Battlemage requires the driver's current {}-point simplified VF table; point count cannot be changed",
            stock.len()));
    }
    let stock_canonical = canonical(&stock);
    let live_canonical = canonical(&live);
    if !is_valid_native_vf_curve(Some(&stock_canonical), &range)
        || !is_valid_native_vf_curve(Some(&live_canonical), &range)
    {
        trace["attempts"][attempt_index]["failure"] = json!("invalid_capture_curve");
        return fail(
            "io-failed",
            "the driver returned an invalid simplified VF curve shape; no change was written",
        );
    }
    if live.len() != prepared.len() {
        trace["attempts"][attempt_index]["failure"] = json!("live_point_count");
        return fail("readback-unverified", "the current LIVE VF curve does not match the requested point count; no curve write was sent");
    }
    let mut voltage_only_shift = false;
    if reset {
        if !is_battlemage(caps) {
            return fail("unsupported", "VF reset intent requires a Battlemage GPU");
        }
        let Some(stock_target) = prepare_vf_curve_for_driver(&stock_canonical, &range) else {
            return fail(
                "readback-unverified",
                "the current STOCK VF curve cannot be used as a reset target",
            );
        };
        prepared = stock_target;
    } else if let Some(reference) = settings.get("vfCurveBaseline") {
        let Ok(reference) = serde_json::from_value::<Vec<VfCurvePoint>>(reference.clone()) else {
            return fail("invalid-argument", "the VF baseline is invalid");
        };
        if !is_valid_native_vf_curve(Some(&reference), &range)
            || !matches_vf_curve_reference(&reference, &live_canonical)
        {
            trace["attempts"][attempt_index]["failure"] = json!("baseline_mismatch");
            return fail(
                "readback-unstable",
                "the VF baseline no longer matches the current LIVE curve; no write was sent",
            );
        }
        let Some(rebased) =
            rebase_vf_curve_to_reference(&curve, &reference, &live_canonical, &range)
        else {
            trace["attempts"][attempt_index]["failure"] = json!("rebase_out_of_range_or_grid");
            return fail(
                "out-of-range",
                "the rebased VF curve is outside the driver range or grid",
            );
        };
        voltage_only_shift =
            uniform_voltage_shift_mv(&curve, &reference).is_some_and(|shift| shift != 0);
        prepared = rebased;
    }
    let mode = resolve_envelope_mode(settings, options, reset);
    // Auto Tuning's search apply sends the validated winner (a driver
    // read-back captured at the run's voltage origin) with the current LIVE
    // curve as its baseline. When the winner is the LIVE curve up to the
    // documented common-origin drift, the relative curve is already live:
    // writing the stale absolute coordinates would only displace it, so this
    // is decided on the pre-re-anchor curve and reported as a verified no-op.
    let search_already_live = options.search_admission
        && !reset
        && settings.get("vfCurveBaseline").is_some()
        && normalized_points_match(&prepared, &live_canonical);
    if cleanup_latched(&device_key) && !reset {
            let mut diagnostic = VfDiagnostic::new("VF_CLEANUP_PENDING");
            diagnostic.set_verify_reason("cleanup latch active");
            return json!({"ok": false, "perControl": {"vfCurve": {
                "ok": false, "errorCode": "cleanup-pending",
                "message": "VF cleanup latch is active; verified STOCK recovery is required before further VF writes.",
                "readBackEqual": false, "silentNoop": false,
                "readBackCurve": curve_json(&live_canonical),
                "vfDiagnostic": diagnostic,
            }}});
    }
    // The driver re-solves the VF table's common voltage origin between reads
    // (the documented B580 drift, up to 150 mV), so the pre-write bracket is
    // judged in normalized shape exactly like the rollback quorum - never by
    // raw equality. Frequencies and point count must still match exactly,
    // STOCK and LIVE must move by the SAME origin shift (a relative change is
    // a real change), and the offsets must stay put.
    let recheck_live = backend.read_live();
    let recheck_stock = backend.read_stock();
    let recheck_offsets = backend.read_offsets();
    let live_shift = recheck_live.as_ref().ok().and_then(|fresh| normalized_native_shift_mv(&live, fresh));
    let stock_shift = recheck_stock.as_ref().ok().and_then(|fresh| normalized_native_shift_mv(&stock, fresh));
    let offsets_active = recheck_offsets.is_ok_and(|value| !offsets_zero(value));
    let offsets_ok = offsets_unchanged(offsets, recheck_offsets)
        && recheck_offsets.is_ok_and(offsets_zero);
    let failure = if offsets_active { Some("active_offsets") }
        else if live_shift.is_none() { Some("live_mismatch") }
        else if stock_shift.is_none() { Some("stock_mismatch") }
        else if (live_shift.unwrap() - stock_shift.unwrap()).abs() > 1 { Some("unequal_shifts") }
        else if !offsets_ok { Some("offsets_changed") }
        else { None };
    let attempt = &mut trace["attempts"][attempt_index];
    attempt["phase"] = json!("prewrite_bracket");
    attempt["stock"] = curve_compare(&stock, recheck_stock.as_ref());
    attempt["live"] = curve_compare(&live, recheck_live.as_ref());
    attempt["offsets"]["recheck"] = offset_read_info(recheck_offsets);
    let bracket = json!({
        "captureLiveTop": native_top(&live), "captureStockTop": native_top(&stock),
        "captureOffsets": {"frequencyMhz": offsets.0, "voltageV": offsets.1},
        "liveTop": recheck_live.as_ref().ok().map(|curve| native_top(curve)),
        "stockTop": recheck_stock.as_ref().ok().map(|curve| native_top(curve)),
        "liveShiftMv": live_shift, "stockShiftMv": stock_shift,
        "liveFailure": native_mismatch_reason(&live, recheck_live.as_ref()),
        "stockFailure": native_mismatch_reason(&stock, recheck_stock.as_ref()),
        "liveObservedShiftMv": recheck_live.as_ref().ok().and_then(|curve| curve.first()).zip(live.first()).map(|(actual, expected)| i64::from(actual.0) - i64::from(expected.0)),
        "stockObservedShiftMv": recheck_stock.as_ref().ok().and_then(|curve| curve.first()).zip(stock.first()).map(|(actual, expected)| i64::from(actual.0) - i64::from(expected.0)),
        "offsets": recheck_offsets.ok().map(|(frequency, voltage)| json!({"frequencyMhz": frequency, "voltageV": voltage})),
        "verdict": if failure.is_none() { "pass" } else { "refuse" },
        "failure": failure,
    });
    for (key, value) in bracket.as_object().unwrap() {
        if key != "offsets" { attempt[key] = value.clone(); }
    }
    if failure.is_some() {
        if offsets_active {
            return fail("dependency-failed", "The GPU core offsets became active; no curve write was sent.");
        }
        if previous_offsets.is_none() {
            if !backend.retry_binding_valid() {
                trace["recaptureFailure"] = json!("device_binding");
                return fail("readback-unstable", "The GPU identity could not be revalidated; no curve write was sent.");
            }
            return apply_vf_curve_inner(settings, caps, backend, options, Some(offsets), trace);
        }
        return fail(
            "readback-unstable",
            "The VF capture or core offsets changed; no curve write was sent.",
        );
    }
    let origin_shift = live_shift.unwrap();
    // A baseline or reset target is relative to the captured table: re-anchor
    // it to the fresh origin so the write lands at the validated position.
    // An already-live search result is not written, so it is not re-anchored.
    if !search_already_live
        && (reset || settings.get("vfCurveBaseline").is_some())
        && origin_shift != 0
    {
        let shifted: Vec<VfCurvePoint> = prepared
            .iter()
            .map(|point| VfCurvePoint {
                voltage_v: point.voltage_v + origin_shift as f64 / 1000.0,
                freq_mhz: point.freq_mhz,
            })
            .collect();
        match prepare_vf_curve_for_driver(&shifted, &range) {
            Some(next) => prepared = next,
            None => {
                trace["postBracketFailure"] = json!("reanchored_target_off_grid");
                return fail(
                    "out-of-range",
                    "The driver moved the VF table origin and the requested curve is no longer on its voltage grid; no curve write was sent.",
                )
            }
        }
    }
    let capture = VfCapture {
        stock: &stock,
        live: &live,
        offsets,
        range: &range,
    };
    let exact_noop = same_vf_curve(Some(&prepared), Some(&live_canonical), 0.0, 0.0);
    let reset_noop = reset && uniform_voltage_shift_mv(&prepared, &live_canonical).is_some();
    let normalized_noop = search_already_live && !exact_noop && !reset_noop;
    if exact_noop || reset_noop || search_already_live {
        if reset && latched_reset_pending_clear {
            let reconciled = proof_stock.as_ref().is_some_and(|proof| {
                normalized_points_match(proof, &stock_canonical)
                    && normalized_points_match(&stock_canonical, &live_canonical)
            });
            if !reconciled {
                return fail("cleanup-pending", "The captured STOCK curve did not reconcile with the recovery proof; cleanup remains pending.");
            }
            clear_cleanup_latch_and_proofs(&device_key);
        }
        return json!({"ok": true, "perControl": {"vfCurve": {
            "ok": true, "readBackEqual": true, "normalized": normalized_noop,
            "activationVerdict": if normalized_noop { VF_VERDICT_SMALL } else { VF_VERDICT_EXACT },
            "frequencyDeltas": vec![0_i64; live_canonical.len()],
            "maxFrequencyDeltaMhz": 0,
            "readBackCurve": curve_json(&live_canonical),
        }}});
    }

    // UD3: replay is skipped for search-admission and restore applies.
    // A search apply must never re-derive (or delete) a manual proof, and a
    // restore always takes a fresh setter write + verify, never a shortcut.
    if !reset && mode != EnvelopeMode::Restore && !options.search_admission {
        if let Some(proven) = proven_for(&prepared, &stock_canonical, &live_canonical) {
            let key = proof_key(&device_key, &scalar_key, &proven.request, mode);
            let stored = lock(session_proofs()).get(&key).cloned();
            if let Some(stored) = stored {
                if stored.effective == proven.live && stored.mode == mode {
                    // Re-derive the verdict on the original acceptance basis:
                    // edited vs the pre-LIVE at acceptance, through the
                    // current coherent STOCK bracket. A proof that no
                    // longer passes this mode's verdict never replays.
                    let pre_live_synth: Vec<VfCurvePoint> = stored
                        .pre_norm
                        .iter()
                        .zip(&stock_canonical)
                        .map(|(&(pre_f, pre_v), stock)| VfCurvePoint {
                            voltage_v: stock.voltage_v + pre_v as f64 / 1000.0,
                            freq_mhz: stock.freq_mhz + pre_f as f64,
                        })
                        .collect();
                    let stock_after_synth: Vec<VfCurvePoint> = stock_canonical
                        .iter()
                        .map(|stock| VfCurvePoint {
                            voltage_v: stock.voltage_v + stored.stock_after_shift_mv as f64 / 1000.0,
                            freq_mhz: stock.freq_mhz,
                        })
                        .collect();
                    let replay_outcome = envelope_verdict_mode(
                        &prepared,
                        &stock_canonical,
                        &pre_live_synth,
                        &live_canonical,
                        &stock_after_synth,
                        &stock_after_synth,
                        &range,
                        mode,
                    );
                    if replay_outcome.accept {
                        let mut diagnostic = VfDiagnostic::new(replay_outcome.code);
                        diagnostic.set_points(replay_outcome.points);
                        for flag in replay_outcome.flags {
                            diagnostic.push_flag(flag);
                        }
                        diagnostic.proof_source = "session_replay".to_string();
                        diagnostic.set_verify_reason("session replay");
                        let freq_deltas: Vec<i64> = live_canonical
                            .iter()
                            .zip(&prepared)
                            .map(|(a, b)| mh_i64(a) - mh_i64(b))
                            .collect();
                        let max_abs = freq_deltas.iter().map(|d| d.abs()).max().unwrap_or(0);
                        return json!({"ok": true, "perControl": {"vfCurve": {
                            "ok": true, "readBackEqual": false,
                            "normalized": proven.live != proven.request,
                            "driverAdjusted": false, "silentNoop": false,
                            "activationVerdict": if replay_outcome.code == "VF_ACCEPTED_EXACT" { VF_VERDICT_EXACT } else { VF_VERDICT_SMALL },
                            "frequencyDeltas": freq_deltas,
                            "maxFrequencyDeltaMhz": max_abs,
                            "originDriftMv": 0,
                            "readBackCurve": curve_json(&live_canonical),
                            "vfDiagnostic": diagnostic,
                        }}});
                    }
                }
                lock(session_proofs()).remove(&key);
            }
        }
    }
    let native: Vec<(u32, u32)> = prepared
        .iter()
        .map(|point| {
            (
                (point.voltage_v * 1000.0).round() as u32,
                point.freq_mhz.round() as u32,
            )
        })
        .collect();
    let set_result = backend.write_curve(&native);
    trace["forwardSetter"] = json!({"attempted": true, "status": set_result});
    if set_result != 0 {
        return fail(
            igcl_error_code(set_result).unwrap_or("io-failed"),
            format!("IGCL result 0x{set_result:08x}"),
        );
    }
    let envelope_bracket = options.driver_authoritative && !options.search_admission;
    let stock_before_verify = if envelope_bracket {
        match backend.read_stock() {
            Ok(points) => canonical(&points),
            Err(result) => {
                return restore_previous_curve(
                    backend,
                    &capture,
                    &device_key,
                    None,
                    options,
                    igcl_error_code(result).unwrap_or("readback-unstable"),
                    "STOCK verify read failed before LIVE read-back".to_owned(),
                );
            }
        }
    } else {
        Vec::new()
    };
    let stable = match stable_live_with_retry(backend, options) {
        Ok(value) => value,
        Err(error) => {
            // The applied curve is unknown, so the captured LIVE curve is the
            // only safe state to leave behind.
            let code = error
                .code
                .and_then(igcl_error_code)
                .unwrap_or("readback-unstable");
            return restore_previous_curve(
                backend, &capture, &device_key, None, options, code,
                format!("the curve write succeeded but the LIVE read-back did not stabilize after a retry: {}", error.detail),
            );
        }
    };
    let origin_drift_mv = stable.origin_drift_mv;
    let after = stable.points;
    let stock_after_verify = if envelope_bracket {
        match backend.read_stock() {
            Ok(points) => canonical(&points),
            Err(result) => {
                return restore_previous_curve(
                    backend,
                    &capture,
                    &device_key,
                    Some(&after),
                    options,
                    igcl_error_code(result).unwrap_or("readback-unstable"),
                    "STOCK verify read failed after LIVE read-back".to_owned(),
                );
            }
        }
    } else {
        Vec::new()
    };
    if after.len() != prepared.len() {
        return restore_previous_curve(
            backend,
            &capture,
            &device_key,
            Some(&after),
            options,
            "driver-invalid-readback",
            format!(
                "the driver returned {}-point LIVE output for a {}-point request",
                after.len(),
                prepared.len()
            ),
        );
    }
    if !is_valid_native_vf_curve(Some(&after), &range) {
        return restore_previous_curve(
            backend,
            &capture,
            &device_key,
            Some(&after),
            options,
            "driver-invalid-readback",
            "the driver returned an invalid ordered LIVE curve".to_owned(),
        );
    }
    if voltage_only_shift
        && !voltage_only_readback_accepted(&after, &prepared, mode, options.search_admission)
    {
        return restore_previous_curve(
            backend, &capture, &device_key, Some(&after), options, "driver-invalid-readback",
            "A voltage-only shift returned a read-back outside the acceptance policy's frequency tolerance; the curve was not accepted.".to_owned(),
        );
    }
    let exact = same_vf_curve(Some(&prepared), Some(&after), 0.0, 0.0);
    if exact {
        let mut entry = json!({
            "ok": true, "readBackEqual": true, "normalized": false,
            "activationVerdict": VF_VERDICT_EXACT,
            "frequencyDeltas": vec![0_i64; after.len()],
            "maxFrequencyDeltaMhz": 0,
            "originDriftMv": origin_drift_mv,
            "readBackCurve": curve_json(&after),
        });
        if envelope_bracket {
            let outcome = envelope_verdict_mode(
                &prepared,
                &stock_canonical,
                &live_canonical,
                &after,
                &stock_before_verify,
                &stock_after_verify,
                &range,
                mode,
            );
            let mut diagnostic = VfDiagnostic::new(outcome.code);
            diagnostic.set_points(outcome.points.clone());
            for flag in &outcome.flags {
                diagnostic.push_flag(flag.clone());
            }
            diagnostic.setter_count = 1;
            let bracket_coherent = stock_bracket_coherent(
                &stock_canonical, &stock_before_verify, &stock_after_verify, &range,
            );
            if !bracket_coherent && mode != EnvelopeMode::Restore {
                // An absolute-exact read-back through an incoherent STOCK
                // bracket is never accepted by relabeling it exact: roll
                // back like any other rejected write. (With a coherent
                // bracket, absolute exactness already proves every
                // normalized frequency and relative voltage.) Restore
                // legs (UD1) are the one exception: exact-to-target is
                // the evidence, and the final restoration check gates.
                let cause_code = match outcome.code {
                    "VF_REFUSED_UPWARD" => "readback-upward",
                    "VF_PLATEAU_CLAMPED" | "VF_IGNORED_EDIT" => "driver-invalid-readback",
                    _ => "readback-unstable",
                };
                let mut result = restore_previous_curve(
                    backend, &capture, &device_key, Some(&after), options, cause_code,
                    "the exact read-back did not pass the STOCK-bracket verdict; the profile was not activated.".to_owned(),
                );
                let entry_ref = &mut result["perControl"]["vfCurve"];
                let rollback_attempted =
                    entry_ref["rollback"]["attempted"].as_bool().unwrap_or(false);
                let rollback_reason = entry_ref["rollback"]["message"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                diagnostic.rollback = VfRollbackDiagnostic {
                    attempted: rollback_attempted,
                    setter_count: 1 + usize::from(rollback_attempted),
                    reason: rollback_reason.clone(),
                };
                diagnostic.set_rollback_reason(&rollback_reason);
                diagnostic.set_verify_reason(&outcome.verify_reason.clone());
                entry_ref["vfDiagnostic"] = json!(diagnostic);
                return result;
            }
            diagnostic.code = "VF_ACCEPTED_EXACT".to_string();
            record_proof_acceptance(
                &device_key,
                &scalar_key,
                &prepared,
                &stock_canonical,
                &after,
                &live_canonical,
                stock_after_verify
                    .first()
                    .map(|p| mv_i64(p))
                    .unwrap_or(0)
                    - stock_canonical
                        .first()
                        .map(|p| mv_i64(p))
                        .unwrap_or(0),
                mode,
                reset,
            );
            if latched_reset_pending_clear && verify_stock_recovery(backend, &range) {
                clear_cleanup_latch_and_proofs(&device_key);
            }
            diagnostic.set_verify_reason(&outcome.verify_reason);
            entry["vfDiagnostic"] = json!(diagnostic);
        }
        return json!({"ok": true, "perControl": {"vfCurve": entry}});
    }
    if options.driver_authoritative {
        // A common voltage-origin shift alone cannot prove a point/frequency
        // edit applied: require the LIVE shape (frequencies + relative
        // voltages) to differ. A voltage-only shift is the exception: an
        // absolute uniform voltage change is the requested edit, not a no-op.
        let mut voltage_only_change = false;
        if voltage_only_shift {
            if let Some(shift) = uniform_voltage_shift_mv(&after, &live_canonical) {
                voltage_only_change = shift != 0;
            }
        }
        let envelope_outcome = if !options.search_admission {
            Some(envelope_verdict_mode(
                &prepared,
                &stock_canonical,
                &live_canonical,
                &after,
                &stock_before_verify,
                &stock_after_verify,
                &range,
                mode,
            ))
        } else {
            None
        };
        if shape_key(&after) == shape_key(&live_canonical)
            && !voltage_only_change
            && envelope_outcome
                .as_ref()
                .map(|outcome| !matches!(outcome.code, "VF_PLATEAU_CLAMPED" | "VF_IGNORED_EDIT"))
                .unwrap_or(true)
        {
            return json!({"ok": false, "perControl": {"vfCurve": {
                "ok": false, "errorCode": "driver-noop",
                "message": "IGCL reported success, but no change to LIVE frequencies or relative voltage spacing was observed. Your requested draft was kept unchanged.",
                "readBackEqual": false, "silentNoop": true, "readBackCurve": curve_json(&after),
            }}});
        }
        let frequency =
            classify_vf_frequency(&after, &curve, range.frequency_step_mhz.unwrap_or(10.0));
        if options.search_admission {
            // SEARCH admission judges the resolved TOP, not per-point agreement:
            // the driver re-solves whole curves against its own origin, so a
            // point can move beyond the per-point allowance while the top stays
            // within it. Count/range/monotonicity were checked above.
            let requested_top = curve
                .iter()
                .map(|point| point.freq_mhz)
                .fold(f64::NEG_INFINITY, f64::max);
            let effective_top = after
                .iter()
                .map(|point| point.freq_mhz)
                .fold(f64::NEG_INFINITY, f64::max);
            let top_delta = (effective_top - requested_top).round() as i64;
            if top_delta > VF_SEARCH_ADOPTION_MHZ {
                let mut result = restore_previous_curve(
                    backend, &capture, &device_key, Some(&after), options, "readback-upward",
                    "The driver's resolved top is above the requested top by more than the 50 MHz adoption allowance; the write was not accepted.".to_owned(),
                );
                let entry = &mut result["perControl"]["vfCurve"];
                entry["activationVerdict"] = json!(VF_VERDICT_UPWARD);
                entry["frequencyDeltas"] = json!(frequency.deltas);
                entry["maxFrequencyDeltaMhz"] = json!(frequency.max_abs_mhz);
                entry["topDeltaMhz"] = json!(top_delta);
                return result;
            }
            let large_deviations: Vec<serde_json::Value> = frequency
                .deltas
                .iter()
                .enumerate()
                .filter(|(_, delta)| delta.abs() > VF_SEARCH_ADOPTION_MHZ)
                .map(|(index, delta)| json!({"index": index, "deltaMhz": delta}))
                .collect();
            // Report the direction that was actually observed: a downward or
            // zero-frequency resolve must not be labelled upward.
            let search_verdict = if frequency.max_abs_mhz == 0 {
                VF_VERDICT_EXACT
            } else if top_delta > 0 {
                "adopted-upward"
            } else {
                VF_VERDICT_SMALL
            };
            return json!({"ok": true, "perControl": {"vfCurve": {
                "ok": true, "readBackEqual": false, "normalized": true, "driverAdjusted": true,
                "silentNoop": false, "searchAdmission": true,
                "activationVerdict": search_verdict,
                "frequencyDeltas": frequency.deltas,
                "maxFrequencyDeltaMhz": frequency.max_abs_mhz,
                "topDeltaMhz": top_delta,
                "originDriftMv": origin_drift_mv,
                "largeDeviations": large_deviations,
                "message": if top_delta > 0 {
                    format!("Adopted the driver's re-solved curve (adopted-upward, top +{top_delta} MHz).")
                } else {
                    "Adopted the driver's re-solved curve within the 50 MHz allowance.".to_owned()
                },
                "readBackCurve": curve_json(&after),
            }}});
        }
        let outcome = envelope_outcome.expect("manual path precomputes envelope");
        let mut diagnostic = VfDiagnostic::new(outcome.code);
        diagnostic.set_points(outcome.points.clone());
        for flag in &outcome.flags {
            diagnostic.push_flag(flag.clone());
        }
        diagnostic.setter_count = 1;
        diagnostic.set_verify_reason(&outcome.verify_reason.clone());
        if outcome.accept {
            let shift = uniform_voltage_shift_mv(&after, &prepared);
            let mut entry = serde_json::Map::new();
            entry.insert("ok".into(), json!(true));
            entry.insert("readBackEqual".into(), json!(false));
            entry.insert("normalized".into(), json!(true));
            entry.insert("driverAdjusted".into(), json!(true));
            entry.insert("silentNoop".into(), json!(false));
            entry.insert(
                "activationVerdict".into(),
                json!(if outcome.code == "VF_ACCEPTED_EXACT" {
                    VF_VERDICT_EXACT
                } else {
                    VF_VERDICT_SMALL
                }),
            );
            entry.insert("frequencyDeltas".into(), json!(frequency.deltas));
            entry.insert("maxFrequencyDeltaMhz".into(), json!(frequency.max_abs_mhz));
            entry.insert("originDriftMv".into(), json!(origin_drift_mv));
            if let Some(shift) = shift {
                entry.insert("uniformVoltageShiftMv".into(), json!(shift));
            }
            record_proof_acceptance(
                &device_key,
                &scalar_key,
                &prepared,
                &stock_canonical,
                &after,
                &live_canonical,
                stock_after_verify
                    .first()
                    .map(|p| mv_i64(p))
                    .unwrap_or(0)
                    - stock_canonical
                        .first()
                        .map(|p| mv_i64(p))
                        .unwrap_or(0),
                mode,
                reset,
            );
            if latched_reset_pending_clear && verify_stock_recovery(backend, &range) {
                clear_cleanup_latch_and_proofs(&device_key);
            }
            entry.insert("vfDiagnostic".into(), json!(diagnostic));
            entry.insert("readBackCurve".into(), curve_json(&after));
            entry.insert(
                "message".into(),
                json!("IGCL reported success. The editor now shows the validated LIVE curve returned by the driver, which differs from the requested coordinates."),
            );
            return json!({"ok": true, "perControl": {"vfCurve": Value::Object(entry)}});
        }
        let cause_code = match outcome.code {
            "VF_REFUSED_UPWARD" => "readback-upward",
            "VF_PLATEAU_CLAMPED" | "VF_IGNORED_EDIT" => "driver-invalid-readback",
            _ => "readback-unstable",
        };
        let cause = match outcome.code {
            "VF_REFUSED_UPWARD" => {
                "The driver returned a point above the requested normalized curve; the profile was not activated.".to_owned()
            }
            "VF_PLATEAU_CLAMPED" => {
                "The driver clamped a plateau edit to STOCK; the profile was not activated.".to_owned()
            }
            "VF_IGNORED_EDIT" => {
                "The driver returned an edited point at its previous LIVE value; the profile was not activated.".to_owned()
            }
            _ => "The driver normalized beyond tolerance; the profile was not activated.".to_owned(),
        };
        let mut result = restore_previous_curve(
            backend,
            &capture,
            &device_key,
            Some(&after),
            options,
            cause_code,
            cause,
        );
        let entry = &mut result["perControl"]["vfCurve"];
        let rollback_attempted = entry["rollback"]["attempted"].as_bool().unwrap_or(false);
        diagnostic.rollback = VfRollbackDiagnostic {
            attempted: rollback_attempted,
            setter_count: 1 + usize::from(rollback_attempted),
            reason: entry["rollback"]["message"]
                .as_str()
                .unwrap_or("")
                .to_string(),
        };
        diagnostic.set_rollback_reason(entry["rollback"]["message"].as_str().unwrap_or(""));
        if outcome.code == "VF_REFUSED_UPWARD" {
            entry["activationVerdict"] = json!(VF_VERDICT_UPWARD);
            entry["frequencyDeltas"] = json!(frequency.deltas);
            entry["maxFrequencyDeltaMhz"] = json!(frequency.max_abs_mhz);
        }
        entry["vfDiagnostic"] = json!(diagnostic);
        return result;
    }
    // Non-authoritative devices: a read-back that still shows the captured LIVE
    // curve is a genuine silent no-op (nothing to compensate). A different curve
    // was accepted by the driver, so it must be rolled back.
    if same_vf_curve(Some(&live_canonical), Some(&after), 0.0, 0.0) {
        return json!({"ok": false, "perControl": {"vfCurve": {
            "ok": false, "errorCode": "io-failed",
            "message": "read-back VF curve did not match the requested curve",
            "readBackEqual": false, "silentNoop": true, "readBackCurve": curve_json(&after),
        }}});
    }
    restore_previous_curve(
        backend,
        &capture,
        &device_key,
        Some(&after),
        options,
        "io-failed",
        "read-back VF curve did not match the requested curve".to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::apply_lock;
    use crate::backend::gpu_apply::{apply_scalars, ScalarUnits};
    use crate::backend::gpu_capabilities::{capabilities, current_settings, open_for_device};
    use crate::backend::gpu_units::nearly_equal;
    use crate::backend::igcl_read_only::ReadOnlyIgcl;
    use crate::backend::vf_curve::{same_vf_curve, VfCurvePoint, VfCurveRange};

    const RANGE: &str = r#"{
        "voltageMinV":0.4,"voltageMaxV":1.5,"freqMinMhz":0,"freqMaxMhz":4300,
        "voltageStepV":0.001,"frequencyStepMhz":10,"maxPoints":32
    }"#;

    fn caps() -> Value {
        json!({"vfCurveRange": serde_json::from_str::<Value>(RANGE).unwrap()})
    }
    fn points() -> Value {
        json!([
            {"voltageV":0.8,"freqMhz":2000},
            {"voltageV":1.0,"freqMhz":2500},
            {"voltageV":1.2,"freqMhz":3000}
        ])
    }
    fn native() -> Vec<(u32, u32)> {
        vec![(800, 2000), (1000, 2500), (1200, 3000)]
    }
    fn stock10(origin: u32) -> Vec<(u32, u32)> {
        [1020, 1730, 2090, 2420, 2630, 2830, 2960, 3090, 3210, 3210]
            .iter()
            .enumerate()
            .map(|(index, freq)| (origin + 50 * index as u32, *freq))
            .collect()
    }
    fn curve10(origin: u32, mods: &[(usize, i64, i64)]) -> Value {
        let mut points = stock10(origin);
        for &(index, dmv, dmh) in mods {
            points[index].0 = (i64::from(points[index].0) + dmv) as u32;
            points[index].1 = (i64::from(points[index].1) + dmh) as u32;
        }
        json!({"vfCurve": points
            .iter()
            .map(|(mv, mhz)| json!({"voltageV": *mv as f64 / 1000.0, "freqMhz": *mhz}))
            .collect::<Vec<_>>()})
    }
    fn modified10(origin: u32, mods: &[(usize, i64, i64)]) -> Vec<(u32, u32)> {
        let mut points = stock10(origin);
        for &(index, dmv, dmh) in mods {
            points[index].0 = (i64::from(points[index].0) + dmv) as u32;
            points[index].1 = (i64::from(points[index].1) + dmh) as u32;
        }
        points
    }
    fn opts(authoritative: bool) -> VfVerifyOptions {
        VfVerifyOptions {
            max_attempts: 3,
            quorum: 2,
            poll_ms: 0,
            driver_authoritative: authoritative,
            search_admission: false,
            manual_adaptive_normalization: false,
            manual_strict_normalization: false,
            restore_normalization: false,
        }
    }

    fn adaptive_opts() -> VfVerifyOptions {
        VfVerifyOptions {
            manual_adaptive_normalization: true,
            ..opts(true)
        }
    }

    fn adaptive_curve10(mods: &[(usize, i64, i64)]) -> Value {
        let mut settings = curve10(748, mods);
        settings["vfCurveAdaptiveNormalization"] = json!(true);
        settings
    }

    fn strict_opts() -> VfVerifyOptions {
        VfVerifyOptions {
            manual_strict_normalization: true,
            ..opts(true)
        }
    }

    fn strict_curve10(mods: &[(usize, i64, i64)]) -> Value {
        let mut settings = curve10(748, mods);
        settings["vfCurveStrictNormalization"] = json!(true);
        settings
    }

    fn restore_opts() -> VfVerifyOptions {
        VfVerifyOptions {
            restore_normalization: true,
            ..opts(true)
        }
    }

    fn restore_curve10(mods: &[(usize, i64, i64)]) -> Value {
        let mut settings = curve10(748, mods);
        settings["vfCurveRestoreWrite"] = json!(true);
        settings
    }

    fn search_opts() -> VfVerifyOptions {
        VfVerifyOptions {
            max_attempts: 3,
            quorum: 2,
            poll_ms: 0,
            driver_authoritative: true,
            search_admission: true,
            manual_adaptive_normalization: false,
            manual_strict_normalization: false,
            restore_normalization: false,
        }
    }

    fn shifted(offset_mv: u32) -> Vec<(u32, u32)> {
        native()
            .into_iter()
            .map(|(voltage, frequency)| (voltage + offset_mv, frequency))
            .collect()
    }

    fn changed_freq(delta_mhz: u32) -> Vec<(u32, u32)> {
        native()
            .into_iter()
            .map(|(voltage, frequency)| (voltage, frequency + delta_mhz))
            .collect()
    }

    fn points_plus(delta_mhz: u32) -> Value {
        json!([
            {"voltageV":0.8,"freqMhz":2000 + delta_mhz},
            {"voltageV":1.0,"freqMhz":2500 + delta_mhz},
            {"voltageV":1.2,"freqMhz":3000 + delta_mhz}
        ])
    }

    fn shifted_freq(offset_mv: u32, delta_mhz: u32) -> Vec<(u32, u32)> {
        shifted(offset_mv)
            .into_iter()
            .map(|(voltage, frequency)| (voltage, frequency + delta_mhz))
            .collect()
    }

    #[test]
    fn frequency_stable_origin_drift_is_accepted_and_recorded() {
        let mut backend = Mock {
            after_reads: vec![
                shifted_freq(0, 10),
                shifted_freq(50, 10),
                shifted_freq(30, 10),
            ],
            stock_queue: vec![
                native(),
                native(),
                native(),
                vec![(850, 2000), (1050, 2500), (1250, 3000)],
            ],
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points_plus(10)}),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], true);
        assert_eq!(result["perControl"]["vfCurve"]["originDriftMv"], json!(50));
        assert_eq!(result["perControl"]["vfCurve"]["normalized"], json!(true));
    }

    #[test]
    fn changing_frequencies_are_refused_with_readback_unstable() {
        let mut backend = Mock {
            after_reads: vec![
                shifted_freq(0, 10),
                shifted_freq(50, 20),
                shifted_freq(30, 30),
                shifted_freq(0, 10),
                shifted_freq(50, 20),
                shifted_freq(30, 30),
            ],
            restore_after: Some(native()),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points_plus(10)}),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], false);
        assert_eq!(
            result["perControl"]["vfCurve"]["errorCode"],
            json!("readback-unstable")
        );
        assert_eq!(result["perControl"]["vfCurve"]["rollback"]["ok"], true);
        assert!(result["perControl"]["vfCurve"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("frequencies varied")));
    }

    #[test]
    fn a_transient_quorum_miss_is_retried_once() {
        let mut backend = Mock {
            after_reads: vec![
                shifted_freq(0, 10),
                shifted_freq(50, 20),
                shifted_freq(30, 30),
                shifted_freq(0, 10),
                shifted_freq(10, 10),
                shifted_freq(20, 10),
            ],
            stock_queue: vec![
                native(),
                native(),
                native(),
                vec![(810, 2000), (1010, 2500), (1210, 3000)],
            ],
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points_plus(10)}),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], true);
        assert_eq!(result["perControl"]["vfCurve"]["originDriftMv"], json!(10));
    }

    #[test]
    fn search_admission_accepts_an_upward_resolve_within_the_allowance() {
        let mut backend = Mock {
            live: vec![(800, 1990), (1000, 2490), (1200, 2990)],
            after: Some(vec![(800, 2010), (1000, 2510), (1200, 3010)]),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut backend,
            &search_opts(),
        );
        assert_eq!(result["ok"], true);
        assert_eq!(
            result["perControl"]["vfCurve"]["searchAdmission"],
            json!(true)
        );
        assert_eq!(
            result["perControl"]["vfCurve"]["activationVerdict"],
            json!("adopted-upward")
        );
        assert_eq!(
            result["perControl"]["vfCurve"]["maxFrequencyDeltaMhz"],
            json!(10)
        );
        assert_eq!(
            result["perControl"]["vfCurve"]["frequencyDeltas"][0],
            json!(10)
        );
    }

    #[test]
    fn search_admission_labels_a_downward_resolve_as_small_not_upward() {
        let mut backend = Mock {
            live: vec![(800, 1990), (1000, 2490), (1200, 2990)],
            after: Some(vec![(800, 1990), (1000, 2470), (1200, 2980)]),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut backend,
            &search_opts(),
        );
        assert_eq!(result["ok"], true);
        assert_eq!(
            result["perControl"]["vfCurve"]["searchAdmission"],
            json!(true)
        );
        assert_eq!(result["perControl"]["vfCurve"]["topDeltaMhz"], json!(-20));
        assert_eq!(
            result["perControl"]["vfCurve"]["activationVerdict"],
            json!(VF_VERDICT_SMALL)
        );
    }

    #[test]
    fn search_admission_judges_the_resolved_top_not_per_point_agreement() {
        let mut backend = Mock {
            live: vec![(800, 1990), (1000, 2490), (1200, 2990)],
            after: Some(vec![(810, 2010), (1050, 2560), (1210, 3010)]),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut backend,
            &search_opts(),
        );
        assert_eq!(result["ok"], true);
        assert_eq!(
            result["perControl"]["vfCurve"]["searchAdmission"],
            json!(true)
        );
        assert_eq!(result["perControl"]["vfCurve"]["topDeltaMhz"], json!(10));
        assert_eq!(result["perControl"]["vfCurve"]["driverAdjusted"], json!(true));
        assert_eq!(result["perControl"]["vfCurve"]["maxFrequencyDeltaMhz"], json!(60));
        assert!(result["perControl"]["vfCurve"]["originDriftMv"].is_number());
        assert_eq!(result["perControl"]["vfCurve"]["readBackCurve"], curve_json(&canonical(&[(810, 2010), (1050, 2560), (1210, 3010)])));
        assert_eq!(
            result["perControl"]["vfCurve"]["frequencyDeltas"],
            json!([10, 60, 10])
        );
        assert_eq!(
            result["perControl"]["vfCurve"]["largeDeviations"],
            json!([{"index": 1, "deltaMhz": 60}])
        );
    }

    #[test]
    fn auto_tuning_lift_adopts_a_thirty_mhz_upward_resolve() {
        let mut backend = Mock {
            live: vec![(800, 1990), (1000, 2490), (1200, 2990)],
            after: Some(vec![(810, 2020), (1040, 2530), (1210, 3030)]),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut backend,
            &search_opts(),
        );
        assert_eq!(result["ok"], true);
        assert_eq!(
            result["perControl"]["vfCurve"]["activationVerdict"],
            json!("adopted-upward")
        );
        assert_eq!(result["perControl"]["vfCurve"]["topDeltaMhz"], json!(30));
        assert!(result["perControl"]["vfCurve"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("adopted-upward")));
    }

    #[test]
    fn search_admission_refuses_a_resolved_top_above_the_allowance() {
        let prior = vec![(800, 1990), (1000, 2490), (1200, 2990)];
        let mut backend = Mock {
            live: prior.clone(),
            after: Some(vec![(810, 2010), (1050, 2560), (1210, 3060)]),
            restore_after: Some(prior),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut backend,
            &search_opts(),
        );
        assert_eq!(result["ok"], false);
        assert_eq!(
            result["perControl"]["vfCurve"]["errorCode"],
            json!("readback-upward")
        );
        assert_eq!(result["perControl"]["vfCurve"]["topDeltaMhz"], json!(60));
        assert_eq!(result["perControl"]["vfCurve"]["rollback"]["ok"], true);
    }

    #[test]
    fn search_admission_refuses_a_non_monotone_resolve() {
        let prior = vec![(800, 1990), (1000, 2490), (1200, 2990)];
        let mut backend = Mock {
            live: prior.clone(),
            after: Some(vec![(810, 2010), (1050, 2500), (1210, 2400)]),
            restore_after: Some(prior),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut backend,
            &search_opts(),
        );
        assert_eq!(result["ok"], false);
        assert_eq!(
            result["perControl"]["vfCurve"]["errorCode"],
            json!("driver-invalid-readback")
        );
        assert_eq!(result["perControl"]["vfCurve"]["rollback"]["ok"], true);
    }

    #[test]
    fn search_admission_refuses_an_upward_resolve_beyond_the_allowance() {
        let prior = vec![(800, 1990), (1000, 2490), (1200, 2990)];
        let mut backend = Mock {
            live: prior.clone(),
            after: Some(vec![(800, 2060), (1000, 2600), (1200, 3070)]),
            restore_after: Some(prior),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut backend,
            &search_opts(),
        );
        assert_eq!(result["ok"], false);
        assert_eq!(
            result["perControl"]["vfCurve"]["errorCode"],
            "readback-upward"
        );
        assert_eq!(result["perControl"]["vfCurve"]["rollback"]["ok"], true);
        assert!(result["perControl"]["vfCurve"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("adoption allowance")));
    }

    #[test]
    fn search_admission_accepts_120mhz_downward_resolve_and_top_boundaries() {
        let prior = vec![(800, 1990), (1000, 2490), (1200, 2990)];
        // A legitimate whole-table re-solve: one point resolves -120 MHz
        // below the request while the top stays within the allowance.
        // Manual adaptive limits (delta in [-10, 0]) must never gate Auto.
        let mut backend = Mock {
            live: prior.clone(),
            after: Some(vec![(800, 1990), (1000, 2380), (1200, 2980)]),
            ..Mock::default()
        };
        let result = apply_vf_curve(&json!({"vfCurve": points()}), &caps(), &mut backend, &search_opts());
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(result["perControl"]["vfCurve"]["searchAdmission"], json!(true));
        assert_eq!(result["perControl"]["vfCurve"]["topDeltaMhz"], json!(-20));
        assert_eq!(result["perControl"]["vfCurve"]["activationVerdict"], json!(VF_VERDICT_SMALL));
        assert_eq!(result["perControl"]["vfCurve"]["largeDeviations"], json!([{"index": 1, "deltaMhz": -120}]));

        // A +10 MHz neighbor resolve with an exact top is within allowance.
        let mut backend = Mock {
            live: prior.clone(),
            after: Some(vec![(800, 2010), (1000, 2500), (1200, 3000)]),
            ..Mock::default()
        };
        let result = apply_vf_curve(&json!({"vfCurve": points()}), &caps(), &mut backend, &search_opts());
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(result["perControl"]["vfCurve"]["topDeltaMhz"], json!(0));

        // The +50 MHz top allowance is inclusive.
        let mut backend = Mock {
            live: prior.clone(),
            after: Some(vec![(800, 2050), (1000, 2550), (1200, 3050)]),
            ..Mock::default()
        };
        let result = apply_vf_curve(&json!({"vfCurve": points()}), &caps(), &mut backend, &search_opts());
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(result["perControl"]["vfCurve"]["topDeltaMhz"], json!(50));
        assert_eq!(result["perControl"]["vfCurve"]["activationVerdict"], json!("adopted-upward"));
    }

    #[test]
    fn search_admission_refuses_top_plus51() {
        let prior = vec![(800, 1990), (1000, 2490), (1200, 2990)];
        let mut backend = Mock {
            live: prior.clone(),
            after: Some(vec![(800, 2051), (1000, 2551), (1200, 3051)]),
            restore_after: Some(prior),
            ..Mock::default()
        };
        let result = apply_vf_curve(&json!({"vfCurve": points()}), &caps(), &mut backend, &search_opts());
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(result["perControl"]["vfCurve"]["errorCode"], json!("readback-upward"));
        assert_eq!(result["perControl"]["vfCurve"]["topDeltaMhz"], json!(51));
        assert_eq!(result["perControl"]["vfCurve"]["rollback"]["ok"], true);
    }

    #[test]
    fn mixed_adaptive_and_search_flags_strip_adaptive_in_auto_context() {
        let mixed = json!({
            "vfCurve": points(),
            "vfCurveAdaptiveNormalization": true,
            "vfCurveSearchAdmission": true,
        });
        let mut options = search_opts();
        options.manual_adaptive_normalization = true;
        assert!(!manual_adaptive_enabled(&mixed, &options, false), "manual adaptive must strip in an explicit Auto/search context");
        let prior = vec![(800, 1990), (1000, 2490), (1200, 2990)];
        let mut backend = Mock {
            live: prior.clone(),
            after: Some(vec![(800, 1990), (1000, 2380), (1200, 2980)]),
            ..Mock::default()
        };
        let result = apply_vf_curve(&mixed, &caps(), &mut backend, &options);
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(result["perControl"]["vfCurve"]["searchAdmission"], json!(true), "Auto admission, not manual adaptive, decided");
    }

    #[test]
    fn auto_search_acceptance_creates_no_manual_proof() {
        let _serial = lock_stores();
        clear_cleanup_latch_and_proofs("test-auto-no-proof");
        let caps = caps_with_device_key("test-auto-no-proof");
        let prior = vec![(800, 1990), (1000, 2490), (1200, 2990)];
        let mut backend = Mock {
            live: prior.clone(),
            after: Some(vec![(800, 1990), (1000, 2470), (1200, 2980)]),
            ..Mock::default()
        };
        let settings = json!({"vfCurve": points()});
        let searched = apply_vf_curve(&settings, &caps, &mut backend, &search_opts());
        assert_eq!(searched["ok"], true, "{searched}");
        assert_eq!(backend.writes.len(), 1);
        // A manual strict apply of the same request must NOT replay any
        // Auto acceptance: it writes again and is rejected as a no-op
        // against the already-resolved LIVE curve, never proof-accepted.
        let manual = apply_vf_curve(&settings, &caps, &mut backend, &opts(true));
        assert!(backend.writes.len() > 1, "manual apply must call the setter, not replay Auto: {manual}");
        assert_ne!(manual["perControl"]["vfCurve"]["vfDiagnostic"]["proofSource"], json!("session_replay"));
    }
    fn activation_profile(auto: bool) -> Value {
        json!({
            "name": if auto { "Auto OC VFCurve" } else { "Manual profile" },
            "settings": {
                "vfCurve": curve_json(&canonical(&native())),
                "vfCurveAutoTuned": auto,
            },
        })
    }

    fn activation_live(top_delta: i64) -> Value {
        let shifted: Vec<(u32, u32)> = native()
            .into_iter()
            .map(|(voltage, frequency)| (voltage, (frequency as i64 + top_delta) as u32))
            .collect();
        json!({"vfCurve": curve_json(&canonical(&shifted))})
    }

    #[test]
    fn an_auto_tuned_activation_adopts_a_within_allowance_upward_resolve() {
        let profile = activation_profile(true);
        let live = activation_live(20);
        assert!(vf_profile_activation_gate_with_adoption(&profile, &live, 10.0, true).is_none());
        let adoption = vf_profile_activation_adoption(&profile, &live, 10.0).unwrap();
        assert_eq!(adoption["status"], json!("adopted-upward"));
        assert_eq!(adoption["driftMhz"], json!(20));
        assert_eq!(adoption["committed"], json!(true));
        assert!(adoption["message"]
            .as_str()
            .is_some_and(|text| text.contains("adopted-upward")));
    }

    #[test]
    fn a_manual_activation_keeps_the_strict_upward_policy() {
        let profile = activation_profile(false);
        let live = activation_live(20);
        let gate = vf_profile_activation_gate_with_adoption(&profile, &live, 10.0, false).unwrap();
        assert_eq!(gate["committed"], json!(false));
        assert_eq!(gate["status"], json!(VF_VERDICT_UPWARD));
    }

    #[test]
    fn an_auto_tuned_activation_refuses_drift_beyond_the_allowance() {
        let profile = activation_profile(true);
        let live = activation_live(60);
        let gate = vf_profile_activation_gate_with_adoption(&profile, &live, 10.0, true).unwrap();
        assert_eq!(gate["committed"], json!(false));
        assert_eq!(gate["status"], json!(VF_VERDICT_UPWARD));
        assert!(gate["message"]
            .as_str()
            .is_some_and(|text| text.contains("more than 50 MHz")));
    }

    #[test]
    fn an_auto_tuned_activation_refuses_a_non_monotone_or_count_changed_live_curve() {
        let profile = activation_profile(true);
        let non_monotone = json!({"vfCurve": curve_json(&canonical(&[
            (800, 2020), (1000, 2520), (1200, 2400),
        ]))});
        assert_eq!(
            vf_profile_activation_gate_with_adoption(&profile, &non_monotone, 10.0, true).unwrap()
                ["committed"],
            json!(false)
        );
        let changed_count =
            json!({"vfCurve": curve_json(&canonical(&[(800, 2020), (1000, 2520)]))});
        assert_eq!(
            vf_profile_activation_gate_with_adoption(&profile, &changed_count, 10.0, true).unwrap()
                ["committed"],
            json!(false)
        );
    }

    #[test]
    fn search_admission_still_refuses_a_non_monotone_readback() {
        let mut backend = Mock {
            live: vec![(800, 1990), (1000, 2490), (1200, 2990)],
            after: Some(vec![(800, 2050), (1000, 2500), (1200, 2450)]),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut backend,
            &search_opts(),
        );
        assert_eq!(result["ok"], false);
    }

    struct Mock {
        stock: Vec<(u32, u32)>,
        live: Vec<(u32, u32)>,
        after: Option<Vec<(u32, u32)>>,
        after_reads: Vec<Vec<(u32, u32)>>,
        offsets: (f64, f64),
        set_result: u32,
        second_write_result: u32,
        restore_after: Option<Vec<(u32, u32)>>,
        writes: Vec<Vec<(u32, u32)>>,
        written: bool,
        stock_queue: Vec<Vec<(u32, u32)>>,
    }

    impl Default for Mock {
        fn default() -> Self {
            Self {
                stock: native(),
                live: native(),
                after: None,
                after_reads: Vec::new(),
                offsets: (0.0, 0.0),
                set_result: 0,
                second_write_result: 0,
                restore_after: None,
                writes: Vec::new(),
                written: false,
                stock_queue: Vec::new(),
            }
        }
    }

    impl VfBackend for Mock {
        fn read_stock(&mut self) -> Result<Vec<(u32, u32)>, u32> {
            if self.stock_queue.is_empty() {
                Ok(self.stock.clone())
            } else {
                Ok(self.stock_queue.remove(0))
            }
        }
        fn read_live(&mut self) -> Result<Vec<(u32, u32)>, u32> {
            // The second write is the compensation write; when a test models a
            // driver that actually accepts it, every later read sees it.
            if self.writes.len() >= 2 {
                if let Some(points) = &self.restore_after {
                    return Ok(points.clone());
                }
            }
            if self.written && !self.after_reads.is_empty() {
                return Ok(self.after_reads.remove(0));
            }
            Ok(if self.written {
                self.after.clone().unwrap_or_else(|| self.live.clone())
            } else {
                self.live.clone()
            })
        }
        fn write_curve(&mut self, points: &[(u32, u32)]) -> u32 {
            let result = if self.writes.is_empty() {
                self.set_result
            } else {
                self.second_write_result
            };
            self.written = true;
            self.writes.push(points.to_vec());
            if result == 0 && self.after.is_none() {
                self.after = Some(points.to_vec());
            }
            result
        }
        fn read_offsets(&mut self) -> Result<(f64, f64), u32> {
            Ok(self.offsets)
        }
    }

    #[test]
    fn legacy_curve_plus_offsets_is_bracketed_zero_curve_offsets() {
        let settings = json!({
            "vfCurve": points(),
            "gpuFreqOffsetMhz": 150.0,
            "gpuVoltOffsetV": 0.030,
        });
        let mut backend = Mock {
            live: vec![(750, 1900), (950, 2400), (1150, 2900)],
            ..Mock::default()
        };
        let mut calls = Vec::new();
        let mut apply_offsets = |frequency: f64, voltage: f64| {
            calls.push((frequency, voltage));
            json!({"ok": true, "perControl": {
                "gpuFreqOffsetMhz": {"ok": true, "readBackEqual": true},
                "gpuVoltOffsetV": {"ok": true, "readBackEqual": true},
            }})
        };
        let result = apply_vf_curve_with_offsets(
            &settings,
            &caps(),
            &mut backend,
            &mut apply_offsets,
            &opts(false),
        );
        assert_eq!(result["ok"], true);
        assert_eq!(calls, vec![(0.0, 0.0), (150.0, 0.030)]);
        assert_eq!(
            backend.writes.len(),
            1,
            "the curve write happens between the two offset writes"
        );
    }

    #[test]
    fn legacy_bracket_writes_nothing_when_the_zero_offset_step_fails() {
        let settings = json!({
            "vfCurve": points(),
            "gpuFreqOffsetMhz": 150.0,
            "gpuVoltOffsetV": 0.030,
        });
        let mut backend = Mock {
            live: vec![(750, 1900), (950, 2400), (1150, 2900)],
            ..Mock::default()
        };
        let mut apply_offsets = |_frequency: f64, _voltage: f64| {
            json!({"ok": false, "perControl": {
                "gpuFreqOffsetMhz": {"ok": false, "errorCode": "io-failed"},
                "gpuVoltOffsetV": {"ok": false, "errorCode": "io-failed"},
            }})
        };
        let result = apply_vf_curve_with_offsets(
            &settings,
            &caps(),
            &mut backend,
            &mut apply_offsets,
            &opts(false),
        );
        assert_eq!(result["ok"], false);
        assert!(
            backend.writes.is_empty(),
            "a failed bracket must not write the curve"
        );
    }

    #[test]
    fn legacy_curve_failure_restores_the_original_offsets() {
        let settings = json!({
            "vfCurve": points(),
            "gpuFreqOffsetMhz": 150.0,
            "gpuVoltOffsetV": 0.030,
        });
        let mut backend = Mock {
            live: vec![(750, 1900), (950, 2400), (1150, 2900)],
            offsets: (120.0, 0.045),
            set_result: 0x4400_0004,
            ..Mock::default()
        };
        let mut calls = Vec::new();
        let mut apply_offsets = |frequency: f64, voltage: f64| {
            calls.push((frequency, voltage));
            json!({"ok": true, "perControl": {
                "gpuFreqOffsetMhz": {"ok": true, "readBackEqual": true},
                "gpuVoltOffsetV": {"ok": true, "readBackEqual": true},
            }})
        };
        let result = apply_vf_curve_with_offsets(
            &settings,
            &caps(),
            &mut backend,
            &mut apply_offsets,
            &opts(false),
        );
        assert_eq!(result["ok"], false);
        assert_eq!(
            calls,
            vec![(0.0, 0.0), (120.0, 0.045)],
            "a failed curve restores the ORIGINAL offsets, never the requested ones"
        );
    }

    #[test]
    fn one_mv_core_offset_is_active_but_sub_mv_noise_is_not() {
        for (offsets, accepted) in [
            ((0.0, 0.0), true),
            ((0.0, 0.0005), true),
            ((0.0, 0.001), false),
            ((1.0, 0.0), false),
        ] {
            let mut backend = Mock {
                offsets,
                ..Mock::default()
            };
            let result = apply_vf_curve(
                &json!({"vfCurve": points()}),
                &caps(),
                &mut backend,
                &opts(false),
            );
            assert_eq!(
                result["ok"], accepted,
                "offsets {offsets:?} must be {}: {result}",
                if accepted { "sub-grid noise" } else { "active" }
            );
            if !accepted {
                assert!(backend.writes.is_empty(), "{offsets:?}");
                assert_eq!(
                    result["perControl"]["vfCurve"]["errorCode"],
                    "dependency-failed",
                    "{offsets:?}"
                );
            }
        }
    }

    #[test]
    fn legacy_bracket_fails_closed_when_the_offset_restore_does_not_verify() {
        let settings = json!({
            "vfCurve": points(),
            "gpuFreqOffsetMhz": 150.0,
            "gpuVoltOffsetV": 0.030,
        });
        let mut backend = Mock {
            live: vec![(750, 1900), (950, 2400), (1150, 2900)],
            ..Mock::default()
        };
        let mut call = 0;
        let mut apply_offsets = |_frequency: f64, _voltage: f64| {
            call += 1;
            let ok = call == 1;
            json!({"ok": ok, "perControl": {
                "gpuFreqOffsetMhz": {"ok": ok, "readBackEqual": ok},
                "gpuVoltOffsetV": {"ok": ok, "readBackEqual": ok},
            }})
        };
        let result = apply_vf_curve_with_offsets(
            &settings,
            &caps(),
            &mut backend,
            &mut apply_offsets,
            &opts(false),
        );
        assert_eq!(result["ok"], false);
        let entry = &result["perControl"]["vfCurve"];
        assert_eq!(entry["ok"], false);
        assert_eq!(entry["errorCode"], "cleanup-pending");
        assert_eq!(entry["stateMayHaveChanged"], true);
        assert_eq!(entry["residualState"]["vfCurve"], "applied");
        assert_eq!(entry["residualState"]["coreOffsets"], "unverified");
        assert_eq!(entry["applyTrace"]["forwardSetter"]["status"], 0);
        assert_eq!(entry["applyTrace"]["attempts"][0]["verdict"], "pass");
        assert_eq!(
            backend.writes.len(),
            1,
            "the curve write is reported, but the profile is not committed"
        );
    }

    #[test]
    fn panther_lake_vf_writes_are_held_without_backend_writes() {
        let mut ptl = caps();
        ptl["pciDeviceId"] = json!("0x0000b080");
        ptl["deviceName"] = json!("Intel(R) Arc(TM) B390 Graphics");
        assert!(!is_battlemage(&ptl), "PTL PCI wins over the B390 name");
        let mut backend = Mock::default();
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &ptl,
            &mut backend,
            &opts(true),
        );
        assert_eq!(
            result["perControl"]["vfCurve"]["errorCode"], "unsupported",
            "{result}"
        );
        assert!(
            result["perControl"]["vfCurve"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("not yet validated for Panther Lake"),
            "{result}",
        );
        assert!(
            backend.writes.is_empty(),
            "no VF write may run for Panther Lake"
        );

        let mut offsets_called = false;
        let mut apply_offsets = |_: f64, _: f64| {
            offsets_called = true;
            json!({"ok": true, "perControl": {}})
        };
        let bracket = apply_vf_curve_with_offsets(
            &json!({"vfCurve": points()}),
            &ptl,
            &mut backend,
            &mut apply_offsets,
            &opts(true),
        );
        assert_eq!(
            bracket["perControl"]["vfCurve"]["errorCode"], "unsupported",
            "{bracket}"
        );
        assert!(
            !offsets_called,
            "the offset bracket must not run for Panther Lake"
        );
        assert!(backend.writes.is_empty());
    }

    #[test]
    fn writes_and_verifies_an_ordered_curve() {
        let mut backend = Mock {
            live: vec![(750, 1900), (950, 2400), (1150, 2900)],
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut backend,
            &opts(false),
        );
        assert_eq!(result["ok"], true);
        assert_eq!(result["perControl"]["vfCurve"]["readBackEqual"], true);
        assert_eq!(backend.writes, vec![native()]);
    }

    #[test]
    fn already_active_curve_is_a_verified_noop() {
        let mut backend = Mock::default();
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut backend,
            &opts(false),
        );
        assert_eq!(result["ok"], true);
        assert!(backend.writes.is_empty());
    }

    #[test]
    fn profile_rebase_then_apply_reports_a_driver_normalized_lower_curve() {
        use crate::backend::vf_curve::rebase_vf_curve_to_reference;
        let range: VfCurveRange = serde_json::from_value(caps()["vfCurveRange"].clone()).unwrap();
        let reference = vec![
            VfCurvePoint {
                voltage_v: 0.8,
                freq_mhz: 2000.0,
            },
            VfCurvePoint {
                voltage_v: 1.0,
                freq_mhz: 2500.0,
            },
            VfCurvePoint {
                voltage_v: 1.2,
                freq_mhz: 3000.0,
            },
        ];
        let requested = vec![
            VfCurvePoint {
                voltage_v: 0.8,
                freq_mhz: 2010.0,
            },
            VfCurvePoint {
                voltage_v: 1.0,
                freq_mhz: 2500.0,
            },
            VfCurvePoint {
                voltage_v: 1.2,
                freq_mhz: 3000.0,
            },
        ];
        let fresh_stock = vec![
            VfCurvePoint {
                voltage_v: 0.805,
                freq_mhz: 2000.0,
            },
            VfCurvePoint {
                voltage_v: 1.005,
                freq_mhz: 2500.0,
            },
            VfCurvePoint {
                voltage_v: 1.205,
                freq_mhz: 3000.0,
            },
        ];
        let rebased = rebase_vf_curve_to_reference(&requested, &reference, &fresh_stock, &range)
            .expect("the documented origin drift must rebase");
        let driver_lower = vec![
            VfCurvePoint {
                voltage_v: 0.805,
                freq_mhz: 1950.0,
            },
            VfCurvePoint {
                voltage_v: 1.005,
                freq_mhz: 2450.0,
            },
            VfCurvePoint {
                voltage_v: 1.205,
                freq_mhz: 2950.0,
            },
        ];
        let legacy = |points: &[VfCurvePoint]| {
            points
                .iter()
                .map(|point| {
                    (
                        (point.voltage_v * 1000.0).round() as u32,
                        point.freq_mhz.round() as u32,
                    )
                })
                .collect::<Vec<_>>()
        };
        let mut backend = Mock {
            stock: legacy(&fresh_stock),
            live: legacy(&fresh_stock),
            after: Some(legacy(&driver_lower)),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": super::curve_json(&rebased)}),
            &caps(),
            &mut backend,
            &opts(true),
        );
        eprintln!(
            "requested={} reference={} fresh={} rebased={} written={} read_back={}",
            super::curve_json(&requested),
            super::curve_json(&reference),
            super::curve_json(&fresh_stock),
            super::curve_json(&rebased),
            json!(backend.writes),
            result["perControl"]["vfCurve"]["readBackCurve"]
        );
        assert_eq!(backend.writes, vec![legacy(&rebased), legacy(&fresh_stock)]);
        assert_eq!(result["ok"], false);
        assert_eq!(
            result["perControl"]["vfCurve"]["errorCode"],
            "cleanup-pending"
        );
        assert_eq!(
            result["perControl"]["vfCurve"]["vfDiagnostic"]["code"],
            "VF_RESIDUAL_EXCEEDS_TOLERANCE"
        );
    }

    #[test]
    fn a_small_normalization_with_an_ignored_point_is_refused() {
        let mut backend = Mock {
            live: vec![(800, 1990), (1000, 2490), (1200, 2990)],
            after: Some(vec![(800, 1990), (1000, 2500), (1200, 3000)]),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(backend.writes.len(), 2);
    }

    #[test]
    fn an_upward_normalization_is_refused() {
        let prior = vec![(800, 1990), (1000, 2490), (1200, 2990)];
        let mut backend = Mock {
            live: prior.clone(),
            after: Some(vec![(800, 2010), (1000, 2500), (1200, 3000)]),
            restore_after: Some(prior),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], false);
        assert_eq!(
            result["perControl"]["vfCurve"]["errorCode"],
            "readback-upward"
        );
        assert_eq!(
            result["perControl"]["vfCurve"]["activationVerdict"],
            "refused-upward"
        );
        assert_eq!(result["perControl"]["vfCurve"]["rollback"]["ok"], true);
        assert_eq!(
            result["perControl"]["vfCurve"]["frequencyDeltas"][0],
            json!(10)
        );
    }

    #[test]
    fn baseline_rebases_against_fresh_live_and_rejects_changed_shape() {
        let requested = json!([
            {"voltageV":0.8,"freqMhz":2010}, {"voltageV":1.0,"freqMhz":2500}, {"voltageV":1.2,"freqMhz":3000}
        ]);
        let settings = json!({"vfCurve":requested,"vfCurveBaseline":points()});
        let mut shifted = Mock {
            live: vec![(805, 2000), (1005, 2500), (1205, 3000)],
            ..Mock::default()
        };
        assert_eq!(
            apply_vf_curve(&settings, &caps(), &mut shifted, &opts(false))["ok"],
            true
        );
        assert_eq!(
            shifted.writes,
            vec![vec![(805, 2010), (1005, 2500), (1205, 3000)]]
        );
        let mut changed = Mock {
            live: vec![(805, 2000), (1005, 2490), (1205, 3000)],
            ..Mock::default()
        };
        assert_eq!(
            apply_vf_curve(&settings, &caps(), &mut changed, &opts(false))["perControl"]["vfCurve"]
                ["errorCode"],
            "readback-unstable"
        );
        assert!(changed.writes.is_empty());
    }

    #[test]
    fn a_voltage_only_shift_is_not_mistaken_for_a_driver_noop() {
        let _serial = lock_stores();
        clear_cleanup_latch_and_proofs("test-voltage-a");
        let reference = vec![
            VfCurvePoint {
                voltage_v: 0.8,
                freq_mhz: 2000.0,
            },
            VfCurvePoint {
                voltage_v: 1.0,
                freq_mhz: 2500.0,
            },
            VfCurvePoint {
                voltage_v: 1.2,
                freq_mhz: 3000.0,
            },
        ];
        let shifted = reference
            .iter()
            .map(|point| VfCurvePoint {
                voltage_v: point.voltage_v + 0.03,
                ..*point
            })
            .collect::<Vec<_>>();
        let settings = json!({
            "vfCurve": super::curve_json(&shifted),
            "vfCurveBaseline": super::curve_json(&reference),
        });
        let mut backend = Mock {
            live: vec![(800, 2000), (1000, 2500), (1200, 3000)],
            after: Some(vec![(835, 2000), (1035, 2500), (1235, 3000)]),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &settings,
            &caps_with_device_key("test-voltage-a"),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], false);
        assert_eq!(
            result["perControl"]["vfCurve"]["vfDiagnostic"]["code"],
            "VF_RESIDUAL_EXCEEDS_TOLERANCE"
        );
        assert_eq!(backend.writes.len(), 2);
    }

    #[test]
    fn a_voltage_only_shift_rejects_a_frequency_changing_readback() {
        let _serial = lock_stores();
        clear_cleanup_latch_and_proofs("test-voltage-b");
        let reference = vec![
            VfCurvePoint {
                voltage_v: 0.8,
                freq_mhz: 2000.0,
            },
            VfCurvePoint {
                voltage_v: 1.0,
                freq_mhz: 2500.0,
            },
            VfCurvePoint {
                voltage_v: 1.2,
                freq_mhz: 3000.0,
            },
        ];
        let shifted = reference
            .iter()
            .map(|point| VfCurvePoint {
                voltage_v: point.voltage_v + 0.03,
                ..*point
            })
            .collect::<Vec<_>>();
        let settings = json!({
            "vfCurve": super::curve_json(&shifted),
            "vfCurveBaseline": super::curve_json(&reference),
        });
        let prior = vec![(800, 2000), (1000, 2500), (1200, 3000)];
        let mut backend = Mock {
            live: prior.clone(),
            after: Some(vec![(830, 2000), (1030, 2400), (1230, 2900)]),
            restore_after: Some(prior),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &settings,
            &caps_with_device_key("test-voltage-b"),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], false);
        assert_eq!(
            result["perControl"]["vfCurve"]["errorCode"],
            "driver-invalid-readback"
        );
        assert_eq!(result["perControl"]["vfCurve"]["rollback"]["ok"], true);
        assert_eq!(
            backend.writes.len(),
            2,
            "the bad read-back was not accepted and the previous curve was restored"
        );
    }

    #[test]
    fn flyin_winner_at_a_shifted_origin_is_already_live_and_not_written() {
        // The Auto Tuning fly-in sends the validated winner (a driver read-back
        // captured at the run's voltage origin) with the CURRENT LIVE curve as
        // its baseline. LIVE has since re-solved its common origin, so the
        // winner is the same relative curve at another origin: it is already
        // live and must not be re-written at the stale absolute coordinates,
        // which would displace the whole curve by the origin drift.
        let live = shifted(70);
        let settings = json!({
            "vfCurve": points(),
            "vfCurveBaseline": super::curve_json(&canonical(&live)),
        });
        let mut backend = Mock {
            live: live.clone(),
            ..Mock::default()
        };
        let result = apply_vf_curve(&settings, &caps(), &mut backend, &search_opts());
        assert_eq!(result["ok"], true, "{result}");
        assert!(
            backend.writes.is_empty(),
            "an already-live winner must not be written: {:?}",
            backend.writes
        );
        assert_eq!(
            result["perControl"]["vfCurve"]["readBackCurve"],
            super::curve_json(&canonical(&live))
        );
    }

    #[test]
    fn a_voltage_only_shift_tolerates_the_documented_frequency_resolve() {
        // The driver re-solves the frequency table after a voltage-only write.
        // A 5 MHz / 1 mV read-back is inside the bounded envelope (10 MHz /
        // 1 mV), so it must not be rejected solely by exact shape equality.
        let _serial = lock_stores();
        clear_cleanup_latch_and_proofs("test-voltage-resolve");
        let reference = native();
        let undervolt: Vec<(u32, u32)> = reference
            .iter()
            .map(|&(voltage, frequency)| (voltage - 30, frequency))
            .collect();
        let settings = json!({
            "vfCurve": super::curve_json(&canonical(&undervolt)),
            "vfCurveBaseline": super::curve_json(&canonical(&reference)),
        });
        let resolved: Vec<(u32, u32)> = undervolt
            .iter()
            .map(|&(voltage, frequency)| (voltage - 1, frequency + 5))
            .collect();
        let mut backend = Mock {
            live: reference,
            after: Some(resolved),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &settings,
            &caps_with_device_key("test-voltage-resolve"),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(backend.writes.len(), 1, "the voltage-only edit was written once");
    }

    #[test]
    fn search_admission_judges_a_voltage_only_resolve_by_the_top_allowance() {
        // A voltage-only request whose origin is beyond the already-live
        // tolerance is a real write. Its read-back is judged by the search
        // top allowance: a downward frequency re-solve is the driver's own
        // solution and must not be re-labelled as a divergent curve.
        let reference = native();
        let requested: Vec<(u32, u32)> = reference
            .iter()
            .map(|&(voltage, frequency)| (voltage + 200, frequency))
            .collect();
        let settings = json!({
            "vfCurve": super::curve_json(&canonical(&requested)),
            "vfCurveBaseline": super::curve_json(&canonical(&reference)),
        });
        let resolved: Vec<(u32, u32)> = requested
            .iter()
            .map(|&(voltage, frequency)| (voltage, frequency - 120))
            .collect();
        let mut backend = Mock {
            live: reference.clone(),
            after: Some(resolved),
            restore_after: Some(reference),
            ..Mock::default()
        };
        let result = apply_vf_curve(&settings, &caps(), &mut backend, &search_opts());
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(
            result["perControl"]["vfCurve"]["searchAdmission"],
            json!(true)
        );
        assert_eq!(result["perControl"]["vfCurve"]["topDeltaMhz"], json!(-120));
    }

    #[test]
    fn reset_uses_fresh_stock_and_skips_equivalent_shifted_live() {
        let battlemage = json!({"deviceName":"Arc B580","vfCurveRange":serde_json::from_str::<Value>(RANGE).unwrap()});
        let settings = json!({"vfCurve":points(),"vfCurveResetToDefault":true});
        let mut backend = Mock {
            stock: vec![(810, 2000), (1010, 2500), (1210, 3000)],
            live: vec![(800, 1900), (1000, 2400), (1200, 2900)],
            ..Mock::default()
        };
        assert_eq!(
            apply_vf_curve(&settings, &battlemage, &mut backend, &opts(false))["ok"],
            true
        );
        assert_eq!(
            backend.writes,
            vec![vec![(810, 2000), (1010, 2500), (1210, 3000)]]
        );
        let mut same = Mock {
            live: vec![(805, 2000), (1005, 2500), (1205, 3000)],
            ..Mock::default()
        };
        assert_eq!(
            apply_vf_curve(&settings, &battlemage, &mut same, &opts(false))["ok"],
            true
        );
        assert!(same.writes.is_empty());
    }

    #[test]
    fn rejects_unordered_out_of_range_and_point_count_changes_before_writes() {
        let mut backend = Mock::default();
        let unordered =
            json!({"vfCurve":[{"voltageV":1.0,"freqMhz":2000},{"voltageV":0.9,"freqMhz":2500}]});
        assert_eq!(
            apply_vf_curve(&unordered, &caps(), &mut backend, &opts(false))["perControl"]
                ["vfCurve"]["errorCode"],
            "out-of-range"
        );
        let out_of_range =
            json!({"vfCurve":[{"voltageV":0.8,"freqMhz":2000},{"voltageV":1.6,"freqMhz":2500}]});
        assert_eq!(
            apply_vf_curve(&out_of_range, &caps(), &mut backend, &opts(false))["perControl"]
                ["vfCurve"]["errorCode"],
            "out-of-range"
        );
        let mut wrong_count = Mock {
            stock: vec![(800, 2000), (900, 2200), (1000, 2400), (1100, 2600)],
            ..Mock::default()
        };
        assert_eq!(
            apply_vf_curve(
                &json!({"vfCurve": points()}),
                &caps(),
                &mut wrong_count,
                &opts(false)
            )["perControl"]["vfCurve"]["errorCode"],
            "out-of-range"
        );
        assert!(backend.writes.is_empty());
    }

    #[test]
    fn active_offsets_and_write_refusals_are_honest() {
        let mut active = Mock {
            offsets: (10.0, 0.0),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut active,
            &opts(false),
        );
        assert_eq!(
            result["perControl"]["vfCurve"]["errorCode"],
            "dependency-failed"
        );
        assert!(active.writes.is_empty());
        let mut refused = Mock {
            set_result: 0x4400_0004,
            live: vec![(750, 1900), (950, 2400), (1150, 2900)],
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut refused,
            &opts(false),
        );
        assert_eq!(result["perControl"]["vfCurve"]["errorCode"], "out-of-range");
        assert_eq!(refused.writes.len(), 1);
    }

    type Grid = Vec<(u32, u32)>;

    // One phase per write count: capture, rejected apply, compensation.
    struct Script {
        stock: [Grid; 3],
        live: [Grid; 3],
        /// Injected read faults as (write phase, kind 0=stock 1=live 2=offsets, read number).
        faults: Vec<(usize, usize, usize)>,
        /// Injected read ERRORS as (write phase, kind 0=stock 1=live, read number).
        read_errors: Vec<(usize, usize, usize)>,
        point_faults: Vec<(usize, usize, usize, i64)>,
        truncate_reads: Vec<(usize, usize)>,
        binding_valid: bool,
        offset_values: Vec<(usize, usize, f64, f64)>,
        /// Voltage origin shift a faulted curve read reports, in mV.
        voltage_drift: i64,
        /// Frequency shift a faulted curve read reports, in MHz.
        frequency_drift: i64,
        /// Voltage a faulted offsets read reports.
        offsets_drift: f64,
        reads: [[usize; 3]; 3],
        writes: Vec<Grid>,
        forward_status: u32,
        restore_status: u32,
    }

    fn b580(origin: u32, live: bool) -> Grid {
        let frequencies = if live {
            [1020, 1170, 1200, 1840, 2280, 2590, 2830, 3000, 3140, 3250]
        } else {
            [1020, 1730, 2090, 2420, 2630, 2830, 2960, 3090, 3210, 3210]
        };
        frequencies
            .into_iter()
            .enumerate()
            .map(|(i, f)| (origin + 50 * i as u32, f))
            .collect()
    }

    impl Script {
        fn new(a: u32, b: u32, c: u32) -> Self {
            let mut rejected = b580(b, false);
            rejected[1].1 += 10;
            Self {
                stock: [a, b, c].map(|v| b580(v, false)),
                live: [b580(a, true), rejected, b580(c, true)],
                faults: Vec::new(),
                read_errors: Vec::new(),
                point_faults: Vec::new(),
                truncate_reads: Vec::new(),
                binding_valid: true,
                offset_values: Vec::new(),
                voltage_drift: 1,
                frequency_drift: 0,
                offsets_drift: 0.0005,
                reads: [[0; 3]; 3],
                writes: vec![],
                forward_status: 0,
                restore_status: 0,
            }
        }

        fn faulted(&mut self, kind: usize) -> bool {
            let phase = self.writes.len();
            self.reads[phase][kind] += 1;
            assert!(self.reads[phase][kind] <= 6);
            self.faults.contains(&(phase, kind, self.reads[phase][kind]))
        }

        fn reject(&mut self) -> Value {
            let settings = json!({"vfCurve":curve_json(&canonical(&b580(670,false)))});
            let r = apply_vf_curve(&settings, &caps(), self, &opts(true));
            assert_eq!(r["ok"], false, "{r}");
            r["perControl"]["vfCurve"].clone()
        }

        fn pending(&mut self, attempted: bool) {
            let e = self.reject();
            assert_eq!(e["errorCode"], "cleanup-pending", "{e}");
            assert_eq!(e["rollback"]["attempted"], attempted);
            assert_eq!(e["cleanupPending"], true);
            assert_eq!(e["stateMayHaveChanged"], true);
            assert_eq!(self.writes.len(), 1 + attempted as usize);
            if !attempted {
                assert!(e["rollback"]["setResult"].is_null());
                assert_eq!(e["residualCurve"], e["rejectedCurve"]);
            }
        }

        fn restored(&mut self) {
            let e = self.reject();
            assert_eq!(e["restored"], true, "{e}");
            assert_eq!(e["cleanupPending"], false, "{e}");
            assert_ne!(e["errorCode"], "cleanup-pending", "{e}");
        }
    }

    impl VfBackend for Script {
        fn retry_binding_valid(&mut self) -> bool { self.binding_valid }
        fn read_stock(&mut self) -> Result<Grid, u32> {
            let phase = self.writes.len();
            let drifted = self.faulted(0);
            if self.read_errors.contains(&(phase, 0, self.reads[phase][0])) {
                return Err(79);
            }
            let mut grid = self.stock[phase].clone();
            if drifted {
                for point in &mut grid {
                    point.0 = (i64::from(point.0) + self.voltage_drift) as u32;
                    point.1 = (i64::from(point.1) + self.frequency_drift) as u32;
                }
            }
            if phase == 0 {
                for &(_, _, index, delta) in self.point_faults.iter().filter(|(kind, read, _, _)| *kind == 0 && *read == self.reads[phase][0]) {
                    grid[index].0 = (i64::from(grid[index].0) + delta) as u32;
                }
                if self.truncate_reads.contains(&(0, self.reads[phase][0])) { grid.pop(); }
            }
            if grid.is_empty() {
                Err(77)
            } else {
                Ok(grid)
            }
        }
        fn read_live(&mut self) -> Result<Grid, u32> {
            let phase = self.writes.len();
            let drifted = self.faulted(1);
            if self.read_errors.contains(&(phase, 1, self.reads[phase][1])) {
                return Err(78);
            }
            let mut grid = self.live[phase].clone();
            if drifted {
                for point in &mut grid {
                    point.0 = (i64::from(point.0) + self.voltage_drift) as u32;
                    point.1 = (i64::from(point.1) + self.frequency_drift) as u32;
                }
            }
            if phase == 0 {
                for &(_, _, index, delta) in self.point_faults.iter().filter(|(kind, read, _, _)| *kind == 1 && *read == self.reads[phase][1]) {
                    grid[index].0 = (i64::from(grid[index].0) + delta) as u32;
                }
                if self.truncate_reads.contains(&(1, self.reads[phase][1])) { grid.pop(); }
            }
            if grid.is_empty() {
                Err(78)
            } else {
                Ok(grid)
            }
        }
        fn read_offsets(&mut self) -> Result<(f64, f64), u32> {
            let phase = self.writes.len();
            let faulted = self.faulted(2);
            if self.read_errors.contains(&(phase, 2, self.reads[phase][2])) { return Err(80); }
            if let Some((_, _, frequency, voltage)) = self.offset_values.iter().find(|(p, n, _, _)| *p == phase && *n == self.reads[phase][2]) {
                return Ok((*frequency, *voltage));
            }
            Ok((0.0, if faulted { self.offsets_drift } else { 0.0 }))
        }
        fn write_curve(&mut self, points: &[(u32, u32)]) -> u32 {
            assert!(self.writes.len() < 2);
            self.writes.push(points.to_vec());
            if self.writes.len() == 2 {
                self.restore_status
            } else {
                self.forward_status
            }
        }
    }

    #[test]
    fn rollback_b580_tracks_independent_stock_origins_and_preserves_edits() {
        for (a, b, c) in [
            (670, 807, 807),
            (807, 670, 670),
            (670, 807, 670),
            (670, 670, 807),
            (670, 670, 670),
        ] {
            for edits in [[0; 10], [-10; 10], [-10, 0, 4, -3, 2, 7, 0, -1, 2, 0]] {
                let edited = |origin| {
                    b580(origin, true)
                        .into_iter()
                        .zip(edits)
                        .map(|((v, f), d)| (v.checked_add_signed(d).unwrap(), f))
                        .collect::<Grid>()
                };
                let mut s = Script::new(a, b, c);
                s.live[0] = edited(a);
                s.live[2] = edited(c);
                let e = s.reject();
                assert_eq!(s.writes, [b580(670, false), edited(b)]);
                assert_eq!(s.reads, [[2, 2, 2], [4, 2, 2], [2, 2, 2]]);
                let (expected_error, expected_code) = if a == 670 {
                    ("readback-upward", "VF_REFUSED_UPWARD")
                } else {
                    ("readback-unstable", "VF_RESIDUAL_EXCEEDS_TOLERANCE")
                };
                assert_eq!(e["errorCode"], expected_error, "{e}");
                assert_eq!(e["vfDiagnostic"]["code"], expected_code, "{e}");
                assert_eq!(e["restored"], true);
                if a == 670 {
                    assert_eq!(e["activationVerdict"], VF_VERDICT_UPWARD);
                } else {
                    assert!(e["activationVerdict"].is_null(), "{e}");
                }
            }
        }
    }

    #[test]
    fn prewrite_bracket_tolerates_a_normalized_origin_resolve() {
        // The driver re-solves the VF table's common voltage origin between
        // reads (documented B580 drift up to 150 mV). The pre-write bracket
        // must judge that like every other curve comparison in this module -
        // normalized shape, exact MHz - instead of raw equality, which
        // refused Apply after a validated UV run and dead-ended the result.
        for (faults, drift) in [
            (vec![(0, 0, 2)], 1),              // STOCK re-solved alone by 1 mV
            (vec![(0, 1, 2)], 1),              // LIVE re-solved alone by 1 mV
            (vec![(0, 0, 2), (0, 1, 2)], 82),  // both re-solved by the observed 82 mV
        ] {
            let mut s = Script::new(670, 807, 807);
            s.faults = faults;
            s.voltage_drift = drift;
            let entry = s.reject();
            assert_ne!(
                entry["message"],
                json!("The VF capture or core offsets changed; no curve write was sent."),
                "{entry}"
            );
            assert!(!s.writes.is_empty(), "a normalized re-solve must not refuse the write: {entry}");
        }
        // An offsets re-read within the active epsilon is the same control state.
        let mut s = Script::new(670, 807, 807);
        s.faults = vec![(0, 2, 2)];
        s.reject();
        assert!(!s.writes.is_empty());
    }

    #[test]
    fn retry_rebases_reference_and_reports_both_brackets() {
        let mut s = Script::new(670, 710, 710);
        s.faults = vec![(0, 1, 2), (0, 0, 3), (0, 1, 3), (0, 0, 4), (0, 1, 4)];
        s.voltage_drift = 40;
        let baseline = b580(670, true);
        let mut target = baseline.clone();
        target[9].1 += 10;
        let mut expected = b580(710, true);
        expected[9].1 += 10;
        s.live[1] = expected.clone();
        let settings = json!({"vfCurve":curve_json(&canonical(&target)), "vfCurveBaseline":curve_json(&canonical(&baseline))});
        let result = apply_vf_curve(&settings, &caps(), &mut s, &opts(false));
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(s.writes, vec![expected]);
        let diagnostic = apply_diagnostic(&settings, &result, false);
        assert_eq!(diagnostic["bracketAttempts"][0]["phase"], "prewrite_bracket");
        assert_eq!(diagnostic["bracketAttempts"][0]["live"]["initial"]["firstVoltageMv"], 670);
        assert_eq!(diagnostic["bracketAttempts"][0]["live"]["recheck"]["firstVoltageMv"], 710);
        assert_eq!(diagnostic["bracketAttempts"][0]["live"]["rawShiftMv"], 40);
        assert_eq!(diagnostic["forwardSetter"]["status"], 0);
    }

    #[test]
    fn apply_diagnostics_record_partial_reads_and_setter_failure() {
        let settings = json!({"vfCurve":curve_json(&canonical(&b580(670,false)))});
        let mut read_error = Script::new(670, 807, 807);
        read_error.read_errors = vec![(0, 0, 1)];
        let result = apply_vf_curve(&settings, &caps(), &mut read_error, &opts(false));
        let diagnostic = apply_diagnostic(&settings, &result, false);
        assert_eq!(diagnostic["bracketAttempts"][0]["phase"], "capture");
        assert_eq!(diagnostic["bracketAttempts"][0]["stock"]["initial"]["code"], 79);
        assert!(diagnostic["bracketAttempts"][0]["live"]["initial"].is_null());
        assert!(diagnostic["forwardSetter"].is_null());
        assert!(read_error.writes.is_empty());

        let mut setter_error = Script::new(670, 807, 807);
        setter_error.forward_status = 79;
        let result = apply_vf_curve(&settings, &caps(), &mut setter_error, &opts(false));
        let diagnostic = apply_diagnostic(&settings, &result, false);
        assert_eq!(result["ok"], false);
        assert_eq!(diagnostic["forwardSetter"]["status"], 79);
        assert!(diagnostic["rollback"].is_null());
        assert_eq!(setter_error.writes, vec![b580(670,false)]);
    }

    #[test]
    fn bracket_rejects_offsets_crossing_absolute_zero_threshold() {
        for retry in [false, true] {
            for voltage in [false, true] {
                let mut s = Script::new(670, 807, 807);
                let pair = |v| if voltage { (0.0, v) } else { (v, 0.0) };
                let (small_f, small_v) = pair(0.0009);
                let (active_f, active_v) = pair(0.0015);
                if retry {
                    s.faults = vec![(0, 1, 2)];
                    s.frequency_drift = 10;
                    s.offset_values = vec![(0, 3, small_f, small_v), (0, 4, active_f, active_v)];
                } else {
                    s.offset_values = vec![(0, 1, small_f, small_v), (0, 2, active_f, active_v), (0, 3, active_f, active_v)];
                }
                let result = apply_vf_curve(&json!({"vfCurve":curve_json(&canonical(&b580(670,false)))}), &caps(), &mut s, &opts(false));
                assert_eq!(result["ok"], false, "retry={retry} voltage={voltage}: {result}");
                assert!(s.writes.is_empty(), "retry={retry} voltage={voltage}: {result}");
            }
        }
    }

    fn assert_proven_stock_latch_survives(case: usize) {
        let _serial = lock_stores();
        let key = ["test-proof-then-active", "test-proof-then-unreadable", "test-proof-then-setter-failure"][case];
        clear_cleanup_latch_and_proofs(key);
        set_cleanup_latch(key);
        let mut s = Script::new(670, 670, 670);
        s.live[0] = b580(670, false);
        match case {
            0 => s.offset_values = vec![(0, 3, 0.0, 0.0015)],
            1 => s.read_errors = vec![(0, 2, 3)],
            _ => {
                s.faults = vec![(0, 1, 3), (0, 1, 4)];
                s.frequency_drift = 10;
                s.forward_status = 79;
            }
        }
        let settings = json!({"vfCurve":curve_json(&canonical(&b580(670,false))), "vfCurveResetToDefault":true});
        let result = apply_vf_curve(&settings, &caps_with_device_key(key), &mut s, &opts(false));
        let entry = &result["perControl"]["vfCurve"];
        assert_eq!(result["ok"], false, "case={case}: {result}");
        assert_eq!(entry["cleanupPending"], true, "case={case}: {result}");
        assert!(cleanup_latched(key), "case={case}: {result}");
        assert_eq!(s.writes.len(), usize::from(case == 2));
        clear_cleanup_latch_and_proofs(key);
}

    #[test]
    fn proven_stock_latch_survives_active_offset() { assert_proven_stock_latch_survives(0); }
    #[test]
    fn proven_stock_latch_survives_unreadable_offset() { assert_proven_stock_latch_survives(1); }
    #[test]
    fn proven_stock_latch_survives_nonstock_failed_setter() { assert_proven_stock_latch_survives(2); }

    #[test]
    fn proven_stock_latch_clears_after_coherent_noop_bracket() {
        let _serial = lock_stores();
        let key = "test-proof-then-stock-noop";
        clear_cleanup_latch_and_proofs(key);
        set_cleanup_latch(key);
        let mut s = Script::new(670, 670, 670);
        s.live[0] = b580(670, false);
        let settings = json!({"vfCurve":curve_json(&canonical(&b580(670,false))), "vfCurveResetToDefault":true});
        let result = apply_vf_curve(&settings, &caps_with_device_key(key), &mut s, &opts(false));
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(result["perControl"]["vfCurve"]["cleanupPending"], false);
        assert!(!cleanup_latched(key));
        assert!(s.writes.is_empty());
    }

    #[test]
    fn stock_noop_does_not_clear_unreconciled_or_incomplete_proof() {
        let _serial = lock_stores();
        for case in 0..2 {
            let key = if case == 0 { "test-proof-stock-changed" } else { "test-proof-incomplete" };
            clear_cleanup_latch_and_proofs(key);
            set_cleanup_latch(key);
            let mut s = Script::new(670, 670, 670);
            s.live[0] = b580(670, false);
            s.frequency_drift = 10;
            s.voltage_drift = 0;
            if case == 0 {
                s.faults = vec![(0, 0, 5), (0, 0, 6), (0, 1, 3), (0, 1, 4)];
            } else {
                // First proof sample passes; the second is non-stock.
                s.faults = vec![(0, 1, 2)];
            }
            let settings = json!({"vfCurve":curve_json(&canonical(&b580(670,false))), "vfCurveResetToDefault":true});
            let result = apply_vf_curve(&settings, &caps_with_device_key(key), &mut s, &opts(false));
            assert_eq!(result["ok"], false, "case={case}: {result}");
            assert_eq!(result["perControl"]["vfCurve"]["cleanupPending"], true, "{result}");
            assert!(s.writes.is_empty(), "{result}");
            assert!(cleanup_latched(key));
            clear_cleanup_latch_and_proofs(key);
        }
    }

    #[test]
    fn latched_reset_refuses_active_or_unreadable_cleanup_offsets() {
        let _serial = lock_stores();
        for (retry, unreadable) in [(false, false), (false, true), (true, false), (true, true)] {
            let key = match (retry, unreadable) {
                (false, false) => "test-reset-offset-active",
                (false, true) => "test-reset-offset-read-fail",
                (true, false) => "test-reset-retry-offset-active",
                (true, true) => "test-reset-retry-offset-read-fail",
            };
            clear_cleanup_latch_and_proofs(key);
            set_cleanup_latch(key);
            let mut s = Script::new(670, 670, 670);
            if retry { s.faults = vec![(0, 1, 3)]; s.voltage_drift = 40; }
            let read = if retry { 4 } else { 1 };
            if unreadable { s.read_errors = vec![(0, 2, read)]; }
            else { s.offset_values = vec![(0, read, 0.0, 0.0015)]; }
            let settings = json!({"vfCurve":curve_json(&canonical(&b580(670,false))), "vfCurveResetToDefault":true});
            let result = apply_vf_curve(&settings, &caps_with_device_key(key), &mut s, &opts(false));
            assert_eq!(result["ok"], false, "retry={retry} unreadable={unreadable}: {result}");
            assert!(s.writes.is_empty(), "retry={retry} unreadable={unreadable}: {result}");
            let attempts = result["perControl"]["vfCurve"]["applyTrace"]["attempts"].as_array().unwrap();
            assert_eq!(attempts.len(), if retry { 2 } else { 1 });
            assert_eq!(attempts.last().unwrap()["cleanupProof"]["verdict"], "unsafe");
            let observed = &attempts.last().unwrap()["cleanupSamples"][0]["offsets"];
            if unreadable { assert_eq!(observed["code"], 80); }
            else { assert_eq!(observed["voltageV"], 0.0015); }
            assert!(cleanup_latched(key));
            clear_cleanup_latch_and_proofs(key);
        }
    }

    #[test]
    fn retry_revalidates_inputs_and_read_errors_without_writes() {
        let settings = json!({"vfCurve":curve_json(&canonical(&b580(670,false))),
            "vfCurveBaseline":curve_json(&canonical(&b580(670,true)))});
        for case in 0..5 {
            let mut s = Script::new(670, 710, 710);
            match case {
                0 => { s.read_errors = vec![(0, 1, 2), (0, 1, 4)]; },
                1 => { s.faults = vec![(0, 1, 2), (0, 2, 3)]; s.voltage_drift = 40; s.offsets_drift = 0.001; },
                2 => { s.faults = vec![(0, 1, 2), (0, 1, 3), (0, 1, 4)]; s.frequency_drift = 10; },
                3 => { s.faults = vec![(0, 1, 2)]; s.voltage_drift = 40; s.truncate_reads = vec![(1, 3)]; },
                _ => { s.faults = vec![(0, 1, 2)]; s.voltage_drift = 40; s.binding_valid = false; },
            }
            let result = apply_vf_curve(&settings, &caps(), &mut s, &opts(false));
            assert_eq!(result["ok"], false, "case {case}: {result}");
            assert!(s.writes.is_empty(), "case {case}: {result}");
            let trace = &result["perControl"]["vfCurve"]["applyTrace"];
            assert!(trace["attempts"].as_array().unwrap().len() <= 2);
            if case == 0 {
                assert_eq!(trace["attempts"][0]["live"]["recheck"]["error"], 78);
                assert_eq!(trace["attempts"][1]["live"]["recheck"]["error"], 78);
            }
            if case == 4 { assert_eq!(trace["recaptureFailure"], "device_binding"); }
        }
    }

    #[test]
    fn bracket_origin_residual_and_equal_shift_boundaries() {
        let base = b580(670, true);
        for (shift, allowed) in [(150, true), (151, false)] {
            let shifted: Grid = base.iter().map(|(v, f)| (v + shift, *f)).collect();
            assert_eq!(normalized_native_shift_mv(&base, &shifted).is_some(), allowed);
            let mut s = Script::new(670, 807, 807);
            s.faults = vec![(0, 0, 2), (0, 1, 2), (0, 0, 4), (0, 1, 4)];
            s.voltage_drift = i64::from(shift);
            let entry = s.reject();
            assert_eq!(!s.writes.is_empty(), allowed, "{entry}");
        }
        for (residual, allowed) in [(1, true), (2, false)] {
            let mut shifted = base.clone();
            shifted[3].0 += residual;
            assert_eq!(normalized_native_shift_mv(&base, &shifted).is_some(), allowed);
            let mut s = Script::new(670, 807, 807);
            s.point_faults = vec![(1, 2, 3, i64::from(residual)), (1, 4, 3, i64::from(residual))];
            let entry = s.reject();
            assert_eq!(!s.writes.is_empty(), allowed, "{entry}");
            if !allowed {
                assert_eq!(entry["applyTrace"]["attempts"][0]["live"]["worstResidualMv"], 2);
                assert_eq!(entry["applyTrace"]["attempts"][0]["live"]["worstResidualIndex"], 3);
            }
        }
        for (shift, allowed) in [(1, true), (2, false)] {
            let mut s = Script::new(670, 807, 807);
            s.faults = vec![(0, 1, 2), (0, 1, 4)];
            s.voltage_drift = shift;
            let entry = s.reject();
            assert_eq!(!s.writes.is_empty(), allowed, "{entry}");
        }
    }

    #[test]
    fn retry_preserves_absolute_reset_noop_and_rollback_semantics() {
        let retry_faults = vec![(0, 1, 2), (0, 0, 3), (0, 1, 3), (0, 0, 4), (0, 1, 4)];
        for case in 0..5 {
            let mut s = Script::new(670, 710, 710);
            s.faults = retry_faults.clone();
            s.voltage_drift = 40;
            let baseline = b580(670, true);
            let mut settings = json!({"vfCurve":curve_json(&canonical(&b580(670,false)))});
            let mut caps = caps();
            match case {
                0 => { s.live[1] = b580(670, false); }, // absolute coordinates
                1 => { caps["deviceName"] = json!("Intel Arc B580"); settings["vfCurveResetToDefault"] = json!(true); s.live[1] = b580(710, false); },
                2 => { settings["vfCurve"] = curve_json(&canonical(&baseline)); settings["vfCurveBaseline"] = curve_json(&canonical(&baseline)); },
                _ => {
                    settings["vfCurveBaseline"] = curve_json(&canonical(&baseline));
                    if case == 4 { s.restore_status = 1; }
                },
            }
            let result = apply_vf_curve(&settings, &caps, &mut s, &opts(case == 3));
            match case {
                0 => { assert_eq!(result["ok"], true, "{result}"); assert_eq!(s.writes, vec![b580(670,false)]); },
                1 => { assert_eq!(result["ok"], true, "{result}"); assert_eq!(s.writes, vec![b580(710,false)]); },
                2 => { assert_eq!(result["ok"], true, "{result}"); assert!(s.writes.is_empty()); },
                3 => { assert_eq!(result["ok"], false, "{result}"); assert_eq!(result["perControl"]["vfCurve"]["restored"], true, "{result}"); assert_eq!(s.writes, vec![b580(710,false), b580(710,true)]); },
                _ => { assert_eq!(result["ok"], false, "{result}"); assert_eq!(result["perControl"]["vfCurve"]["cleanupPending"], true, "{result}"); assert_eq!(s.writes, vec![b580(710,false), b580(710,true)]); },
            }
            if case >= 3 {
                let diagnostic = apply_diagnostic(&settings, &result, false);
                assert_eq!(diagnostic["forwardSetter"]["status"], 0);
                assert_eq!(diagnostic["rollback"]["status"], if case == 3 { 0 } else { 1 });
                assert_eq!(diagnostic["rollback"]["verified"], case == 3);
            }
        }
    }

    #[test]
    fn retry_rejects_rebased_target_off_the_driver_grid() {
        let mut s = Script::new(670, 710, 710);
        s.faults = vec![(0, 1, 2), (0, 0, 3), (0, 1, 3), (0, 0, 4), (0, 1, 4)];
        s.voltage_drift = 1;
        s.point_faults = vec![(1, 2, 3, 2)];
        let baseline = b580(670, true);
        let settings = json!({"vfCurve":curve_json(&canonical(&b580(670,false))), "vfCurveBaseline":curve_json(&canonical(&baseline))});
        let mut caps = caps(); caps["vfCurveRange"]["voltageStepV"] = json!(0.01);
        let result = apply_vf_curve(&settings, &caps, &mut s, &opts(false));
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(result["perControl"]["vfCurve"]["errorCode"], "out-of-range");
        assert!(s.writes.is_empty());
    }

    #[test]
    fn prewrite_transient_mismatch_recaptures_before_refusing() {
        let mut s = Script::new(670, 807, 807);
        s.faults = vec![(0, 1, 2)];
        s.frequency_drift = 10;
        s.stock[1] = b580(670, false);
        s.live[1] = b580(670, false);
        let settings = json!({"vfCurve":curve_json(&canonical(&b580(670,false)))});
        let result = apply_vf_curve(&settings, &caps(), &mut s, &opts(false));
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(s.writes.len(), 1);
        let diagnostic = apply_diagnostic(&settings, &result, false);
        assert_eq!(diagnostic["bracketAttempts"][0]["failure"], "live_mismatch");
        assert_eq!(diagnostic["bracketAttempts"][0]["liveFailure"], "frequency");
        assert_eq!(diagnostic["bracketAttempts"][1]["verdict"], "pass");
        assert_eq!(diagnostic["requestedTop"]["frequencyMhz"], 3210.0);
        assert_eq!(diagnostic["readBackTop"]["frequencyMhz"], 3210.0);
        for field in ["code", "searchAdmission", "driverAdjusted", "topDeltaMhz", "maxFrequencyDeltaMhz", "originDriftMv", "preLiveTop", "captureOffsets", "bracketAttempts"] {
            assert!(diagnostic.get(field).is_some(), "{field}: {diagnostic}");
        }
        let root = std::env::temp_dir().join(format!("vf-apply-log-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&root).unwrap();
        append_apply_diagnostic(&root, &settings, &result, false);
        let log = std::fs::read_to_string(root.join("auto-oc.log")).unwrap();
        assert_eq!(log.lines().count(), 1);
        assert_eq!(serde_json::from_str::<Value>(log.trim()).unwrap(), diagnostic);
        std::fs::remove_file(root.join("auto-oc.log")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn prewrite_bracket_still_refuses_a_real_change() {
        // Frequencies changed: a different curve, not a re-solved origin.
        let mut s = Script::new(670, 807, 807);
        s.faults = vec![(0, 1, 2), (0, 1, 4)];
        s.frequency_drift = 10;
        let entry = s.reject();
        assert_eq!(entry["message"], json!("The VF capture or core offsets changed; no curve write was sent."), "{entry}");
        assert_eq!(entry["applyTrace"]["attempts"][1]["failure"], "live_mismatch");
        assert!(s.writes.is_empty());

        // STOCK and LIVE moved by different origins: the relative tuning changed.
        let mut s = Script::new(670, 807, 807);
        s.faults = vec![(0, 1, 2), (0, 1, 4)];
        s.voltage_drift = 40;
        let entry = s.reject();
        assert_eq!(entry["message"], json!("The VF capture or core offsets changed; no curve write was sent."), "{entry}");
        assert_eq!(entry["applyTrace"]["attempts"][1]["failure"], "unequal_shifts");
        assert!(s.writes.is_empty());

        // A real offsets move is a real capture change.
        let mut s = Script::new(670, 807, 807);
        s.faults = vec![(0, 2, 2), (0, 2, 4)];
        s.offsets_drift = 5.0;
        let entry = s.reject();
        assert_eq!(entry["errorCode"], "dependency-failed", "{entry}");
        assert_eq!(entry["applyTrace"]["attempts"][0]["failure"], "active_offsets");
        assert!(s.writes.is_empty());
    }

    #[test]
    fn rollback_refuses_incoherent_capture_and_brackets() {
        for phase in 1..=2 {
            for kind in 0..3 {
                if phase == 1 && kind == 1 {
                    continue;
                }
                let mut s = Script::new(670, 807, 807);
                s.faults = vec![(phase, kind, if phase == 1 && kind == 0 { 4 } else { 2 })];
                // A 1 mV single-read fault (stock or live) is normalized
                // noise within tolerance; an offsets fault still refuses
                // the bracket outright.
                if kind == 2 {
                    s.pending(phase == 2);
                } else {
                    s.restored();
                    assert_eq!(s.writes.len(), 2);
                }
            }
            for change in 0..5 {
                let mut s = Script::new(670, 807, 807);
                let grid = &mut s.stock[phase];
                match change {
                    0 => grid[1].1 += 1,
                    1 => grid[1].0 += 1,
                    2 => {
                        grid.pop();
                    }
                    3 => grid.clear(),
                    _ => grid[0].0 = 0,
                }
                // A 1 mV STOCK-grid bend is within normalized tolerance;
                // frequency, count and validity breaks still refuse.
                if change == 1 {
                    s.restored();
                    assert_eq!(s.writes.len(), 2);
                } else {
                    s.pending(phase == 2);
                }
            }
        }
    }

    #[test]
    fn rollback_verifies_normalized_restore_shape_origin_and_setter_status() {
        for change in 0..8 {
            let mut s = Script::new(670, 807, 807);
            match change {
                0 => s.live[2] = b580(670, true),
                1 => s.live[2] = b580(808, true),
                2 => s.live[2][1].1 += 1,
                3 => s.live[2][1].0 += 1,
                4 => s.live[2].clear(),
                5 => {
                    s.live[2].pop();
                }
                6 => s.live[2][1].0 = 0,
                _ => s.restore_status = 99,
            }
            match change {
                // Origin-shifted (+/-137 mV, +1 mV) and single-point 1 mV
                // residual restores verify in normalized shape.
                0 | 1 | 3 => {
                    s.restored();
                    assert_eq!(s.writes.len(), 2);
                }
                _ => s.pending(true),
            }
        }
        let mut s = Script::new(670, 670, 670);
        s.live[2] = b580(671, true);
        assert_eq!(s.reject()["restored"], true);
        let mut moved = Script::new(670, 807, 670);
        moved.live[2] = b580(671, true);
        moved.restored();
        assert_eq!(moved.writes.len(), 2);
        for v in [672, 807] {
            let mut s = Script::new(670, 670, 670);
            s.live[2] = b580(v, true);
            s.restored();
            assert_eq!(s.writes.len(), 2);
        }
        // Genuine bounds stay latched: an origin shift beyond tolerance
        // and a shape residual beyond 1 mV are not normalized noise.
        let mut s = Script::new(670, 670, 670);
        s.live[2] = b580(821, true);
        s.pending(true);
        let mut s = Script::new(670, 670, 670);
        s.live[2][1].0 += 2;
        s.pending(true);
        let mut s = Script::new(670, 670, 670);
        s.restore_status = 88;
        let e = s.reject();
        assert_eq!(e["rollback"]["setResult"], 88);
        assert_eq!(e["errorCode"], "cleanup-pending");
    }

    #[test]
    fn rollback_rejects_out_of_range_rebased_target() {
        for (a, b, v) in [(670, 807, 1000), (807, 670, 410), (1040, 400, 410)] {
            let mut s = Script::new(a, b, b);
            s.live[0] = b580(v, true);
            s.pending(false);
        }
    }

    #[test]
    fn rollback_voltage_arithmetic_never_wraps_or_saturates() {
        assert_eq!(restore_mv(1, 0, 2), None);
        assert_eq!(restore_mv(u32::MAX, 2, 1), None);
        assert_eq!(restore_mv(670, 797, 807), Some(660));
    }

    #[test]
    fn rollback_verify_retries_one_transient_read_error() {
        // The first LIVE read of the compensation verify fails once: a
        // transient native error must not latch a cleanup-pending device.
        let mut s = Script::new(670, 807, 807);
        s.read_errors = vec![(2, 1, 1)];
        s.restored();
        assert_eq!(s.writes.len(), 2);
    }

    #[test]
    fn rollback_verify_keeps_the_latch_after_the_retry_budget() {
        // Every retry fails: the bounded budget is exhausted and the honest
        // cleanup-pending verdict (with the residual) is kept.
        let mut s = Script::new(670, 807, 807);
        s.read_errors = vec![(2, 1, 1), (2, 1, 2), (2, 1, 3)];
        s.pending(true);
    }

    #[test]
    fn readback_mismatch_restores_the_previous_curve() {
        let prior = vec![(750, 1900), (950, 2400), (1150, 2900)];
        let mut backend = Mock {
            live: prior.clone(),
            after: Some(vec![(800, 2000), (1000, 2400), (1200, 3000)]),
            restore_after: Some(prior),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut backend,
            &opts(false),
        );
        assert_eq!(result["ok"], false);
        assert_eq!(result["perControl"]["vfCurve"]["errorCode"], "io-failed");
        assert_eq!(result["perControl"]["vfCurve"]["silentNoop"], false);
        assert_eq!(result["perControl"]["vfCurve"]["rollback"]["ok"], true);
        assert_eq!(backend.writes.len(), 2);
    }

    /// A driver-normalized upward curve must not be left applied: the captured
    /// LIVE curve is written back once and re-verified.
    #[test]
    fn an_upward_read_back_restores_the_previous_live_curve() {
        let prior = vec![(800, 1990), (1000, 2490), (1200, 2990)];
        let rejected = vec![(800, 2010), (1000, 2500), (1200, 3000)];
        let mut backend = Mock {
            live: prior.clone(),
            after: Some(rejected.clone()),
            restore_after: Some(prior.clone()),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut backend,
            &opts(true),
        );
        let entry = &result["perControl"]["vfCurve"];
        assert_eq!(result["ok"], false);
        assert_eq!(entry["ok"], false);
        assert_eq!(entry["errorCode"], "readback-upward");
        assert_eq!(entry["rollback"]["attempted"], true);
        assert_eq!(entry["rollback"]["ok"], true);
        assert_eq!(
            entry["stateMayHaveChanged"],
            Value::Null,
            "a verified restore leaves the state unchanged"
        );
        assert_eq!(entry["rejectedCurve"], curve_json(&canonical(&rejected)));
        assert_eq!(
            backend.writes,
            vec![native(), prior],
            "the prior LIVE curve is written back once"
        );
    }

    #[test]
    fn an_unverifiable_restore_reports_cleanup_pending_with_the_residual_curve() {
        let prior = vec![(800, 1990), (1000, 2490), (1200, 2990)];
        let rejected = vec![(800, 2010), (1000, 2500), (1200, 3000)];
        let mut backend = Mock {
            live: prior.clone(),
            after: Some(rejected.clone()),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut backend,
            &opts(true),
        );
        let entry = &result["perControl"]["vfCurve"];
        assert_eq!(result["ok"], false);
        assert_eq!(entry["errorCode"], "cleanup-pending");
        assert_eq!(entry["cleanupPending"], true);
        assert_eq!(
            entry["stateMayHaveChanged"], true,
            "an unverified restore can leave the rejected curve applied"
        );
        assert_eq!(entry["rollback"]["attempted"], true);
        assert_eq!(entry["rollback"]["ok"], false);
        assert_eq!(entry["residualCurve"], curve_json(&canonical(&rejected)));
        assert!(entry["message"]
            .as_str()
            .is_some_and(|message| message.contains("could NOT be restored")));
        assert_eq!(backend.writes, vec![native(), prior]);
    }

    #[test]
    fn an_unstable_read_back_restores_the_previous_live_curve() {
        let prior = vec![(800, 1990), (1000, 2490), (1200, 2990)];
        let rejected = vec![(800, 2000), (1000, 2500), (1200, 3000)];
        let mut backend = Mock {
            live: prior.clone(),
            after: Some(rejected),
            after_reads: vec![
                shifted_freq(0, 10),
                shifted_freq(50, 20),
                shifted_freq(30, 30),
                shifted_freq(0, 10),
                shifted_freq(50, 20),
                shifted_freq(30, 30),
            ],
            restore_after: Some(prior.clone()),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut backend,
            &opts(true),
        );
        let entry = &result["perControl"]["vfCurve"];
        assert_eq!(entry["errorCode"], "readback-unstable");
        assert_eq!(entry["rollback"]["ok"], true);
        assert_eq!(backend.writes, vec![native(), prior]);
    }

    #[test]
    fn an_invalid_read_back_restores_the_previous_live_curve() {
        let prior = vec![(800, 1990), (1000, 2490), (1200, 2990)];
        let mut backend = Mock {
            live: prior.clone(),
            after: Some(vec![(800, 2010), (1000, 2500)]),
            restore_after: Some(prior.clone()),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut backend,
            &opts(true),
        );
        let entry = &result["perControl"]["vfCurve"];
        assert_eq!(entry["errorCode"], "driver-invalid-readback");
        assert_eq!(entry["rollback"]["ok"], true);
        assert_eq!(backend.writes, vec![native(), prior]);
    }

    #[test]
    fn a_read_back_that_kept_the_previous_curve_needs_no_restore_write() {
        let prior = vec![(800, 1990), (1000, 2490), (1200, 2990)];
        let mut backend = Mock {
            live: prior.clone(),
            after: Some(prior.clone()),
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut backend,
            &opts(false),
        );
        let entry = &result["perControl"]["vfCurve"];
        assert_eq!(entry["errorCode"], "io-failed");
        assert_eq!(entry["silentNoop"], true);
        assert!(
            entry.get("rollback").is_none(),
            "an unchanged curve needs no compensation write"
        );
        assert_eq!(backend.writes.len(), 1);
    }

    #[test]
    fn driver_normalized_uniform_shift_is_accepted_after_a_shape_change() {
        let mut backend = Mock {
            live: vec![(750, 1900), (950, 2400), (1150, 2900)],
            after: Some(vec![(805, 2000), (1005, 2500), (1205, 3000)]),
            stock_queue: vec![
                native(),
                native(),
                native(),
                vec![(805, 2000), (1005, 2500), (1205, 3000)],
            ],
            ..Mock::default()
        };
        let result = apply_vf_curve(
            &json!({"vfCurve": points()}),
            &caps(),
            &mut backend,
            &opts(true),
        );
        eprintln!("normalized result: {result}");
        assert_eq!(result["ok"], true);
        assert_eq!(result["perControl"]["vfCurve"]["ok"], true);
        assert_eq!(result["perControl"]["vfCurve"]["normalized"], true);
        assert_eq!(result["perControl"]["vfCurve"]["readBackEqual"], false);
        assert_eq!(result["perControl"]["vfCurve"]["uniformVoltageShiftMv"], 5);
    }

    #[test]
    #[ignore = "live reversible VF write; requires explicit approval"]
    fn live_reversible_vf_curve_when_approved() {
        fn parsed(value: &Value) -> Vec<VfCurvePoint> {
            value
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|point| {
                    Some(VfCurvePoint {
                        voltage_v: point.get("voltageV")?.as_f64()?,
                        freq_mhz: point.get("freqMhz")?.as_f64()?,
                    })
                })
                .collect()
        }
        fn scalar_ok(result: &Value) -> bool {
            ["gpuFreqOffsetMhz", "gpuVoltOffsetV"].iter().all(|key| {
                result["perControl"][key]["ok"] == json!(true)
                    && result["perControl"][key]["readBackEqual"] == json!(true)
            })
        }
        fn apply_offsets(
            igcl: &ReadOnlyIgcl,
            index: usize,
            caps: &Value,
            units: &ScalarUnits,
            frequency: f64,
            voltage: f64,
        ) -> Value {
            let mut backend = igcl.scalar_backend(index).expect("scalar backend");
            apply_scalars(
                &json!({"gpuFreqOffsetMhz": frequency, "gpuVoltOffsetV": voltage}),
                caps,
                units,
                &mut backend,
                true,
            )
        }
        fn apply_curve(
            igcl: &ReadOnlyIgcl,
            index: usize,
            caps: &Value,
            units: &ScalarUnits,
            curve: &Value,
            options: &VfVerifyOptions,
        ) -> Value {
            let mut backend = igcl.vf_backend(index, *units).expect("VF backend");
            apply_vf_curve(&json!({"vfCurve": curve}), caps, &mut backend, options)
        }
        fn edit_one_frequency(live: &Value, range: &Value) -> Option<Value> {
            let mut points = parsed(live);
            if points.len() < 2 {
                return None;
            }
            let min = range.get("freqMinMhz")?.as_f64()?;
            let max = range.get("freqMaxMhz")?.as_f64()?;
            // Prefer the highest non-terminal point that can rise without
            // crossing the next point; terminal plateaus are driver-owned.
            for index in (0..points.len() - 1).rev() {
                if points[index].freq_mhz + 10.0 <= points[index + 1].freq_mhz
                    && points[index].freq_mhz + 10.0 <= max
                {
                    points[index].freq_mhz += 10.0;
                    return Some(Value::Array(points.into_iter().map(|point| json!({"voltageV": point.voltage_v, "freqMhz": point.freq_mhz})).collect()));
                }
            }
            // Fall back to lowering a non-first point.
            for index in 1..points.len() {
                if points[index].freq_mhz - 10.0 >= points[index - 1].freq_mhz
                    && points[index].freq_mhz - 10.0 >= min
                {
                    points[index].freq_mhz -= 10.0;
                    return Some(Value::Array(points.into_iter().map(|point| json!({"voltageV": point.voltage_v, "freqMhz": point.freq_mhz})).collect()));
                }
            }
            None
        }

        let path = crate::backend::gpu_devices::locate_dll().expect("IGCL DLL not found");
        let waiver = std::env::var_os("APPDATA")
            .map(|root| {
                std::path::PathBuf::from(root)
                    .join("ArcPower")
                    .join("settings.json")
            })
            .and_then(|file| std::fs::read_to_string(file).ok())
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|settings| settings["waiverAccepted"].as_bool())
            .unwrap_or(false);
        assert!(
            waiver,
            "the persisted OC waiver must be accepted for a VF write"
        );
        let caps = capabilities(&path, 0, "stock", waiver).expect("capabilities");
        assert!(
            caps["deviceName"].as_str().unwrap_or("").contains("B580"),
            "expected the B580 device"
        );
        let state = current_settings(&path, 0).expect("state");
        let original_frequency = state["gpuFreqOffsetMhz"]
            .as_f64()
            .expect("current frequency offset");
        let original_voltage = state["gpuVoltOffsetV"]
            .as_f64()
            .expect("current voltage offset");
        let original_live = state["vfCurve"].clone();
        assert!(
            original_live
                .as_array()
                .is_some_and(|points| points.len() >= 2),
            "current LIVE VF curve is unreadable"
        );

        let _lock = apply_lock::acquire().expect("apply lock");
        let (mut igcl, index, _) = open_for_device(&path, 0).expect("IGCL session");
        let snapshot = igcl.controls_snapshot(index).expect("controls");
        let units = ScalarUnits::from_oc(&snapshot.oc);
        igcl.apply_waiver(index).expect("waiver replay");

        // VF writes require both core offsets at zero; restore them in every path.
        let zero = apply_offsets(&igcl, index, &caps, &units, 0.0, 0.0);
        let zero_ok = scalar_ok(&zero);
        let fresh = current_settings(&path, 0).expect("state after offset reset");
        let target = if zero_ok {
            edit_one_frequency(&fresh["vfCurve"], &caps["vfCurveRange"])
        } else {
            None
        };
        // Restore the LIVE table observed with offsets at zero, then restore
        // the offsets. This is reversible whether the driver folds offsets
        // into the LIVE table or keeps the table independent.
        let restore_target = fresh["vfCurve"].clone();
        let options = VfVerifyOptions {
            driver_authoritative: true,
            ..Default::default()
        };
        let write = target
            .as_ref()
            .map(|target| apply_curve(&igcl, index, &caps, &units, target, &options));
        let restore_curve = write
            .as_ref()
            .map(|_| apply_curve(&igcl, index, &caps, &units, &restore_target, &options));
        let restore_offsets = apply_offsets(
            &igcl,
            index,
            &caps,
            &units,
            original_frequency,
            original_voltage,
        );
        let _ = igcl.close();

        let final_state = current_settings(&path, 0).expect("final state");
        let final_curve = parsed(&final_state["vfCurve"]);
        eprintln!("{}", serde_json::to_string_pretty(&json!({
            "originalOffsets": [original_frequency, original_voltage],
            "target": target, "zero": zero, "write": write, "restoreCurve": restore_curve,
            "restoreOffsets": restore_offsets, "finalOffsets": [final_state["gpuFreqOffsetMhz"], final_state["gpuVoltOffsetV"]],
        })).unwrap());

        assert!(zero_ok, "core offsets could not be verified at zero");
        let write = write.expect("no reversible VF edit was available");
        assert_eq!(
            write["perControl"]["vfCurve"]["ok"],
            json!(true),
            "VF edit write failed"
        );
        assert_eq!(
            restore_curve.expect("VF restore was not attempted")["perControl"]["vfCurve"]["ok"],
            json!(true),
            "VF restore failed"
        );
        assert!(
            scalar_ok(&restore_offsets),
            "core offsets could not be restored"
        );
        assert!(nearly_equal(
            final_state["gpuFreqOffsetMhz"]
                .as_f64()
                .expect("restored frequency offset"),
            original_frequency,
            1e-9
        ));
        assert!(nearly_equal(
            final_state["gpuVoltOffsetV"]
                .as_f64()
                .expect("restored voltage offset"),
            original_voltage,
            1e-9
        ));
        assert!(
            same_vf_curve(Some(&parsed(&original_live)), Some(&final_curve), 0.0, 0.0),
            "VF curve was not restored"
        );
    }

    fn envelope_backend(effective: Vec<(u32, u32)>) -> Mock {
        Mock {
            stock: stock10(748),
            live: stock10(748),
            after: Some(effective),
            restore_after: Some(stock10(748)),
            ..Mock::default()
        }
    }

    #[test]
    fn envelope_exact_and_translation_accept() {
        let requested = modified10(748, &[(5, 0, -100)]);
        let mut backend = envelope_backend(requested.clone());
        let result = apply_vf_curve(
            &curve10(748, &[(5, 0, -100)]),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(
            result["perControl"]["vfCurve"]["vfDiagnostic"]["code"],
            "VF_ACCEPTED_EXACT"
        );
        assert_eq!(
            result["perControl"]["vfCurve"]["vfDiagnostic"]["setterCount"],
            1
        );
        assert_eq!(backend.writes.len(), 1);

        let mut translated = requested.clone();
        for point in &mut translated {
            point.0 += 137;
        }
        let mut backend = envelope_backend(translated);
        backend.stock_queue = vec![stock10(748), stock10(748), stock10(885), stock10(885)];
        let result = apply_vf_curve(
            &curve10(748, &[(5, 0, -100)]),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(
            result["perControl"]["vfCurve"]["vfDiagnostic"]["code"],
            "VF_ACCEPTED_NORMALIZED"
        );
        assert!(result["perControl"]["vfCurve"]["vfDiagnostic"]["flags"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn envelope_bounded_default_accepts_spill_and_small_residuals() {
        // Bounded default (MD1, restoring HEAD 802ce75 semantics): a 10 MHz
        // downward residual on the edited point and a 10 MHz neighbor spill
        // are accepted with one write; the spill is flagged. Ignored edits,
        // upward residuals, plateaus, and reversals still refuse (covered by
        // the tests below). Explicit strict opt-in rejects both (MD2).
        let mut backend = envelope_backend(modified10(748, &[(2, 0, -70)]));
        let result = apply_vf_curve(
            &curve10(748, &[(2, 0, -80)]),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(
            result["perControl"]["vfCurve"]["vfDiagnostic"]["code"],
            "VF_ACCEPTED_NORMALIZED",
            "{result}"
        );
        assert_eq!(backend.writes.len(), 1);

        let mut backend = envelope_backend(modified10(748, &[(4, 0, -10), (5, 0, -100)]));
        let result = apply_vf_curve(
            &curve10(748, &[(5, 0, -100)]),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(backend.writes.len(), 1);
        let flags = result["perControl"]["vfCurve"]["vfDiagnostic"]["flags"]
            .as_array()
            .expect("spill flags");
        assert!(
            flags.iter().any(|flag| flag.as_str().is_some_and(|f| f.starts_with("VF_NEIGHBOR_SPILL idx=4"))),
            "spill must be flagged: {flags:?}"
        );

        // Adaptive keeps untouched points exact too, so the spill above
        // rejects even when the edited point itself is exact.
        let mut backend = envelope_backend(modified10(748, &[(4, 0, -10), (5, 0, -100)]));
        let result = apply_vf_curve(
            &adaptive_curve10(&[(5, 0, -100)]),
            &caps(),
            &mut backend,
            &adaptive_opts(),
        );
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(backend.writes.len(), 2);
    }

    #[test]
    fn envelope_residual_rejects() {
        // idx5 +10mV request resampled to stock voltage / freq -30.
        let mut backend = envelope_backend(modified10(748, &[(5, 0, -30)]));
        let result = apply_vf_curve(
            &curve10(748, &[(5, 10, 0)]),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(
            result["perControl"]["vfCurve"]["vfDiagnostic"]["code"],
            "VF_RESIDUAL_EXCEEDS_TOLERANCE"
        );
        assert_eq!(backend.writes.len(), 2);

        // Neighbor spill beyond tolerance.
        let mut backend = envelope_backend(modified10(748, &[(4, 0, -20), (5, 0, -100)]));
        let result = apply_vf_curve(
            &curve10(748, &[(5, 0, -100)]),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(
            result["perControl"]["vfCurve"]["vfDiagnostic"]["code"],
            "VF_RESIDUAL_EXCEEDS_TOLERANCE"
        );
        assert_eq!(backend.writes.len(), 2);

        // Voltage residual beyond 1 mV.
        let mut backend = envelope_backend(modified10(748, &[(5, 2, -100)]));
        let result = apply_vf_curve(
            &curve10(748, &[(5, 0, -100)]),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(
            result["perControl"]["vfCurve"]["vfDiagnostic"]["code"],
            "VF_RESIDUAL_EXCEEDS_TOLERANCE"
        );
        assert_eq!(backend.writes.len(), 2);
    }

    #[test]
    fn envelope_plateau_clamps_reject() {
        let range: VfCurveRange = serde_json::from_value(caps()["vfCurveRange"].clone()).unwrap();
        let outcome = envelope_verdict(
            &canonical(&modified10(748, &[(9, 0, -50)])),
            &canonical(&stock10(748)),
            &canonical(&stock10(748)),
            &canonical(&stock10(748)),
            &canonical(&stock10(748)),
            &range,
        );
        assert_eq!(outcome.code, "VF_PLATEAU_CLAMPED");

        let mut backend = envelope_backend(modified10(748, &[(7, 0, -10)]));
        let result = apply_vf_curve(
            &curve10(748, &[(8, 0, -50), (9, 0, -50)]),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(
            result["perControl"]["vfCurve"]["vfDiagnostic"]["code"], "VF_PLATEAU_CLAMPED",
            "{result}"
        );
        assert_eq!(backend.writes.len(), 2);

        let mut backend = envelope_backend(stock10(748));
        let result = apply_vf_curve(
            &curve10(748, &[(9, 0, 10)]),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(
            result["perControl"]["vfCurve"]["vfDiagnostic"]["code"], "VF_PLATEAU_CLAMPED",
            "{result}"
        );
        assert_eq!(backend.writes.len(), 2);

        // Pair +50 -> +30 is residual, not clamp (effective normalized is not zero).
        let mut backend = envelope_backend(modified10(748, &[(8, 0, 30), (9, 0, 30)]));
        let result = apply_vf_curve(
            &curve10(748, &[(8, 0, 50), (9, 0, 50)]),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(
            result["perControl"]["vfCurve"]["vfDiagnostic"]["code"],
            "VF_RESIDUAL_EXCEEDS_TOLERANCE",
            "{result}"
        );
        assert_eq!(backend.writes.len(), 2);
    }

    #[test]
    fn envelope_upward_points_require_exact_in_strict() {
        let mut backend = envelope_backend(modified10(748, &[(5, 0, 50)]));
        let result = apply_vf_curve(
            &curve10(748, &[(5, 0, 50)]),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(backend.writes.len(), 1);

        for effective in [40_i64, 60] {
            let mut backend = envelope_backend(modified10(748, &[(5, 0, effective)]));
            let result = apply_vf_curve(
                &curve10(748, &[(5, 0, 50)]),
                &caps(),
                &mut backend,
                &opts(true),
            );
            assert_eq!(result["ok"], false, "{result}");
            assert_eq!(
                result["perControl"]["vfCurve"]["vfDiagnostic"]["code"], "VF_REFUSED_UPWARD",
                "{result}"
            );
            assert_eq!(backend.writes.len(), 2);
        }
    }

    #[test]
    fn envelope_adaptive_allows_only_ff_zero_downward_normalization() {
        // Requested-10..requested on the normalized frequency, for both an
        // overclock (+50 -> +40) and an underclock (-50 -> -60).
        for (requested, effective) in [(50_i64, 40_i64), (50, 50), (-50, -60), (-50, -50)] {
            let mut backend = envelope_backend(modified10(748, &[(5, 0, effective)]));
            let result = apply_vf_curve(
                &adaptive_curve10(&[(5, 0, requested)]),
                &caps(),
                &mut backend,
                &adaptive_opts(),
            );
            assert_eq!(result["ok"], true, "{result}");
            assert_eq!(backend.writes.len(), 1);
        }
        // +50 -> +60 and -50 -> -40 are above the requested normalized
        // frequency (delta +10) and must refuse in adaptive too.
        for (requested, effective) in [(50_i64, 60_i64), (-50, -40)] {
            let mut backend = envelope_backend(modified10(748, &[(5, 0, effective)]));
            let result = apply_vf_curve(
                &adaptive_curve10(&[(5, 0, requested)]),
                &caps(),
                &mut backend,
                &adaptive_opts(),
            );
            assert_eq!(result["ok"], false, "{result}");
            assert_eq!(
                result["perControl"]["vfCurve"]["vfDiagnostic"]["code"], "VF_REFUSED_UPWARD",
                "{result}"
            );
            assert_eq!(backend.writes.len(), 2);
        }
        // The options bit alone is not enough: without the explicit
        // settings boolean the manual path stays strict.
        let mut backend = envelope_backend(modified10(748, &[(5, 0, 40)]));
        let result = apply_vf_curve(
            &curve10(748, &[(5, 0, 50)]),
            &caps(),
            &mut backend,
            &adaptive_opts(),
        );
        assert_eq!(result["ok"], false, "{result}");
        // An invalid (non-boolean) settings value is strict as well.
        let mut invalid = adaptive_curve10(&[(5, 0, 50)]);
        invalid["vfCurveAdaptiveNormalization"] = json!("true");
        let mut backend = envelope_backend(modified10(748, &[(5, 0, 40)]));
        let result = apply_vf_curve(&invalid, &caps(), &mut backend, &adaptive_opts());
        assert_eq!(result["ok"], false, "{result}");
    }

    #[test]
    fn envelope_adaptive_refuses_reversal_ignored_and_voltage_safeguards() {
        // Direction reversal: +5 requested, -5 effective (delta -10 is in
        // range, but the effective edit reversed sign vs the pre-LIVE edit).
        let mut backend = envelope_backend(modified10(748, &[(5, 0, -5)]));
        let result = apply_vf_curve(
            &adaptive_curve10(&[(5, 0, 5)]),
            &caps(),
            &mut backend,
            &adaptive_opts(),
        );
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(backend.writes.len(), 2);

        // Ignored edit: requested +50 at idx5, driver returns the pre-LIVE
        // (stock) point unchanged. The silent-noop shape check rejects it
        // before any acceptance; it must never be accepted.
        let mut backend = envelope_backend(stock10(748));
        let result = apply_vf_curve(
            &adaptive_curve10(&[(5, 0, 50)]),
            &caps(),
            &mut backend,
            &adaptive_opts(),
        );
        assert_eq!(result["ok"], false, "{result}");

        // Voltage safeguard: residual beyond 1 mV on an edited point.
        let mut backend = envelope_backend(modified10(748, &[(5, 2, -100)]));
        let result = apply_vf_curve(
            &adaptive_curve10(&[(5, 0, -100)]),
            &caps(),
            &mut backend,
            &adaptive_opts(),
        );
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(backend.writes.len(), 2);

        // Upward-voltage edit must be exact: +10 mV requested, +9 mV actual.
        let mut backend = envelope_backend(modified10(748, &[(5, 9, 0)]));
        let result = apply_vf_curve(
            &adaptive_curve10(&[(5, 10, 0)]),
            &caps(),
            &mut backend,
            &adaptive_opts(),
        );
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(
            result["perControl"]["vfCurve"]["vfDiagnostic"]["code"], "VF_REFUSED_UPWARD",
            "{result}"
        );
        assert_eq!(backend.writes.len(), 2);

        // A 1 mV downward voltage residual on a frequency-edited point is
        // within the kept safeguard.
        let mut backend = envelope_backend(modified10(748, &[(5, -1, -100)]));
        let result = apply_vf_curve(
            &adaptive_curve10(&[(5, 0, -100)]),
            &caps(),
            &mut backend,
            &adaptive_opts(),
        );
        assert_eq!(result["ok"], true, "{result}");
    }

    #[test]
    fn manual_adaptive_mode_isolation() {
        let adaptive = json!({"vfCurve": [], "vfCurveAdaptiveNormalization": true});
        let mut options = adaptive_opts();
        assert!(manual_adaptive_enabled(&adaptive, &options, false));
        assert!(!manual_adaptive_enabled(&adaptive, &options, true), "reset stays strict");
        options.search_admission = true;
        assert!(!manual_adaptive_enabled(&adaptive, &options, false), "search stays isolated");
        let autotuned = json!({"vfCurve": [], "vfCurveAdaptiveNormalization": true, "vfCurveAutoTuned": true});
        assert!(!manual_adaptive_enabled(&autotuned, &adaptive_opts(), false), "autotune stays isolated");
        let invalid = json!({"vfCurve": [], "vfCurveAdaptiveNormalization": 1});
        assert!(!manual_adaptive_enabled(&invalid, &adaptive_opts(), false), "invalid stays strict");
    }

    #[test]
    fn envelope_strict_opt_in_rejects_residual_and_spill() {
        // Explicit strict (MD2): the same fixtures the bounded default
        // accepts reject under the strict opt-in, with rollback.
        let mut backend = envelope_backend(modified10(748, &[(2, 0, -70)]));
        let result = apply_vf_curve(
            &strict_curve10(&[(2, 0, -80)]),
            &caps(),
            &mut backend,
            &strict_opts(),
        );
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(backend.writes.len(), 2);

        let mut backend = envelope_backend(modified10(748, &[(4, 0, -10), (5, 0, -100)]));
        let result = apply_vf_curve(
            &strict_curve10(&[(5, 0, -100)]),
            &caps(),
            &mut backend,
            &strict_opts(),
        );
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(backend.writes.len(), 2);

        // Exact under explicit strict still accepts with one write.
        let mut backend = envelope_backend(modified10(748, &[(5, 0, -100)]));
        let result = apply_vf_curve(
            &strict_curve10(&[(5, 0, -100)]),
            &caps(),
            &mut backend,
            &strict_opts(),
        );
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(backend.writes.len(), 1);

        // The marker without the caller option, and the option without the
        // marker, both stay bounded: explicit intent needs both halves.
        let mut backend = envelope_backend(modified10(748, &[(2, 0, -70)]));
        let result = apply_vf_curve(
            &strict_curve10(&[(2, 0, -80)]),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], true, "{result}");

        let mut backend = envelope_backend(modified10(748, &[(2, 0, -70)]));
        let result = apply_vf_curve(
            &curve10(748, &[(2, 0, -80)]),
            &caps(),
            &mut backend,
            &strict_opts(),
        );
        assert_eq!(result["ok"], true, "{result}");
    }

    #[test]
    fn manual_strict_and_restore_classification() {
        let strict = json!({"vfCurve": [], "vfCurveStrictNormalization": true});
        assert!(manual_strict_enabled(&strict, &strict_opts(), false));
        assert!(!manual_strict_enabled(&strict, &strict_opts(), true), "reset is restore-classified, never strict");
        let mut search = strict_opts();
        search.search_admission = true;
        assert!(!manual_strict_enabled(&strict, &search, false), "search stays isolated");
        let autotuned = json!({"vfCurve": [], "vfCurveStrictNormalization": true, "vfCurveAutoTuned": true});
        assert!(!manual_strict_enabled(&autotuned, &strict_opts(), false), "autotune stays isolated");
        let invalid = json!({"vfCurve": [], "vfCurveStrictNormalization": 1});
        assert!(!manual_strict_enabled(&invalid, &strict_opts(), false), "invalid is bounded");

        // Restore classification: marker or validated reset intent, with the
        // restore option; search/autotuned never qualify.
        let restore = json!({"vfCurve": [], "vfCurveRestoreWrite": true});
        assert!(restore_enabled(&restore, &restore_opts(), false));
        assert!(!restore_enabled(&restore, &opts(true), false), "marker alone is not enough");
        assert!(!restore_enabled(&json!({"vfCurve": []}), &restore_opts(), false), "option alone is not enough");
        let reset_settings = json!({"vfCurve": [], "vfCurveResetToDefault": true});
        assert!(restore_enabled(&reset_settings, &restore_opts(), true), "reset leg classifies restore");
        let restore_search = json!({"vfCurve": [], "vfCurveRestoreWrite": true, "vfCurveSearchAdmission": true});
        assert!(!restore_enabled(&restore_search, &restore_opts(), false), "search wins over restore");
        assert!(!restore_enabled(&json!({"vfCurve": [], "vfCurveBaseline": [], "vfCurveRestoreWrite": true, "powerLimitW": 150}), &restore_opts(), false), "S4: manual batch shape carrying the marker fails closed");
        assert!(!restore_enabled(&json!({"vfCurveRestoreWrite": true}), &restore_opts(), false), "S4: marker without a curve is not restore context");

        // Resolution priority: a QUALIFYING restore > strict > adaptive >
        // bounded. A crafted payload carrying every marker at once is
        // outside the exact restore shape, so S4 fails it closed to
        // bounded instead of letting the restore marker win.
        let all = json!({
            "vfCurve": [], "vfCurveRestoreWrite": true,
            "vfCurveStrictNormalization": true, "vfCurveAdaptiveNormalization": true,
        });
        let mut all_opts = restore_opts();
        all_opts.manual_strict_normalization = true;
        all_opts.manual_adaptive_normalization = true;
        assert_eq!(resolve_envelope_mode(&all, &all_opts, false), EnvelopeMode::Bounded,
            "S4: dual-marker crafted payload fails closed, never restore");
        assert!(!restore_enabled(&all, &restore_opts(), false));
        let strict_adaptive = json!({
            "vfCurve": [], "vfCurveStrictNormalization": true, "vfCurveAdaptiveNormalization": true,
        });
        assert_eq!(resolve_envelope_mode(&strict_adaptive, &all_opts, false), EnvelopeMode::Strict);
        assert!(!manual_adaptive_enabled(&strict_adaptive, &all_opts, false), "strict strips adaptive");
        assert_eq!(resolve_envelope_mode(&json!({"vfCurve": []}), &opts(true), false), EnvelopeMode::Bounded);
    }

    #[test]
    fn restore_absolute_exact_verdict_independent_of_incoherent_stock() {
        // B2 (verdict level): an absolute-exact restore read-back accepts
        // independently of STOCK-derived normalized residuals, for STOCK
        // perturbations beyond the 10 MHz tolerance in both directions.
        // The same fixture under Bounded still refuses, and a NON-exact
        // restore read-back under the incoherent bracket still refuses.
        let range: VfCurveRange = serde_json::from_value(
            serde_json::from_str::<Value>(RANGE).unwrap()).unwrap();
        let to_points = |tuples: &[(u32, u32)]| tuples.iter().map(|(mv, mhz)| VfCurvePoint {
            voltage_v: *mv as f64 / 1000.0, freq_mhz: *mhz as f64,
        }).collect::<Vec<_>>();
        let stock = to_points(&stock10(748));
        let target = to_points(&modified10(748, &[(5, 0, -100)]));
        for delta in [20_i64, -20, 35, -50] {
            let mut stock_after = stock.clone();
            stock_after[5].freq_mhz += delta as f64;
            let outcome = envelope_verdict_mode(
                &target, &stock, &stock, &target, &stock, &stock_after, &range,
                EnvelopeMode::Restore,
            );
            assert!(outcome.accept, "delta={delta} code={} reason={}", outcome.code, outcome.verify_reason);
            assert_eq!(outcome.code, "VF_ACCEPTED_EXACT", "delta={delta}");
            let bounded = envelope_verdict_mode(
                &target, &stock, &stock, &target, &stock, &stock_after, &range,
                EnvelopeMode::Bounded,
            );
            assert!(!bounded.accept, "delta={delta}: manual/bounded keeps the bracket gate");
        }
        // Non-exact restore under the same incoherent bracket: the
        // normalized residual check still refuses (safeguards intact).
        let mut stock_after = stock.clone();
        stock_after[5].freq_mhz += 20.0;
        let effective = to_points(&modified10(748, &[(5, 0, -80)]));
        let outcome = envelope_verdict_mode(
            &target, &stock, &stock, &effective, &stock, &stock_after, &range,
            EnvelopeMode::Restore,
        );
        assert!(!outcome.accept, "non-exact restore must still refuse: {} {}", outcome.code, outcome.verify_reason);
    }

    #[test]
    fn restore_accepts_residual_spill_and_exact_through_incoherent_bracket() {
        // UD1: restore legs accept the bounded tolerance fixtures.
        let mut backend = envelope_backend(modified10(748, &[(2, 0, -70)]));
        let result = apply_vf_curve(
            &restore_curve10(&[(2, 0, -80)]),
            &caps(),
            &mut backend,
            &restore_opts(),
        );
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(backend.writes.len(), 1);

        let mut backend = envelope_backend(modified10(748, &[(4, 0, -10), (5, 0, -100)]));
        let result = apply_vf_curve(
            &restore_curve10(&[(5, 0, -100)]),
            &caps(),
            &mut backend,
            &restore_opts(),
        );
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(backend.writes.len(), 1);

        // Exact-to-target through an incoherent STOCK bracket: accepted for
        // restore (UD1), refused for bounded (MD3, covered by
        // exact_absolute_readback_still_requires_a_coherent_stock_bracket).
        // B2: the exception must hold for STOCK perturbations well beyond
        // the 10 MHz normalized tolerance, in both directions -- the
        // normalized residual is STOCK-relative noise once the read-back
        // is absolute-exact to the validated target.
        for delta in [20_i64, -20, 35, -50] {
            let requested = modified10(748, &[(5, 0, -100)]);
            let mut backend = envelope_backend(requested);
            let mut incoherent = stock10(748);
            incoherent[5].1 = (incoherent[5].1 as i64 + delta) as u32;
            backend.stock_queue = vec![stock10(748), stock10(748), stock10(748), incoherent];
            let result = apply_vf_curve(
                &restore_curve10(&[(5, 0, -100)]),
                &caps(),
                &mut backend,
                &restore_opts(),
            );
            assert_eq!(result["ok"], true, "delta={delta} {result}");
            assert_eq!(backend.writes.len(), 1, "delta={delta}");
        }
        let mut incoherent = stock10(748);
        incoherent[5].1 += 20;

        // The marker without the restore option stays bounded: the same
        // fixture refuses.
        let requested = modified10(748, &[(5, 0, -100)]);
        let mut backend = envelope_backend(requested);
        backend.stock_queue = vec![stock10(748), stock10(748), stock10(748), incoherent];
        let result = apply_vf_curve(
            &restore_curve10(&[(5, 0, -100)]),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], false, "{result}");
    }

    #[test]
    fn restore_still_refuses_upward_and_ignored_edits() {
        // Upward-vs-stock point not exact: refused in restore too.
        let mut backend = envelope_backend(modified10(748, &[(5, 0, 40)]));
        let result = apply_vf_curve(
            &restore_curve10(&[(5, 0, 50)]),
            &caps(),
            &mut backend,
            &restore_opts(),
        );
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(
            result["perControl"]["vfCurve"]["vfDiagnostic"]["code"], "VF_REFUSED_UPWARD",
            "{result}"
        );
        assert_eq!(backend.writes.len(), 2);

        // Ignored edit: idx5 (requested -5) returns at the pre-LIVE (stock)
        // value while idx4 moved, so the shape check passes and the
        // ignored-edit verdict is what refuses.
        let mut backend = envelope_backend(modified10(748, &[(4, 0, -10)]));
        let result = apply_vf_curve(
            &restore_curve10(&[(5, 0, -5)]),
            &caps(),
            &mut backend,
            &restore_opts(),
        );
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(
            result["perControl"]["vfCurve"]["vfDiagnostic"]["code"], "VF_IGNORED_EDIT",
            "{result}"
        );
        assert_eq!(backend.writes.len(), 2);

        // Plateau clamp still refuses in restore mode.
        let mut backend = envelope_backend(stock10(748));
        let result = apply_vf_curve(
            &restore_curve10(&[(8, 0, -50), (9, 0, -50)]),
            &caps(),
            &mut backend,
            &restore_opts(),
        );
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(
            result["perControl"]["vfCurve"]["vfDiagnostic"]["code"], "VF_PLATEAU_CLAMPED",
            "{result}"
        );

        // Direction reversal vs the pre-LIVE edit still refuses.
        let mut backend = envelope_backend(modified10(748, &[(5, 0, -5)]));
        let result = apply_vf_curve(
            &restore_curve10(&[(5, 0, 5)]),
            &caps(),
            &mut backend,
            &restore_opts(),
        );
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(backend.writes.len(), 2);
    }

    #[test]
    fn restore_reset_leg_accepts_exact_stock_through_incoherent_bracket() {
        // The stock-reset leg (vfCurveResetToDefault) classified restore by
        // services reaches the core with the restore option; the exact
        // STOCK read-back accepts through an incoherent bracket.
        // B2: absolute-exact STOCK restoration accepts through STOCK
        // perturbations beyond tolerance, in both directions.
        for (delta, key) in [(20_i64, "test-restore-reset-leg"), (-25, "test-restore-reset-leg-neg")] {
            let mut backend = envelope_backend(stock10(748));
            backend.live = modified10(748, &[(5, 0, -100)]);
            backend.restore_after = Some(stock10(748));
            let mut incoherent = stock10(748);
            incoherent[5].1 = (incoherent[5].1 as i64 + delta) as u32;
            backend.stock_queue = vec![stock10(748), stock10(748), stock10(748), incoherent];
            let mut reset_settings = curve10(748, &[]);
            reset_settings["vfCurveResetToDefault"] = json!(true);
            let result = apply_vf_curve(
                &reset_settings,
                &caps_with_device_key(key),
                &mut backend,
                &restore_opts(),
            );
            assert_eq!(result["ok"], true, "delta={delta} {result}");
            assert_eq!(backend.writes.len(), 1, "delta={delta}");
        }

        // B1: an arbitrary reset target in the settings payload never
        // reaches the setter -- the core replaces it with a freshly read
        // driver STOCK curve before writing (device-bound target).
        {
            let mut backend = envelope_backend(stock10(748));
            backend.live = modified10(748, &[(5, 0, -100)]);
            backend.restore_after = Some(stock10(748));
            let mut arbitrary = curve10(748, &[(5, 0, -100), (2, 0, -50)]);
            arbitrary["vfCurveResetToDefault"] = json!(true);
            let result = apply_vf_curve(
                &arbitrary,
                &caps_with_device_key("test-restore-reset-arbitrary-target"),
                &mut backend,
                &restore_opts(),
            );
            assert_eq!(result["ok"], true, "{result}");
            assert_eq!(backend.writes.len(), 1, "{result}");
            assert_eq!(backend.writes[0], stock10(748),
                "the written curve must be the fresh STOCK read, never the arbitrary settings target");
        }

        // Without the restore classification the same reset fixture rolls
        // back under the bounded bracket gate.
        let mut backend = envelope_backend(stock10(748));
        backend.live = modified10(748, &[(5, 0, -100)]);
        backend.restore_after = Some(stock10(748));
        let mut incoherent = stock10(748);
        incoherent[5].1 += 20;
        backend.stock_queue = vec![stock10(748), stock10(748), stock10(748), incoherent];
        let mut reset_settings = curve10(748, &[]);
        reset_settings["vfCurveResetToDefault"] = json!(true);
        let result = apply_vf_curve(
            &reset_settings,
            &caps_with_device_key("test-restore-reset-leg-2"),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(backend.writes.len(), 2);
    }

    #[test]
    fn search_apply_skips_replay_and_preserves_proofs() {
        let _serial = lock_stores();
        clear_cleanup_latch_and_proofs("test-search-replay-isolation");
        let caps = caps_with_device_key("test-search-replay-isolation");
        let settings = curve10(748, &[(5, 0, -100)]);
        let mut backend = proven_backend();
        let first = apply_vf_curve(&settings, &caps, &mut backend, &opts(true));
        assert_eq!(first["ok"], true, "{first}");
        assert_eq!(backend.writes.len(), 1);
        let proven_effective = backend.after.clone().expect("proven effective");

        // Search apply of the same request: replay is skipped (UD3), so the
        // setter runs and the search verdict judges the read-back.
        // Capture still reads the proven effective curve (after); the
        // post-write reads (second write onwards) see the resolved curve.
        let resolved = modified10(885, &[(5, 0, -90)]);
        backend.restore_after = Some(resolved);
        let searched = apply_vf_curve(&settings, &caps, &mut backend, &search_opts());
        assert_eq!(searched["ok"], true, "{searched}");
        assert_eq!(backend.writes.len(), 2, "search must not take the replay shortcut: {searched}");
        assert_ne!(
            searched["perControl"]["vfCurve"]["vfDiagnostic"]["proofSource"],
            json!("session_replay")
        );

        // The bounded proof survives the search apply untouched.
        backend.after = Some(proven_effective.clone());
        backend.restore_after = Some(proven_effective);
        backend.stock_queue = vec![stock10(748), stock10(748), stock10(748), stock10(885)];
        let replayed = apply_vf_curve(&settings, &caps, &mut backend, &opts(true));
        assert_eq!(replayed["ok"], true, "{replayed}");
        assert_eq!(
            replayed["perControl"]["vfCurve"]["vfDiagnostic"]["proofSource"],
            "session_replay",
            "search apply must never delete the bounded proof: {replayed}"
        );
        assert_eq!(backend.writes.len(), 2, "replay must not re-write");
    }

    #[test]
    fn restore_apply_skips_replay_and_fresh_writes() {
        let _serial = lock_stores();
        clear_cleanup_latch_and_proofs("test-restore-replay-skip");
        let caps = caps_with_device_key("test-restore-replay-skip");
        let settings = curve10(748, &[(5, 0, -100)]);
        let mut backend = proven_backend();
        let first = apply_vf_curve(&settings, &caps, &mut backend, &opts(true));
        assert_eq!(first["ok"], true, "{first}");
        assert_eq!(backend.writes.len(), 1);

        // Restore apply of the same request: no replay shortcut (UD3), a
        // fresh setter write whose read-back the restore verdict judges.
        // Capture still reads the proven effective curve (after); the
        // post-write reads (second write onwards) see the resolved curve.
        let resolved = modified10(885, &[(5, 0, -90)]);
        backend.restore_after = Some(resolved);
        backend.stock_queue = vec![stock10(748), stock10(748), stock10(748), stock10(885)];
        let restored = apply_vf_curve(
            &restore_curve10(&[(5, 0, -100)]),
            &caps,
            &mut backend,
            &restore_opts(),
        );
        assert_eq!(restored["ok"], true, "{restored}");
        assert_eq!(backend.writes.len(), 2, "restore must fresh-write, never replay: {restored}");
        assert_ne!(
            restored["perControl"]["vfCurve"]["vfDiagnostic"]["proofSource"],
            json!("session_replay")
        );
    }

    static STORE_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    fn lock_stores() -> std::sync::MutexGuard<'static, ()> {
        STORE_SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
    fn caps_with_device_key(key: &str) -> Value {
        let mut caps = caps();
        caps["deviceKey"] = json!(key);
        caps["deviceName"] = json!("Arc B580");
        caps
    }

    fn proven_backend() -> Mock {
        let mut effective = modified10(748, &[(5, 0, -100)]);
        for point in &mut effective {
            point.0 += 137;
        }
        let mut backend = envelope_backend(effective);
        backend.stock_queue = vec![stock10(748), stock10(748), stock10(748), stock10(885)];
        backend
    }

    #[test]
    fn session_replay_skips_setter_for_proven_normalized_request() {
        let _serial = lock_stores();
        clear_cleanup_latch_and_proofs("test-replay");
        let mut backend = proven_backend();
        let settings = curve10(748, &[(5, 0, -100)]);
        let first = apply_vf_curve(
            &settings,
            &caps_with_device_key("test-replay"),
            &mut backend,
            &opts(true),
        );
        assert_eq!(first["ok"], true, "{first}");
        assert_eq!(backend.writes.len(), 1);
        let second = apply_vf_curve(
            &settings,
            &caps_with_device_key("test-replay"),
            &mut backend,
            &opts(true),
        );
        assert_eq!(second["ok"], true, "{second}");
        assert_eq!(
            backend.writes.len(),
            1,
            "replay must not call the setter again"
        );
        assert_eq!(
            second["perControl"]["vfCurve"]["vfDiagnostic"]["proofSource"],
            "session_replay"
        );
    }

    #[test]
    fn session_proof_invalidates_on_drift_scalar_and_device_change() {
        let _serial = lock_stores();
        clear_cleanup_latch_and_proofs("test-drift");
        clear_cleanup_latch_and_proofs("test-scalar");
        clear_cleanup_latch_and_proofs("test-device-a");
        clear_cleanup_latch_and_proofs("test-device-b");
        let settings = curve10(748, &[(5, 0, -100)]);

        let mut backend = proven_backend();
        assert_eq!(
            apply_vf_curve(
                &settings,
                &caps_with_device_key("test-drift"),
                &mut backend,
                &opts(true)
            )["ok"],
            true
        );
        backend.after = Some(stock10(885));
        let drifted = apply_vf_curve(
            &settings,
            &caps_with_device_key("test-drift"),
            &mut backend,
            &opts(true),
        );
        assert!(backend.writes.len() > 1, "{drifted}");
        assert_ne!(
            drifted["perControl"]["vfCurve"]["vfDiagnostic"]["proofSource"],
            "session_replay"
        );

        let mut backend = proven_backend();
        assert_eq!(
            apply_vf_curve(
                &settings,
                &caps_with_device_key("test-scalar"),
                &mut backend,
                &opts(true)
            )["ok"],
            true
        );
        backend.stock_queue = vec![stock10(748), stock10(748), stock10(748), stock10(885)];
        backend.restore_after = Some(modified10(885, &[(5, 0, -100)]));
        let mut scalar_settings = settings.clone();
        scalar_settings["powerLimitW"] = json!(250.0);
        let scalar = apply_vf_curve(
            &scalar_settings,
            &caps_with_device_key("test-scalar"),
            &mut backend,
            &opts(true),
        );
        assert_eq!(backend.writes.len(), 2, "{scalar}");
        assert_ne!(
            scalar["perControl"]["vfCurve"]["vfDiagnostic"]["proofSource"],
            "session_replay"
        );

        let mut backend = proven_backend();
        let caps_a = caps_with_device_key("test-device-a");
        assert_eq!(
            apply_vf_curve(&settings, &caps_a, &mut backend, &opts(true))["ok"],
            true
        );
        backend.stock_queue = vec![stock10(748), stock10(748), stock10(748), stock10(885)];
        backend.restore_after = Some(modified10(885, &[(5, 0, -100)]));
        let mut other_caps = caps_a.clone();
        other_caps["deviceKey"] = json!("test-device-b");
        let device = apply_vf_curve(&settings, &other_caps, &mut backend, &opts(true));
        assert_eq!(backend.writes.len(), 2, "{device}");
        assert_ne!(
            device["perControl"]["vfCurve"]["vfDiagnostic"]["proofSource"],
            "session_replay"
        );
    }

    #[test]
    fn adaptive_session_replay_accepts_same_mode_and_refuses_wrong_mode() {
        let _serial = lock_stores();
        clear_cleanup_latch_and_proofs("test-adaptive-replay");
        let caps = caps_with_device_key("test-adaptive-replay");
        let settings = adaptive_curve10(&[(5, 0, -100)]);
        let mut backend = envelope_backend(modified10(748, &[(5, 0, -110)]));
        let first = apply_vf_curve(&settings, &caps, &mut backend, &adaptive_opts());
        assert_eq!(first["ok"], true, "{first}");
        assert_eq!(backend.writes.len(), 1);

        let second = apply_vf_curve(&settings, &caps, &mut backend, &adaptive_opts());
        assert_eq!(second["ok"], true, "{second}");
        assert_eq!(
            second["perControl"]["vfCurve"]["vfDiagnostic"]["proofSource"],
            "session_replay"
        );
        assert_eq!(backend.writes.len(), 1, "same-mode replay must not re-write");

        // Wrong mode: a bounded apply of the same request must not replay
        // the adaptive proof. It fresh-writes; the read-back is the
        // already-resolved -110 curve it captured as pre-LIVE, so the
        // edit is ignored relative to that live curve and refused —
        // nothing is falsely accepted through the wrong mode.
        let bounded_settings = curve10(748, &[(5, 0, -100)]);
        backend.restore_after = Some(modified10(748, &[(5, 0, -110)]));
        let wrong = apply_vf_curve(&bounded_settings, &caps, &mut backend, &opts(true));
        assert_eq!(wrong["ok"], false, "{wrong}");
        assert_eq!(
            wrong["perControl"]["vfCurve"]["vfDiagnostic"]["code"], "VF_IGNORED_EDIT",
            "{wrong}"
        );
        assert!(backend.writes.len() > 1, "{wrong}");
        assert_ne!(
            wrong["perControl"]["vfCurve"]["vfDiagnostic"]["proofSource"],
            "session_replay"
        );
    }

    #[test]
    fn exact_absolute_readback_still_requires_a_coherent_stock_bracket() {
        let requested = modified10(748, &[(5, 0, -100)]);
        let mut backend = envelope_backend(requested);
        let mut incoherent = stock10(748);
        incoherent[5].1 += 10;
        backend.stock_queue = vec![stock10(748), stock10(748), stock10(748), incoherent];
        let result = apply_vf_curve(
            &curve10(748, &[(5, 0, -100)]),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(backend.writes.len(), 2, "rejected exact write must roll back");
    }

    #[test]
    fn cleanup_latch_blocks_then_verified_reset_clears() {
        let _serial = lock_stores();
        clear_cleanup_latch_and_proofs("test-latch");
        let mut backend = envelope_backend(modified10(748, &[(5, 5, -100)]));
        backend.restore_after = Some(modified10(748, &[(5, 0, -100)]));
        let settings = curve10(748, &[(5, 0, -100)]);
        let caps = caps_with_device_key("test-latch");
        let rejected = apply_vf_curve(&settings, &caps, &mut backend, &opts(true));
        assert_eq!(rejected["ok"], false, "{rejected}");
        assert_eq!(
            rejected["perControl"]["vfCurve"]["errorCode"],
            "cleanup-pending"
        );
        let writes_after_latch = backend.writes.len();
        let blocked = apply_vf_curve(&settings, &caps, &mut backend, &opts(true));
        assert_eq!(blocked["ok"], false, "{blocked}");
        assert_eq!(
            blocked["perControl"]["vfCurve"]["vfDiagnostic"]["code"],
            "VF_CLEANUP_PENDING"
        );
        assert_eq!(backend.writes.len(), writes_after_latch);

        backend.after = Some(stock10(748));
        backend.live = stock10(748);
        backend.restore_after = Some(stock10(748));
        let mut reset_settings = curve10(748, &[]);
        reset_settings["vfCurveResetToDefault"] = json!(true);
        let reset = apply_vf_curve(&reset_settings, &caps, &mut backend, &opts(true));
        assert_eq!(reset["ok"], true, "{reset}");
        let after_clear = apply_vf_curve(&settings, &caps, &mut backend, &opts(true));
        assert_ne!(
            after_clear["perControl"]["vfCurve"]["vfDiagnostic"]["code"], "VF_CLEANUP_PENDING",
            "{after_clear}"
        );
    }

    #[test]
    fn exact_branch_diagnostic_is_labeled_exact_despite_translation() {
        let _serial = lock_stores();
        let requested = modified10(748, &[(5, 0, -100)]);
        let mut backend = envelope_backend(requested);
        backend.stock_queue = vec![stock10(748), stock10(748), stock10(748), stock10(885)];
        let result = apply_vf_curve(
            &curve10(748, &[(5, 0, -100)]),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(
            result["perControl"]["vfCurve"]["vfDiagnostic"]["code"],
            "VF_ACCEPTED_EXACT"
        );
    }

    #[test]
    fn vf_diagnostic_bounds_are_enforced_by_construction() {
        let mut diagnostic = VfDiagnostic::new(&"X".repeat(100));
        assert_eq!(diagnostic.code.len(), 64);
        for i in 0..80 {
            diagnostic.push_flag(format!("FLAG-{i}-{}", "y".repeat(80)));
        }
        diagnostic.push_flag("FLAG-0".to_string());
        assert!(diagnostic.flags.len() <= 64);
        assert!(diagnostic.flags.iter().all(|f| f.chars().count() <= 64));
        let mut deduped = diagnostic.flags.clone();
        deduped.sort();
        deduped.dedup();
        assert_eq!(deduped.len(), diagnostic.flags.len());
        diagnostic.set_points(
            (0..15)
                .map(|idx| VfDiagnosticPoint {
                    idx,
                    req_norm_f_mhz: 0,
                    req_norm_v_mv: 0,
                    eff_norm_f_mhz: 0,
                    eff_norm_v_mv: 0,
                    delta_f_mhz: 0,
                    delta_v_mv: 0,
                    tolerance_f_mhz: 10,
                    tolerance_v_mv: 1,
                })
                .collect(),
        );
        assert_eq!(diagnostic.points.len(), 10);
        diagnostic.set_verify_reason("r".repeat(300));
        assert_eq!(diagnostic.verify_reason.chars().count(), 256);
    }

    #[test]
    fn latched_reset_writes_once_then_clears_on_verified_stock() {
        let _serial = lock_stores();
        clear_cleanup_latch_and_proofs("test-latch-reset-write");
        let key = "test-latch-reset-write";
        set_cleanup_latch(key);
        let mut backend = envelope_backend(stock10(748));
        backend.live = modified10(748, &[(5, 0, -100)]);
        backend.restore_after = Some(stock10(748));
        let mut reset_settings = curve10(748, &[]);
        reset_settings["vfCurveResetToDefault"] = json!(true);
        let result = apply_vf_curve(
            &reset_settings,
            &caps_with_device_key(key),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(
            backend.writes.len(),
            1,
            "exactly one stock setter while latched"
        );
        assert!(
            !cleanup_latched(key),
            "verified stock recovery must clear the latch"
        );
        let after_clear = apply_vf_curve(
            &curve10(748, &[(5, 0, -100)]),
            &caps_with_device_key(key),
            &mut backend,
            &opts(true),
        );
        assert_ne!(
            after_clear["perControl"]["vfCurve"]["vfDiagnostic"]["code"], "VF_CLEANUP_PENDING",
            "{after_clear}"
        );
    }

    #[test]
    fn latched_reset_write_failure_retains_latch() {
        let _serial = lock_stores();
        clear_cleanup_latch_and_proofs("test-latch-reset-fail");
        let key = "test-latch-reset-fail";
        set_cleanup_latch(key);
        let mut backend = envelope_backend(stock10(748));
        backend.live = modified10(748, &[(5, 0, -100)]);
        backend.set_result = 0x4400_0004;
        let mut reset_settings = curve10(748, &[]);
        reset_settings["vfCurveResetToDefault"] = json!(true);
        let result = apply_vf_curve(
            &reset_settings,
            &caps_with_device_key(key),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], false, "{result}");
        assert!(cleanup_latched(key), "setter failure must retain the latch");
        let writes = backend.writes.len();
        let blocked = apply_vf_curve(
            &curve10(748, &[(5, 0, -100)]),
            &caps_with_device_key(key),
            &mut backend,
            &opts(true),
        );
        assert_eq!(
            blocked["perControl"]["vfCurve"]["vfDiagnostic"]["code"],
            "VF_CLEANUP_PENDING"
        );
        assert_eq!(backend.writes.len(), writes);
    }

    #[test]
    fn latched_reset_verify_mismatch_retains_latch() {
        let _serial = lock_stores();
        clear_cleanup_latch_and_proofs("test-latch-reset-verify");
        let key = "test-latch-reset-verify";
        set_cleanup_latch(key);
        let mut backend = envelope_backend(modified10(748, &[(5, 0, -100)]));
        backend.live = modified10(748, &[(5, 0, -100)]);
        backend.restore_after = Some(stock10(748));
        let mut reset_settings = curve10(748, &[]);
        reset_settings["vfCurveResetToDefault"] = json!(true);
        let result = apply_vf_curve(
            &reset_settings,
            &caps_with_device_key(key),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], false, "{result}");
        assert!(cleanup_latched(key), "verify failure must retain the latch");
        let entry = &result["perControl"]["vfCurve"];
        assert_eq!(entry["cleanupPending"], true, "{result}");
        assert_eq!(entry["deviceKey"], json!(key), "{result}");
        let writes = backend.writes.len();
        let blocked = apply_vf_curve(
            &curve10(748, &[(5, 0, -100)]),
            &caps_with_device_key(key),
            &mut backend,
            &opts(true),
        );
        assert_eq!(
            blocked["perControl"]["vfCurve"]["vfDiagnostic"]["code"],
            "VF_CLEANUP_PENDING"
        );
        assert_eq!(backend.writes.len(), writes);
    }

    #[test]
    fn exact_incoherent_bracket_rollback_origin_shifted_verifies_without_latch() {
        let _serial = lock_stores();
        let key = "test-ac1-exact-origin-shift";
        clear_cleanup_latch_and_proofs(key);
        let requested = modified10(748, &[(5, 0, -100)]);
        let mut backend = envelope_backend(requested);
        let mut incoherent = stock10(748);
        incoherent[5].1 += 10;
        backend.stock_queue = vec![stock10(748), stock10(748), stock10(748), incoherent];
        let mut shifted = stock10(748);
        for point in &mut shifted {
            point.0 += 137;
        }
        backend.restore_after = Some(shifted);
        let result = apply_vf_curve(
            &curve10(748, &[(5, 0, -100)]),
            &caps_with_device_key(key),
            &mut backend,
            &opts(true),
        );
        let entry = &result["perControl"]["vfCurve"];
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(entry["errorCode"], "readback-unstable", "{result}");
        assert_eq!(entry["restored"], true, "{result}");
        assert_eq!(entry["cleanupPending"], false, "{result}");
        assert_eq!(entry["deviceKey"], json!(key), "{result}");
        assert_eq!(entry["vfDiagnostic"]["code"], "VF_RESIDUAL_EXCEEDS_TOLERANCE", "{result}");
        assert_eq!(entry["vfDiagnostic"]["setterCount"], 1, "{result}");
        assert_eq!(entry["vfDiagnostic"]["rollback"]["attempted"], true, "{result}");
        assert_eq!(entry["vfDiagnostic"]["rollback"]["setterCount"], 2, "{result}");
        assert_eq!(backend.writes.len(), 2, "{result}");
        assert!(!cleanup_latched(key), "normalized rollback must not latch: {result}");
    }

    #[test]
    fn ignored_edit_rollback_normalized_shape_verifies_without_latch() {
        let _serial = lock_stores();
        let key = "test-ac2-ignored-edit";
        clear_cleanup_latch_and_proofs(key);
        let pre_live = modified10(748, &[(5, 0, -110)]);
        let mut backend = envelope_backend(pre_live.clone());
        backend.live = pre_live.clone();
        let mut shifted = pre_live;
        for point in &mut shifted {
            point.0 += 50;
        }
        backend.restore_after = Some(shifted);
        let result = apply_vf_curve(
            &curve10(748, &[(5, 0, -100)]),
            &caps_with_device_key(key),
            &mut backend,
            &opts(true),
        );
        let entry = &result["perControl"]["vfCurve"];
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(entry["errorCode"], "driver-invalid-readback", "{result}");
        assert_eq!(entry["vfDiagnostic"]["code"], "VF_IGNORED_EDIT", "{result}");
        assert_eq!(entry["restored"], true, "{result}");
        assert_eq!(entry["cleanupPending"], false, "{result}");
        assert_eq!(entry["deviceKey"], json!(key), "{result}");
        assert_eq!(backend.writes.len(), 2, "{result}");
        assert!(!cleanup_latched(key), "normalized rollback must not latch: {result}");
    }

    #[test]
    fn verify_stock_recovery_tolerates_origin_shift_and_one_mv_residual_only() {
        let range: VfCurveRange =
            serde_json::from_value(caps()["vfCurveRange"].clone()).unwrap();
        for live in [
            modified10(885, &[(5, 1, 0)]),
            modified10(749, &[(5, 1, 0)]),
            modified10(898, &[]),
        ] {
            let mut backend = envelope_backend(live.clone());
            backend.live = live;
            assert!(
                verify_stock_recovery(&mut backend, &range),
                "uniform origin shift within tolerance with at most 1 mV residual must prove stock"
            );
        }
        for live in [
            modified10(899, &[]),
            modified10(885, &[(5, 2, 0)]),
            modified10(885, &[(5, 0, 10)]),
        ] {
            let mut backend = envelope_backend(live.clone());
            backend.live = live;
            assert!(
                !verify_stock_recovery(&mut backend, &range),
                "shift beyond tolerance, shape residual beyond 1 mV, or a frequency mismatch must not prove stock"
            );
        }
    }

    #[test]
    fn stock_recovery_requires_sub_mv_core_offsets() {
        let range: VfCurveRange =
            serde_json::from_value(caps()["vfCurveRange"].clone()).unwrap();
        let mut noisy = envelope_backend(stock10(748));
        noisy.offsets = (0.0, 0.0005);
        assert!(
            verify_stock_recovery(&mut noisy, &range),
            "sub-grid read noise must not block a stock proof"
        );
        let mut one_mv = envelope_backend(stock10(748));
        one_mv.offsets = (0.0, 0.001);
        assert!(
            !verify_stock_recovery(&mut one_mv, &range),
            "a full 1 mV offset is active, not noise"
        );
    }

    #[test]
    fn latched_reset_origin_shifted_stock_clears_and_stamps_envelope() {
        let _serial = lock_stores();
        let key = "test-ac3-latched-reset-origin";
        clear_cleanup_latch_and_proofs(key);
        set_cleanup_latch(key);
        let mut backend = envelope_backend(modified10(885, &[]));
        backend.live = modified10(748, &[(5, 0, -100)]);
        backend.stock_queue = vec![
            stock10(748),
            stock10(748),
            stock10(748),
            stock10(748),
            stock10(885),
            stock10(885),
        ];
        let mut reset_settings = curve10(748, &[]);
        reset_settings["vfCurveResetToDefault"] = json!(true);
        let result = apply_vf_curve(
            &reset_settings,
            &caps_with_device_key(key),
            &mut backend,
            &opts(true),
        );
        let entry = &result["perControl"]["vfCurve"];
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(entry["deviceKey"], json!(key), "{result}");
        assert_eq!(entry["cleanupPending"], false, "{result}");
        assert_eq!(backend.writes.len(), 1, "{result}");
        assert!(
            !cleanup_latched(key),
            "verified origin-shifted stock recovery must clear the latch: {result}"
        );
    }
}
