//! Mock featureset loading + validation, the Rust port of
//! `src/main/backend/featuresets.js`.
//!
//! The featureset JSON is the mock's device source of truth: controls,
//! ranges, fan config, telemetry bases and identity all come from it. The
//! acceptance rules here MUST match the JS loader exactly (the goldens were
//! captured through it), and a missing or malformed fixture degrades with a
//! warning to the first loadable file or the explicit no-device state -
//! never a panic.

use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

pub const DEFAULT_FEATURESET_ID: &str = "b580";
pub const NO_DEVICE_FEATURESET_ID: &str = "__no-device__";

/// Canonical scalar-control key for a control name.
pub const CONTROL_TO_CANONICAL: &[(&str, &str)] = &[
    ("gpuFreqOffset", "gpuFreqOffsetMhz"),
    ("gpuVoltOffset", "gpuVoltOffsetV"),
    ("powerLimit", "powerLimitW"),
    ("tempLimit", "tempLimitC"),
    ("vramFreqOffset", "vramFreqOffsetGts"),
    ("vramVoltOffset", "vramVoltOffsetV"),
];
const RANGELESS_CONTROLS: &[&str] = &["gpuLock", "vfCurve"];

/// One validated featureset. Kept as the original JSON object plus a few
/// typed accessors so optional fields stay absent exactly like the JS object.
#[derive(Clone, Debug)]
pub struct Featureset {
    raw: Value,
    pub no_device: bool,
}

fn is_finite_number(value: Option<&Value>) -> bool {
    value.and_then(Value::as_f64).is_some_and(f64::is_finite)
}

fn non_empty_string(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| !text.trim().is_empty())
}

