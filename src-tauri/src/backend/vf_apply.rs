//! Native VF curve write core (mock-verified first slice).
//! Validates the canonical curve, requires the driver's current point count,
//! refuses active core offsets, writes once, and verifies the LIVE read-back.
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
}
impl Default for VfVerifyOptions {
    fn default() -> Self {
        Self {
            max_attempts: 21,
            quorum: 15,
            poll_ms: 100,
            driver_authoritative: false,
            search_admission: false,
        }
    }
}

/// The search adoption allowance: per-point and top, in MHz.
pub const VF_SEARCH_ADOPTION_MHZ: i64 = 50;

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

fn proof_key(device_key: &str, scalar_key: &str, request_key: &str) -> String {
    format!("{device_key}|{scalar_key}|{request_key}")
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
    reset: bool,
) {
    if device_key.is_empty() {
        return;
    }
    if reset {
        invalidate_proofs_for_device(device_key);
        return;
    }
    if let Some(proven) = proven_for(prepared, stock, effective) {
        let key = proof_key(device_key, scalar_key, &proven.request);
        lock(session_proofs()).insert(
            key,
            SessionProof {
                effective: proven.live,
                source: proven.source,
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

fn voltage_translation_mv(from: &[VfCurvePoint], to: &[VfCurvePoint]) -> Option<i64> {
    if from.len() != to.len() {
        return None;
    }
    let delta = mv_i64(to.first()?).checked_sub(mv_i64(from.first()?))?;
    from.iter()
        .zip(to)
        .all(|(a, b)| mv_i64(a).checked_add(delta) == Some(mv_i64(b)))
        .then_some(delta)
}

fn verify_stock_recovery(backend: &mut dyn VfBackend, range: &VfCurveRange) -> bool {
    for _ in 0..2 {
        let Ok(stock_before) = backend.read_stock() else {
            return false;
        };
        let Ok(live) = backend.read_live() else {
            return false;
        };
        let Ok(stock_after) = backend.read_stock() else {
            return false;
        };
        let Ok((frequency, voltage)) = backend.read_offsets() else {
            return false;
        };
        if frequency.abs() > OFFSET_ACTIVE_EPSILON || voltage.abs() > OFFSET_ACTIVE_EPSILON {
            return false;
        }
        let before = canonical(&stock_before);
        let after = canonical(&stock_after);
        let live_points = canonical(&live);
        if !is_valid_native_vf_curve(Some(&before), range)
            || !is_valid_native_vf_curve(Some(&after), range)
            || uniform_translation_mv(&before, &after).is_none()
            || live_points.len() != before.len()
            || !live_points
                .iter()
                .zip(&before)
                .all(|(a, b)| a.freq_mhz == b.freq_mhz)
            || voltage_translation_mv(&before, &live_points).is_none()
        {
            return false;
        }
    }
    true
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
    if stock_at_apply.len() != prepared.len()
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
    let bracket_ok = is_valid_native_vf_curve(Some(stock_before), range)
        && is_valid_native_vf_curve(Some(stock_after), range)
        && uniform_translation_mv(stock_before, stock_after).is_some();
    let mut points = Vec::with_capacity(prepared.len());
    for index in 0..prepared.len() {
        let req_f = mh_i64(&prepared[index]) - mh_i64(&stock_at_apply[index]);
        let req_v = mv_i64(&prepared[index]) - mv_i64(&stock_at_apply[index]);
        let eff_f = mh_i64(&effective[index]) - mh_i64(&stock_after[index]);
        let eff_v = mv_i64(&effective[index]) - mv_i64(&stock_after[index]);
        let upward = req_f > 0 || req_v > 0;
        points.push(VfDiagnosticPoint {
            idx: index,
            req_norm_f_mhz: req_f,
            req_norm_v_mv: req_v,
            eff_norm_f_mhz: eff_f,
            eff_norm_v_mv: eff_v,
            delta_f_mhz: eff_f - req_f,
            delta_v_mv: eff_v - req_v,
            tolerance_f_mhz: if upward { 0 } else { 10 },
            tolerance_v_mv: if upward { 0 } else { 1 },
        });
    }
    let reject = |code: &'static str, reason: String| EnvelopeOutcome {
        code,
        accept: false,
        flags: Vec::new(),
        points: points.clone(),
        verify_reason: reason,
    };
    if !bracket_ok {
        return reject(
            "VF_RESIDUAL_EXCEEDS_TOLERANCE",
            "stock-bracket-incoherent".to_string(),
        );
    }
    let common_req_v = points.get(1).map(|p| p.req_norm_v_mv).unwrap_or(0);
    for point in &points {
        if matches!(point.idx, 0 | 8 | 9)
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
    if points.iter().any(|p| {
        (p.req_norm_f_mhz > 0 || p.req_norm_v_mv > 0) && (p.delta_f_mhz != 0 || p.delta_v_mv != 0)
    }) {
        return reject(
            "VF_REFUSED_UPWARD",
            "upward point normalized residual".to_string(),
        );
    }
    if points
        .iter()
        .any(|p| p.req_norm_f_mhz == 0 && p.req_norm_v_mv == 0 && p.delta_f_mhz > 0)
    {
        return reject(
            "VF_REFUSED_UPWARD",
            "unedited point frequency above requested".to_string(),
        );
    }
    let mut flags = Vec::new();
    for point in &points {
        if point.req_norm_f_mhz == 0
            && point.req_norm_v_mv == 0
            && (point.delta_f_mhz != 0 || point.delta_v_mv != 0)
        {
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
}

fn fail(error_code: &str, message: impl Into<String>) -> Value {
    json!({"ok": false, "perControl": {"vfCurve": {
        "ok": false, "errorCode": error_code, "message": message.into(),
    }}})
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
/// proven order is: zero offsets -> write curve -> re-apply the stored offsets,
/// verifying each read-back. Every failure path attempts to put the original
/// curve/offsets back and returns an error envelope, so the profile is never
/// committed from a partial bracket.
pub fn apply_vf_curve_with_offsets(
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
        return json!({"ok": false, "perControl": {
            "vfCurve": {"ok": false, "errorCode": "dependency-failed",
                "message": "The core offsets could not be zeroed before the legacy VF curve. No profile settings were written."},
            "gpuFreqOffsetMhz": zero["perControl"]["gpuFreqOffsetMhz"].clone(),
            "gpuVoltOffsetV": zero["perControl"]["gpuVoltOffsetV"].clone(),
        }});
    }
    let mut curve_settings = settings.clone();
    if let Some(map) = curve_settings.as_object_mut() {
        map.remove("gpuFreqOffsetMhz");
        map.remove("gpuVoltOffsetV");
    }
    let curve = apply_vf_curve(&curve_settings, caps, backend, options);
    let restore = apply_offsets(
        requested_frequency.unwrap_or(original_frequency),
        requested_voltage.unwrap_or(original_voltage),
    );
    if curve.get("ok") != Some(&Value::Bool(true)) {
        return json!({"ok": false, "perControl": {
            "vfCurve": curve["perControl"]["vfCurve"].clone(),
            "gpuFreqOffsetMhz": restore["perControl"]["gpuFreqOffsetMhz"].clone(),
            "gpuVoltOffsetV": restore["perControl"]["gpuVoltOffsetV"].clone(),
        }});
    }
    if !scalar_controls_ok(&restore) {
        // The curve write succeeded and was verified; only the offset restore
        // is unproven. Name that residual state instead of a bare dependency
        // error, and never report the profile as committed.
        return json!({"ok": false, "stateMayHaveChanged": true, "perControl": {
            "vfCurve": {
                "ok": false, "errorCode": "cleanup-pending",
                "stateMayHaveChanged": true, "silentNoop": false,
                "residualState": {"vfCurve": "applied", "coreOffsets": "unverified"},
                "message": "The legacy VF curve was written and verified, but the stored core offsets did not read back. The curve stays applied and the core offsets are unverified; re-apply the offsets or reset the GPU before another write.",
            },
            "gpuFreqOffsetMhz": restore["perControl"]["gpuFreqOffsetMhz"].clone(),
            "gpuVoltOffsetV": restore["perControl"]["gpuVoltOffsetV"].clone(),
        }});
    }
    json!({"ok": true, "perControl": {
        "vfCurve": curve["perControl"]["vfCurve"].clone(),
        "gpuFreqOffsetMhz": restore["perControl"]["gpuFreqOffsetMhz"].clone(),
        "gpuVoltOffsetV": restore["perControl"]["gpuVoltOffsetV"].clone(),
    }})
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
        let shift = i64::from(fresh[0].0) - i64::from(self.stock[0].0);
        let mut target = Vec::with_capacity(fresh.len());
        for ((&(v, f), &(old_v, old_f)), &(live_v, live_f)) in
            fresh.iter().zip(self.stock).zip(self.live)
        {
            // Equal signed deltas at every index also prove identical spacing.
            if f != old_f || i64::from(v) - i64::from(old_v) != shift {
                return None;
            }
            target.push((restore_mv(v, live_v, old_v)?, live_f));
        }
        prepare_vf_curve_for_driver(&canonical(&target), self.range)?;
        Some(target)
    }

    fn fresh_target(&self, backend: &mut dyn VfBackend) -> Option<(NativeCurve, bool)> {
        if backend.read_offsets().ok()? != self.offsets {
            return None;
        }
        let stock = backend.read_stock().ok()?;
        let target = self.target(&stock)?;
        if backend.read_offsets().ok()? != self.offsets || backend.read_stock().ok()? != stock {
            return None;
        }
        Some((target, stock == self.stock))
    }

    fn verify(
        &self,
        backend: &mut dyn VfBackend,
        options: &VfVerifyOptions,
        unchanged: bool,
        residual: &mut Option<NativeCurve>,
    ) -> bool {
        let offsets = backend.read_offsets();
        let stock = backend.read_stock();
        // Unlike admission, a rollback quorum must agree in absolute coordinates.
        // Keep the last observed LIVE even if another getter invalidates the proof.
        let quorum = options.quorum.clamp(1, options.max_attempts.max(1)).max(2);
        for index in 0..quorum {
            if index != 0 && options.poll_ms != 0 {
                std::thread::sleep(std::time::Duration::from_millis(options.poll_ms));
            }
            let Ok(points) = backend.read_live() else {
                return false;
            };
            let unstable = residual
                .as_ref()
                .is_some_and(|previous| previous != &points);
            *residual = Some(points);
            if unstable {
                return false;
            }
        }
        let (Ok(stock), Some(points)) = (stock, residual.as_ref()) else {
            return false;
        };
        if offsets != Ok(self.offsets)
            || backend.read_stock().as_ref() != Ok(&stock)
            || backend.read_offsets() != Ok(self.offsets)
            || !is_valid_native_vf_curve(Some(&canonical(points)), self.range)
        {
            return false;
        }
        let Some(expected) = self.target(&stock) else {
            return false;
        };
        if points == &expected {
            return true;
        }
        // The legacy 1 mV allowance applies only if neither grid moved.
        if !unchanged || stock != self.stock || points.len() != expected.len() {
            return false;
        }
        let delta = i64::from(points[0].0) - i64::from(expected[0].0);
        delta.abs() == 1
            && points
                .iter()
                .zip(expected)
                .all(|(&(v, f), (want_v, want_f))| {
                    f == want_f && i64::from(v) - i64::from(want_v) == delta
                })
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
    let restored = if let Some((target, unchanged)) = capture.fresh_target(backend) {
        let status = backend.write_curve(&target);
        set_result = Some(status);
        capture.verify(backend, options, unchanged, &mut residual) && status == 0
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

/// Apply one custom VF curve. Returns `{ok, perControl:{vfCurve:...}}`.
pub fn apply_vf_curve(
    settings: &Value,
    caps: &Value,
    backend: &mut dyn VfBackend,
    options: &VfVerifyOptions,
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

    let offsets = match backend.read_offsets() {
        Ok((frequency, voltage)) if frequency.abs() <= OFFSET_ACTIVE_EPSILON && voltage.abs() <= OFFSET_ACTIVE_EPSILON => (frequency, voltage),
        Ok(_) => return fail("dependency-failed", "Reset the GPU core frequency and voltage offsets to zero before applying a custom VF curve. The driver uses both controls on the same tuning surface."),
        Err(_) => return fail("dependency-failed", "The active GPU core offsets could not be read, so the VF curve was not written. Verify both core offsets before applying a curve."),
    };
    let device_key = device_key_for(&caps);
    let scalar_key = scalar_key_for(settings, offsets);
    let stock = match backend.read_stock() {
        Ok(points) => points,
        Err(result) => {
            return fail(
                igcl_error_code(result).unwrap_or("readback-unverified"),
                "the driver STOCK VF curve could not be read",
            )
        }
    };
    let live = match backend.read_live() {
        Ok(points) => points,
        Err(result) => {
            return fail(
                igcl_error_code(result).unwrap_or("readback-unverified"),
                "the driver LIVE VF curve could not be read",
            )
        }
    };
    if stock.len() != prepared.len() {
        return fail("out-of-range", format!(
            "Battlemage requires the driver's current {}-point simplified VF table; point count cannot be changed",
            stock.len()));
    }
    let stock_canonical = canonical(&stock);
    let live_canonical = canonical(&live);
    if !is_valid_native_vf_curve(Some(&stock_canonical), &range)
        || !is_valid_native_vf_curve(Some(&live_canonical), &range)
    {
        return fail(
            "io-failed",
            "the driver returned an invalid simplified VF curve shape; no change was written",
        );
    }
    if live.len() != prepared.len() {
        return fail("readback-unverified", "the current LIVE VF curve does not match the requested point count; no curve write was sent");
    }
    let mut voltage_only_shift = false;
    let reset = settings.get("vfCurveResetToDefault") == Some(&Value::Bool(true));
    if settings.get("vfCurveResetToDefault").is_some() && !reset {
        return fail("invalid-argument", "VF reset intent must be true");
    }
    if reset && settings.get("vfCurveBaseline").is_some() {
        return fail(
            "invalid-argument",
            "VF reset and baseline cannot be combined",
        );
    }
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
            return fail(
                "readback-unstable",
                "the VF baseline no longer matches the current LIVE curve; no write was sent",
            );
        }
        let Some(rebased) =
            rebase_vf_curve_to_reference(&curve, &reference, &live_canonical, &range)
        else {
            return fail(
                "out-of-range",
                "the rebased VF curve is outside the driver range or grid",
            );
        };
        voltage_only_shift =
            uniform_voltage_shift_mv(&curve, &reference).is_some_and(|shift| shift != 0);
        prepared = rebased;
    }
    // Offsets and STOCK bracket two exact LIVE reads on this bound adapter.
    if backend.read_live().as_ref() != Ok(&live)
        || backend.read_stock().as_ref() != Ok(&stock)
        || backend.read_offsets() != Ok(offsets)
    {
        return fail(
            "readback-unstable",
            "The VF capture or core offsets changed; no curve write was sent.",
        );
    }
    let capture = VfCapture {
        stock: &stock,
        live: &live,
        offsets,
        range: &range,
    };
    let mut latched_reset_pending_clear = false;
    if cleanup_latched(&device_key) {
        if reset {
            if verify_stock_recovery(backend, &range) {
                clear_cleanup_latch_and_proofs(&device_key);
            } else {
                // Non-stock LIVE needs the stock write itself to recover;
                // allow this one reset-intent setter and clear only after
                // post-write verification plus the double-bracket proof.
                latched_reset_pending_clear = true;
            }
        } else {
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
    }
    if same_vf_curve(Some(&prepared), Some(&live_canonical), 0.0, 0.0)
        || (reset && uniform_voltage_shift_mv(&prepared, &live_canonical).is_some())
    {
        return json!({"ok": true, "perControl": {"vfCurve": {
            "ok": true, "readBackEqual": true, "normalized": false,
            "activationVerdict": VF_VERDICT_EXACT,
            "frequencyDeltas": vec![0_i64; live_canonical.len()],
            "maxFrequencyDeltaMhz": 0,
            "readBackCurve": curve_json(&live_canonical),
        }}});
    }

    if !reset {
        if let Some(proven) = proven_for(&prepared, &stock_canonical, &live_canonical) {
            let key = proof_key(&device_key, &scalar_key, &proven.request);
            let stored = lock(session_proofs()).get(&key).cloned();
            if let Some(stored) = stored {
                if stored.effective == proven.live {
                    let replay_outcome = envelope_verdict(
                        &prepared,
                        &stock_canonical,
                        &live_canonical,
                        &stock_canonical,
                        &stock_canonical,
                        &range,
                    );
                    let exact_norm = proven.live == proven.request;
                    let mut diagnostic = VfDiagnostic::new(if exact_norm {
                        "VF_ACCEPTED_EXACT"
                    } else {
                        "VF_ACCEPTED_NORMALIZED"
                    });
                    diagnostic.set_points(replay_outcome.points);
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
                        "normalized": !exact_norm,
                        "driverAdjusted": false, "silentNoop": false,
                        "activationVerdict": if exact_norm { VF_VERDICT_EXACT } else { VF_VERDICT_SMALL },
                        "frequencyDeltas": freq_deltas,
                        "maxFrequencyDeltaMhz": max_abs,
                        "originDriftMv": 0,
                        "readBackCurve": curve_json(&live_canonical),
                        "vfDiagnostic": diagnostic,
                    }}});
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
    if voltage_only_shift && shape_key(&after) != shape_key(&prepared) {
        return restore_previous_curve(
            backend, &capture, &device_key, Some(&after), options, "driver-invalid-readback",
            "A voltage-only shift returned a read-back with different frequencies or a different relative curve shape; the curve was not accepted.".to_owned(),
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
            let outcome = envelope_verdict(
                &prepared,
                &stock_canonical,
                &after,
                &stock_before_verify,
                &stock_after_verify,
                &range,
            );
            let mut diagnostic = VfDiagnostic::new(outcome.code);
            diagnostic.set_points(outcome.points);
            for flag in outcome.flags {
                diagnostic.push_flag(flag);
            }
            diagnostic.setter_count = 1;
            diagnostic.code = "VF_ACCEPTED_EXACT".to_string();
            record_proof_acceptance(
                &device_key,
                &scalar_key,
                &prepared,
                &stock_canonical,
                &after,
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
            Some(envelope_verdict(
                &prepared,
                &stock_canonical,
                &after,
                &stock_before_verify,
                &stock_after_verify,
                &range,
            ))
        } else {
            None
        };
        if shape_key(&after) == shape_key(&live_canonical)
            && !voltage_only_change
            && envelope_outcome
                .as_ref()
                .map(|outcome| outcome.code != "VF_PLATEAU_CLAMPED")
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
            "VF_PLATEAU_CLAMPED" => "driver-invalid-readback",
            _ => "readback-unstable",
        };
        let cause = match outcome.code {
            "VF_REFUSED_UPWARD" => {
                "The driver returned a point above the requested normalized curve; the profile was not activated.".to_owned()
            }
            "VF_PLATEAU_CLAMPED" => {
                "The driver clamped a plateau edit to STOCK; the profile was not activated.".to_owned()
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
        }
    }

    fn search_opts() -> VfVerifyOptions {
        VfVerifyOptions {
            max_attempts: 3,
            quorum: 2,
            poll_ms: 0,
            driver_authoritative: true,
            search_admission: true,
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
    fn a_small_normalization_is_committable() {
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
        assert_eq!(result["ok"], true);
        assert_eq!(
            result["perControl"]["vfCurve"]["activationVerdict"],
            "normalized-small"
        );
        assert_eq!(
            result["perControl"]["vfCurve"]["maxFrequencyDeltaMhz"],
            json!(10)
        );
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
        fault: Option<(usize, usize, usize)>,
        reads: [[usize; 3]; 3],
        writes: Vec<Grid>,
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
                fault: None,
                reads: [[0; 3]; 3],
                writes: vec![],
                restore_status: 0,
            }
        }

        fn read(&mut self, kind: usize) -> bool {
            let phase = self.writes.len();
            self.reads[phase][kind] += 1;
            assert!(self.reads[phase][kind] <= 6);
            self.fault == Some((phase, kind, self.reads[phase][kind]))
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
    }

    impl VfBackend for Script {
        fn read_stock(&mut self) -> Result<Grid, u32> {
            let mut grid = self.stock[self.writes.len()].clone();
            if self.read(0) {
                grid[1].0 += 1;
            }
            if grid.is_empty() {
                Err(77)
            } else {
                Ok(grid)
            }
        }
        fn read_live(&mut self) -> Result<Grid, u32> {
            let mut grid = self.live[self.writes.len()].clone();
            if self.read(1) {
                for p in &mut grid {
                    p.0 += 1;
                }
            }
            if grid.is_empty() {
                Err(78)
            } else {
                Ok(grid)
            }
        }
        fn read_offsets(&mut self) -> Result<(f64, f64), u32> {
            Ok((0.0, if self.read(2) { 0.0005 } else { 0.0 }))
        }
        fn write_curve(&mut self, points: &[(u32, u32)]) -> u32 {
            assert!(self.writes.len() < 2);
            self.writes.push(points.to_vec());
            if self.writes.len() == 2 {
                self.restore_status
            } else {
                0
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
    fn rollback_refuses_incoherent_capture_and_brackets() {
        for kind in 0..3 {
            let mut s = Script::new(670, 807, 807);
            s.fault = Some((0, kind, 2));
            s.reject();
            assert!(s.writes.is_empty());
        }
        for phase in 1..=2 {
            for kind in 0..3 {
                if phase == 1 && kind == 1 {
                    continue;
                }
                let mut s = Script::new(670, 807, 807);
                s.fault = Some((phase, kind, if phase == 1 && kind == 0 { 4 } else { 2 }));
                s.pending(phase == 2);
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
                s.pending(phase == 2);
            }
        }
    }

    #[test]
    fn rollback_requires_exact_relative_restore_or_ordinary_one_mv() {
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
            s.pending(true);
        }
        let mut s = Script::new(670, 670, 670);
        s.live[2] = b580(671, true);
        assert_eq!(s.reject()["restored"], true);
        let mut moved = Script::new(670, 807, 670);
        moved.live[2] = b580(671, true);
        moved.pending(true);
        for v in [672, 807] {
            let mut s = Script::new(670, 670, 670);
            s.live[2] = b580(v, true);
            s.pending(true);
        }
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
    fn envelope_spill_and_small_residuals_accept() {
        let mut backend = envelope_backend(modified10(748, &[(4, 0, -10), (5, 0, -90)]));
        let result = apply_vf_curve(
            &curve10(748, &[(5, 0, -100)]),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], true, "{result}");
        let flags = result["perControl"]["vfCurve"]["vfDiagnostic"]["flags"]
            .as_array()
            .unwrap();
        assert!(
            flags
                .iter()
                .any(|f| f.as_str().unwrap().contains("VF_NEIGHBOR_SPILL")),
            "{flags:?}"
        );

        let mut backend = envelope_backend(modified10(748, &[(2, 0, -70)]));
        let result = apply_vf_curve(
            &curve10(748, &[(2, 0, -80)]),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(backend.writes.len(), 1);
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
    fn envelope_upward_points_require_exact() {
        let mut backend = envelope_backend(modified10(748, &[(5, 0, 50)]));
        let result = apply_vf_curve(
            &curve10(748, &[(5, 0, 50)]),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(backend.writes.len(), 1);

        let mut backend = envelope_backend(modified10(748, &[(5, 0, 40)]));
        let result = apply_vf_curve(
            &curve10(748, &[(5, 0, 50)]),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(
            result["perControl"]["vfCurve"]["vfDiagnostic"]["code"], "VF_REFUSED_UPWARD",
            "{result}"
        );
        assert_eq!(backend.writes.len(), 2);

        let mut backend = envelope_backend(modified10(748, &[(5, 0, 60)]));
        let result = apply_vf_curve(
            &curve10(748, &[(5, 0, 50)]),
            &caps(),
            &mut backend,
            &opts(true),
        );
        assert_eq!(
            result["perControl"]["vfCurve"]["vfDiagnostic"]["code"], "VF_REFUSED_UPWARD",
            "{result}"
        );
        assert_eq!(backend.writes.len(), 2);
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
}