/// Structural validation of one featureset object. Returns the validated
/// object unchanged (the JS contract) or a clear error message.
pub fn validate_featureset(raw: Value, expected_id: Option<&str>) -> Result<Value, String> {
    let Some(object) = raw.as_object() else {
        return Err("featureset must be a JSON object".into());
    };
    let id = object.get("id");
    if let Some(expected) = expected_id {
        if id.and_then(Value::as_str) != Some(expected) {
            return Err(format!(
                "featureset id '{}' does not match the file '{}'",
                id.and_then(Value::as_str).unwrap_or("undefined"),
                expected,
            ));
        }
    }
    if !non_empty_string(id) {
        return Err("featureset id must be a non-empty string".into());
    }
    let id = id.and_then(Value::as_str).unwrap_or_default();
    if !non_empty_string(object.get("name")) {
        return Err(format!("featureset '{id}': name must be a non-empty string"));
    }
    if !non_empty_string(object.get("deviceName")) {
        return Err(format!("featureset '{id}': deviceName must be a non-empty string"));
    }
    if !non_empty_string(object.get("driverVersion")) {
        return Err(format!("featureset '{id}': driverVersion must be a non-empty string"));
    }
    match object.get("driverDate") {
        None | Some(Value::Null) => {}
        Some(value) if non_empty_string(Some(value)) => {}
        _ => return Err(format!("featureset '{id}': driverDate must be a non-empty string or null")),
    }
    if !object.get("numXeCores").and_then(Value::as_u64).is_some_and(|n| n > 0) {
        return Err(format!("featureset '{id}': numXeCores must be a positive integer"));
    }
    for key in ["graphicsClockMHz", "memClockMHz"] {
        if !object.get(key).and_then(Value::as_f64).is_some_and(|n| n.is_finite() && n > 0.0) {
            return Err(format!("featureset '{id}': {key} must be a positive number"));
        }
    }
    match object.get("vramBytes") {
        None | Some(Value::Null) => {}
        Some(value) if value.as_u64().is_some_and(|n| n > 0) => {}
        _ => return Err(format!("featureset '{id}': vramBytes must be a positive integer (bytes) or null")),
    }
    if !object.get("hasFan").is_some_and(Value::is_boolean) {
        return Err(format!("featureset '{id}': hasFan must be a boolean"));
    }
    if !object.get("fanCanControl").is_some_and(Value::is_boolean) {
        return Err(format!("featureset '{id}': fanCanControl must be a boolean"));
    }
    let has_fan = object.get("hasFan") == Some(&Value::Bool(true));
    let fan_can_control = object.get("fanCanControl") == Some(&Value::Bool(true));
    let fan_points = object.get("fanMaxCurvePoints").and_then(Value::as_u64);
    if fan_points.is_none() {
        return Err(format!("featureset '{id}': fanMaxCurvePoints must be a non-negative integer"));
    }
    if has_fan && fan_points == Some(0) {
        return Err(format!("featureset '{id}': fanMaxCurvePoints must be > 0 when hasFan is true"));
    }
    if !has_fan && fan_can_control {
        return Err(format!("featureset '{id}': fanCanControl must be false when hasFan is false"));
    }
    let extended_ranges = match object.get("extendedRanges") {
        Some(Value::Bool(value)) => *value,
        _ => return Err(format!("featureset '{id}': extendedRanges must be a boolean")),
    };
    if extended_ranges {
        let extended = object.get("extended");
        let positive = |key: &str| extended.and_then(|e| e.get(key)).and_then(Value::as_f64)
            .is_some_and(|n| n.is_finite() && n > 0.0);
        if !positive("plMax") || !positive("tlMax") {
            return Err(format!("featureset '{id}': extended {{plMax, tlMax}} positive numbers required when extendedRanges is true"));
        }
    }
    if let Some(vr) = object.get("vfCurveRange").filter(|v| !v.is_null()) {
        let max_points = vr.get("maxPoints").and_then(Value::as_u64);
        let valid = vr.is_object()
            && ["voltageMinV", "voltageMaxV", "freqMinMhz", "freqMaxMhz"].iter().all(|key| is_finite_number(vr.get(*key)))
            && max_points.is_some_and(|n| n >= 2)
            && vr["voltageMinV"].as_f64() < vr["voltageMaxV"].as_f64()
            && vr["freqMinMhz"].as_f64() < vr["freqMaxMhz"].as_f64();
        if !valid {
            return Err(format!("featureset '{id}': vfCurveRange is invalid"));
        }
    }
    if let Some(curve) = object.get("vfCurve").filter(|v| !v.is_null()) {
        let max_points = object.get("vfCurveRange").and_then(|vr| vr.get("maxPoints"))
            .and_then(Value::as_u64).unwrap_or(32);
        let points_valid = curve.as_array().is_some_and(|points| points.len() >= 2
            && points.len() as u64 <= max_points
            && points.iter().all(|point| is_finite_number(point.get("voltageV")) && is_finite_number(point.get("freqMhz"))));
        if !points_valid {
            return Err(format!("featureset '{id}': vfCurve is invalid"));
        }
    }
    let Some(ranges) = object.get("ranges").and_then(Value::as_object) else {
        return Err(format!("featureset '{id}': ranges must be an object"));
    };
    let canonical_to_control = |canonical: &str| CONTROL_TO_CANONICAL.iter()
        .find(|(_, key)| *key == canonical).map(|(control, _)| *control);
    for (canonical, range) in ranges {
        let Some(range) = range.as_object() else {
            return Err(format!("featureset '{id}': range '{canonical}' must be an object"));
        };
        if canonical_to_control(canonical).is_none() {
            return Err(format!("featureset '{id}': unknown range key '{canonical}'"));
        }
        if !non_empty_string(range.get("units")) {
            return Err(format!("featureset '{id}': range '{canonical}' has an invalid 'units'"));
        }
        for field in ["min", "max", "step", "default"] {
            if !is_finite_number(range.get(field)) {
                return Err(format!("featureset '{id}': range '{canonical}' has an invalid '{field}'"));
            }
        }
        let (min, max, step, default) = (
            range["min"].as_f64().unwrap_or(0.0), range["max"].as_f64().unwrap_or(0.0),
            range["step"].as_f64().unwrap_or(0.0), range["default"].as_f64().unwrap_or(0.0),
        );
        if min > max || step <= 0.0 || default < min || default > max {
            return Err(format!("featureset '{id}': range '{canonical}' must satisfy min<=default<=max and step>0"));
        }
    }
    let Some(controls) = object.get("supportedControls").and_then(Value::as_array) else {
        return Err(format!("featureset '{id}': supportedControls must be an array"));
    };
    let control_names: Vec<&str> = controls.iter().filter_map(Value::as_str).collect();
    for control in &control_names {
        let known = CONTROL_TO_CANONICAL.iter().any(|(name, _)| name == control)
            || RANGELESS_CONTROLS.contains(control);
        if !known {
            return Err(format!("featureset '{id}': unknown control '{control}'"));
        }
    }
    for canonical in ranges.keys() {
        let control = canonical_to_control(canonical).expect("range keys were validated above");
        if !control_names.contains(&control) {
            return Err(format!("featureset '{id}': range '{canonical}' is present but its control is not in supportedControls"));
        }
    }
    for (control, canonical) in CONTROL_TO_CANONICAL {
        let has_range = ranges.contains_key(*canonical);
        if control_names.contains(control) != has_range {
            return Err(format!("featureset '{id}': control '{control}' must be in supportedControls exactly when its range '{canonical}' exists"));
        }
    }
    let Some(telemetry) = object.get("telemetry").filter(|v| v.is_object()) else {
        return Err(format!("featureset '{id}': telemetry must be an object"));
    };
    for key in ["gpuClockBaseMhz", "memClockMhz", "tempCBase", "powerW"] {
        if !is_finite_number(telemetry.get(key)) {
            return Err(format!("featureset '{id}': telemetry.{key} must be a number"));
        }
    }
    let fan_rpm_ok = matches!(telemetry.get("fanRpm"), Some(Value::Null))
        || telemetry.get("fanRpm").and_then(Value::as_array)
            .is_some_and(|values| values.iter().all(|value| value.as_f64().is_some_and(f64::is_finite)));
    if !fan_rpm_ok {
        return Err(format!("featureset '{id}': telemetry.fanRpm must be a number array or null"));
    }
    if has_fan && telemetry.get("fanRpm") == Some(&Value::Null) {
        return Err(format!("featureset '{id}': telemetry.fanRpm must be an array when hasFan is true"));
    }
    for key in ["pciSubsysVendorId", "pciSubsysId"] {
        match object.get(key) {
            None | Some(Value::Null) => {}
            Some(value) if value.as_u64().is_some_and(|n| n <= 0xffff) => {}
            _ => return Err(format!("featureset '{id}': {key} must be a non-negative 16-bit integer or null")),
        }
    }
    if let Some(lock) = object.get("lockRange").filter(|v| !v.is_null()) {
        if !lock.is_object() {
            return Err(format!("featureset '{id}': lockRange must be an object or null"));
        }
        for field in ["voltMin", "voltMax", "freqMin", "freqMax"] {
            if !is_finite_number(lock.get(field)) {
                return Err(format!("featureset '{id}': lockRange.{field} must be a finite number"));
            }
        }
        if lock["voltMin"].as_f64() > lock["voltMax"].as_f64()
            || lock["freqMin"].as_f64() > lock["freqMax"].as_f64() {
            return Err(format!("featureset '{id}': lockRange must satisfy voltMin<=voltMax and freqMin<=freqMax"));
        }
    }
    Ok(raw)
}

impl Featureset {
    pub fn from_validated(raw: Value) -> Self {
        let no_device = raw.get("noDevice") == Some(&Value::Bool(true));
        Self { raw, no_device }
    }

    pub fn raw(&self) -> &Value { &self.raw }
    pub fn get(&self, key: &str) -> Option<&Value> { self.raw.get(key) }
    pub fn id(&self) -> &str { self.raw.get("id").and_then(Value::as_str).unwrap_or(NO_DEVICE_FEATURESET_ID) }
    pub fn name(&self) -> &str { self.raw.get("name").and_then(Value::as_str).unwrap_or("") }
    pub fn tag(&self) -> &str { self.raw.get("tag").and_then(Value::as_str).unwrap_or("") }
    pub fn device_name(&self) -> &str { self.raw.get("deviceName").and_then(Value::as_str).unwrap_or("") }
    pub fn driver_version(&self) -> &str { self.raw.get("driverVersion").and_then(Value::as_str).unwrap_or("") }
    pub fn driver_date(&self) -> Option<&Value> { self.raw.get("driverDate") }
    pub fn num_xe_cores(&self) -> u64 { self.raw.get("numXeCores").and_then(Value::as_u64).unwrap_or(0) }
    pub fn graphics_clock_mhz(&self) -> f64 { self.raw.get("graphicsClockMHz").and_then(Value::as_f64).unwrap_or(0.0) }
    pub fn mem_clock_mhz(&self) -> f64 { self.raw.get("memClockMHz").and_then(Value::as_f64).unwrap_or(0.0) }
    pub fn vram_bytes(&self) -> Option<u64> { self.raw.get("vramBytes").and_then(Value::as_u64) }
    pub fn mem_type(&self) -> Option<&str> { self.raw.get("memType").and_then(Value::as_str) }
    pub fn has_fan(&self) -> bool { self.raw.get("hasFan") == Some(&Value::Bool(true)) }
    pub fn fan_can_control(&self) -> bool { self.raw.get("fanCanControl") == Some(&Value::Bool(true)) }
    pub fn fan_max_curve_points(&self) -> u64 { self.raw.get("fanMaxCurvePoints").and_then(Value::as_u64).unwrap_or(0) }
    pub fn extended_ranges(&self) -> bool { self.raw.get("extendedRanges") == Some(&Value::Bool(true)) }
    pub fn extended_pl_max(&self) -> Option<f64> { self.raw.get("extended").and_then(|e| e.get("plMax")).and_then(Value::as_f64) }
    pub fn extended_tl_max(&self) -> Option<f64> { self.raw.get("extended").and_then(|e| e.get("tlMax")).and_then(Value::as_f64) }
    pub fn pci_device_id(&self) -> Option<&str> { self.raw.get("pciDeviceId").and_then(Value::as_str) }
    pub fn pci_subsys_vendor_id(&self) -> Option<u64> { self.raw.get("pciSubsysVendorId").and_then(Value::as_u64) }
    pub fn pci_subsys_id(&self) -> Option<u64> { self.raw.get("pciSubsysId").and_then(Value::as_u64) }
    pub fn ranges(&self) -> Map<String, Value> {
        self.raw.get("ranges").and_then(Value::as_object).cloned().unwrap_or_default()
    }
    pub fn supported_controls(&self) -> Vec<String> {
        self.raw.get("supportedControls").and_then(Value::as_array)
            .map(|controls| controls.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default()
    }
    pub fn supports(&self, control: &str) -> bool {
        self.raw.get("supportedControls").and_then(Value::as_array)
            .is_some_and(|controls| controls.iter().any(|value| value.as_str() == Some(control)))
    }
    pub fn telemetry(&self) -> &Value { self.raw.get("telemetry").unwrap_or(&Value::Null) }
    pub fn vf_curve(&self) -> Option<&Value> { self.raw.get("vfCurve").filter(|v| !v.is_null()) }
    pub fn vf_curve_range(&self) -> Option<&Value> { self.raw.get("vfCurveRange").filter(|v| !v.is_null()) }
    pub fn lock_range(&self) -> Option<&Value> { self.raw.get("lockRange").filter(|v| !v.is_null()) }
}

/// The explicit no-device state: a VALID featureset shape with no controls,
/// no fan and no adapter, so the mock can boot its whole surface.
pub fn no_device_featureset() -> Featureset {
    Featureset::from_validated(serde_json::json!({
        "id": NO_DEVICE_FEATURESET_ID,
        "name": "No mock device",
        "tag": "no featureset fixture",
        "deviceName": "No mock device (featureset missing)",
        "driverVersion": "0.0.0.0",
        "driverDate": null,
        "numXeCores": 1,
        "graphicsClockMHz": 1,
        "memClockMHz": 1,
        "vramBytes": null,
        "hasFan": false,
        "fanCanControl": false,
        "fanMaxCurvePoints": 0,
        "extendedRanges": false,
        "ranges": {},
        "supportedControls": [],
        "telemetry": {"gpuClockBaseMhz": 0, "memClockMhz": 0, "tempCBase": 0, "powerW": 0, "fanRpm": null},
        "noDevice": true,
    }))
}

/// The default featureset directory: `RID_MOCK_FEATURESETS_DIR` when set
/// (tests), else the repository `mock/featuresets` directory.
pub fn featuresets_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("RID_MOCK_FEATURESETS_DIR").filter(|dir| !dir.is_empty()) {
        return PathBuf::from(dir);
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("mock").join("featuresets")
}

fn describe_featureset(id: &str, dir: &Path) -> Result<Value, String> {
    if id.is_empty() {
        return Err(format!("invalid featureset id {id:?}"));
    }
    let file = dir.join(format!("{id}.json"));
    if !file.exists() {
        return Err(format!("not found ({})", file.display()));
    }
    let text = std::fs::read_to_string(&file).map_err(|error| format!("failed to load ({error})"))?;
    let raw: Value = serde_json::from_str(&text).map_err(|error| format!("failed to load ({error})"))?;
    validate_featureset(raw, Some(id))
}

/// Load + validate one featureset by id (the file must be `<id>.json`).
pub fn load_featureset(id: &str, dir: &Path) -> Option<Featureset> {
    match describe_featureset(id, dir) {
        Ok(raw) => Some(Featureset::from_validated(raw)),
        Err(error) => {
            eprintln!("[featuresets] featureset '{id}' {error}");
            None
        }
    }
}

/// Enumerate the distribution files plus the diagnostics for skipped files.
pub fn list_featuresets(dir: &Path) -> (Vec<Value>, Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return (Vec::new(), Vec::new()); };
    let mut featuresets = Vec::new();
    let mut warnings = Vec::new();
    for entry in entries.flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = file.strip_suffix(".json") else { continue; };
        match describe_featureset(id, dir) {
            Ok(raw) => featuresets.push(serde_json::json!({
                "id": id,
                "name": raw.get("name").cloned().unwrap_or(Value::Null),
                "tag": raw.get("tag").cloned().unwrap_or_else(|| Value::String(String::new())),
            })),
            Err(error) => {
                eprintln!("[featuresets] featureset '{id}' {error}");
                warnings.push(format!("skipped '{file}' ({error})"));
            }
        }
    }
    featuresets.sort_by(|a, b| a["id"].as_str().unwrap_or("").cmp(b["id"].as_str().unwrap_or("")));
    (featuresets, warnings)
}

/// Resolve a featureset id (default `RID_MOCK_FEATURESET`, then b580). A
/// missing/invalid id degrades to the first loadable fixture or the explicit
/// no-device state, always with a warning that names the requested id.
pub fn load_featureset_or_fallback(id: Option<&str>, dir: &Path) -> (Featureset, Option<String>) {
    let requested = id.filter(|id| !id.is_empty()).unwrap_or(DEFAULT_FEATURESET_ID);
    match describe_featureset(requested, dir) {
        Ok(raw) => (Featureset::from_validated(raw), None),
        Err(error) => {
            eprintln!("[featuresets] featureset '{requested}' {error}");
            let (featuresets, warnings) = list_featuresets(dir);
            let skipped = if warnings.is_empty() { String::new() } else { format!("; {}", warnings.join("; ")) };
            if let Some(first) = featuresets.first().and_then(|first| first.get("id")).and_then(Value::as_str) {
                if let Ok(raw) = describe_featureset(first, dir) {
                    return (Featureset::from_validated(raw), Some(format!(
                        "featureset '{requested}' unavailable ({error}) - using '{first}'{skipped}")));
                }
            }
            (no_device_featureset(), Some(format!(
                "featureset '{requested}' unavailable ({error}) and no mock featureset could be loaded from {}{skipped} - running in the explicit no-device state",
                dir.display())))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("mock").join("featuresets")
    }

    #[test]
    fn shipped_featuresets_validate() {
        for id in ["b580", "a770"] {
            let featureset = load_featureset(id, &fixture_dir()).expect(id);
            assert_eq!(featureset.id(), id);
            assert!(!featureset.no_device);
        }
    }

    #[test]
    fn malformed_featuresets_are_rejected_with_matching_rules() {
        let mut raw = serde_json::to_value(load_featureset("b580", &fixture_dir()).unwrap().raw()).unwrap();
        raw["id"] = Value::String("wrong".into());
        assert!(validate_featureset(raw.clone(), Some("b580")).is_err());
        raw["id"] = Value::String("b580".into());
        raw["numXeCores"] = serde_json::json!(0);
        assert!(validate_featureset(raw.clone(), Some("b580")).is_err());
        raw["numXeCores"] = serde_json::json!(20);
        raw["ranges"]["powerLimitW"]["step"] = serde_json::json!(0);
        assert!(validate_featureset(raw.clone(), Some("b580")).is_err());
        raw["ranges"]["powerLimitW"]["step"] = serde_json::json!(1);
        raw["supportedControls"] = serde_json::json!([]);
        assert!(validate_featureset(raw, Some("b580")).is_err());
    }

    #[test]
    fn a_missing_featureset_degrades_to_the_first_loadable_file() {
        let dir = std::env::temp_dir().join(format!("arc-mock-fs-{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(fixture_dir().join("a770.json"), dir.join("a770.json")).unwrap();
        let (featureset, warning) = load_featureset_or_fallback(Some("missing"), &dir);
        assert_eq!(featureset.id(), "a770");
        assert!(warning.unwrap().contains("missing"));
        let (featureset, warning) = load_featureset_or_fallback(Some("b580"), &dir);
        assert_eq!(featureset.id(), "a770");
        assert!(warning.unwrap().contains("b580"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_empty_directory_is_the_explicit_no_device_state() {
        let dir = std::env::temp_dir().join(format!("arc-mock-fs-empty-{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&dir).unwrap();
        let (featureset, warning) = load_featureset_or_fallback(Some("b580"), &dir);
        assert!(featureset.no_device);
        assert_eq!(featureset.id(), NO_DEVICE_FEATURESET_ID);
        assert!(warning.unwrap().contains("no-device"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
