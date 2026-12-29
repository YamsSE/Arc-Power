//! Pure apply gates and range shaping (port of src/main/apply-routing.js).
//! These functions decide before any clamp whether a request is acceptable
//! and which runtime owns each control; they perform no writes.
use super::device_limits::{
    default_limits_of, device_limits_of, DeviceLimits, EXTENDED_PL_MAX_W,
    EXTENDED_TL_MAX_C, STD_PL_MAX_W, STD_TL_MAX_C,
};
use serde_json::{json, Map, Value};

pub const ALCHEMIST_NEGATIVE_VOLT_OFFSET_MIN_V: f64 = -0.200;
pub const OC_MODE_STOCK: &str = "stock";
pub const OC_MODE_ADVANCED: &str = "advanced";
pub const OC_MODE_REFUSAL_MSG: &str = "This value is above the standard Intel limit and Advanced OC Mode is off. Turn on Advanced OC Mode to apply extended power and temperature limits. Nothing was changed.";
pub const OC_CEILING_REFUSAL_MSG: &str = "This value is above the maximum the GPU can accept. Nothing was changed.";
pub const EXTENDED_UNAVAILABLE_MSG: &str = "extended power/temp limit requires the bundled 2023 IGCL runtime - it failed to load on this driver";

#[derive(Clone, Copy, Debug, Default)]
pub struct LimitsKey<'a> {
    pub pci_device_id: Option<&'a str>,
    pub aib_vendor: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OcRefusal {
    pub mode: &'static str,
    pub controls: Vec<&'static str>,
    pub message: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExtendedUnavailable {
    pub controls: Vec<&'static str>,
    pub message: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TempCapabilityRefusal {
    pub controls: Vec<&'static str>,
    pub capability_ceiling: f64,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum A380PowerRoute {
    NotApplicable,
    DriverStore,
    LegacyV1 { ceiling_w: f64 },
}

/// Why the A380 exception route refused. Typed so every caller reports an
/// honest identity/waiver/ceiling classification instead of matching text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum A380PowerRefusalKind {
    Ceiling,
    Waiver,
    Identity,
    Witness,
    Unsupported,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct A380PowerRefusal {
    pub(crate) kind: A380PowerRefusalKind,
    pub(crate) message: String,
}

impl A380PowerRefusal {
    pub(crate) fn new(kind: A380PowerRefusalKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into() }
    }

    /// The per-control error code this refusal reports.
    pub(crate) fn error_code(&self) -> &'static str {
        match self.kind {
            A380PowerRefusalKind::Ceiling => "out-of-range",
            A380PowerRefusalKind::Waiver => "waiver-required",
            A380PowerRefusalKind::Identity => "identity-unavailable",
            A380PowerRefusalKind::Witness => "driver-witness-unavailable",
            A380PowerRefusalKind::Unsupported => "unsupported",
        }
    }
}

const A380_V1_POWER_POLICY_MAX_W: f64 = 75.0;

fn power_witness_values(range: &Value) -> Option<(f64, f64, f64)> {
    if range.get("units").and_then(Value::as_str) != Some("W") { return None; }
    let min = number(range.get("min")? )?;
    let max = number(range.get("max")? )?;
    let step = number(range.get("step")? )?;
    (min >= 0.0 && max > min && step > 0.0).then_some((min, max, step))
}

/// The largest grid point anchored at the raw DriverStore minimum and step
/// that does not exceed the A380 V1 policy cap. The raw V2 maximum is validated
/// as part of the witness but deliberately does not cap this result.
pub(crate) fn a380_v1_power_ceiling(range: &Value) -> Option<f64> {
    let (min, _, step) = power_witness_values(range)?;
    if min > A380_V1_POWER_POLICY_MAX_W { return None; }
    let intervals = ((A380_V1_POWER_POLICY_MAX_W - min) / step).floor();
    if !intervals.is_finite() || intervals < 0.0 { return None; }
    let mut ceiling = min + intervals * step;
    if ceiling > A380_V1_POWER_POLICY_MAX_W {
        ceiling -= step;
    }
    (ceiling.is_finite() && ceiling >= min && ceiling <= A380_V1_POWER_POLICY_MAX_W).then_some(ceiling)
}

/// A setter-time raw witness must preserve the unit and the exact V2 min/max/
/// step that selected the V1 exception and its anchored grid.
pub(crate) fn a380_power_witness_still_matches(before: &Value, fresh: &Value) -> bool {
    if power_witness_values(before).is_none() || power_witness_values(fresh).is_none() { return false; }
    ["units", "min", "max", "step"].into_iter().all(|key| before.get(key) == fresh.get(key))
}

/// Decide the exceptional A380 V1 route. A request at or below raw V2 max is
/// left on DriverStore; only a request above it can reach the one-shot V1
/// writer. Other GPUs retain their established routing unchanged.
///
/// unique_identity: Some(true) only when a complete exact enumeration has just
/// proved one physical adapter, Some(false) when that proof failed, and None
/// while V1 handle uniqueness is deferred to the setter boundary.
pub(crate) fn a380_power_exception_route(
    pci_device_id: Option<&str>,
    stored_mode: &str,
    waiver_accepted: bool,
    unique_identity: Option<bool>,
    raw_range: Option<&Value>,
    requested_w: f64,
) -> Result<A380PowerRoute, A380PowerRefusal> {
    use A380PowerRefusalKind::{Ceiling, Identity, Unsupported, Waiver, Witness};
    if !super::device_limits::is_a380_pci(pci_device_id) { return Ok(A380PowerRoute::NotApplicable); }
    if !requested_w.is_finite() {
        return Err(A380PowerRefusal::new(Unsupported, "A380 power limit must be finite. No settings were written"));
    }
    let range = raw_range.ok_or_else(|| A380PowerRefusal::new(Witness,
        "A380 V1 power exception requires a raw same-device DriverStore witness. No settings were written"))?;
    let (min, max, step) = power_witness_values(range).ok_or_else(|| A380PowerRefusal::new(Witness,
        "A380 V1 power exception requires valid raw DriverStore W min/max/step values. No settings were written"))?;
    if requested_w <= max { return Ok(A380PowerRoute::DriverStore); }
    if stored_mode != OC_MODE_ADVANCED {
        return Err(A380PowerRefusal::new(Waiver,
            "Advanced OC Mode is required for A380 power above the raw V2 ceiling. No settings were written"));
    }
    if !waiver_accepted {
        return Err(A380PowerRefusal::new(Waiver,
            "The A380 overclocking waiver is required for V1 power above the raw V2 ceiling. No settings were written"));
    }
    if unique_identity == Some(false) {
        return Err(A380PowerRefusal::new(Identity,
            "The A380 physical GPU identity is missing or ambiguous. No settings were written"));
    }
    let ceiling = a380_v1_power_ceiling(range).ok_or_else(|| A380PowerRefusal::new(Witness,
        "The A380 raw power grid has no point within the 75 W V1 policy ceiling. No settings were written"))?;
    let grid = (requested_w - min) / step;
    let nearest = grid.round();
    let grid_tolerance = f64::EPSILON * 64.0 * grid.abs().max(1.0);
    if !grid.is_finite() || (grid - nearest).abs() > grid_tolerance {
        return Err(A380PowerRefusal::new(Ceiling,
            "The requested A380 power limit is not on the raw DriverStore min/step grid. No settings were written"));
    }
    let watts_tolerance = f64::EPSILON * 64.0 * requested_w.abs().max(1.0);
    if requested_w > ceiling + watts_tolerance {
        return Err(A380PowerRefusal::new(Ceiling,
            format!("The requested A380 power limit exceeds the validated V1 policy ceiling of {ceiling} W. No settings were written")));
    }
    Ok(A380PowerRoute::LegacyV1 { ceiling_w: ceiling })
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|value| value.is_finite())
}

fn setting(settings: &Value, key: &str) -> Option<f64> {
    settings.get(key).and_then(number)
}

fn units(ranges: Option<&Value>, key: &str) -> Option<String> {
    ranges?.get(key)?.get("units")?.as_str().map(str::to_owned)
}

fn is_wc_units(ranges: Option<&Value>, key: &str) -> bool {
    match units(ranges, key) {
        None => true,
        Some(value) if key == "powerLimitW" => value == "W",
        Some(value) => value == "C",
    }
}

fn limits_of(key: Option<LimitsKey<'_>>, advanced: bool) -> DeviceLimits {
    match key {
        Some(key) => device_limits_of(key.pci_device_id, key.aib_vendor, advanced),
        None => default_limits_of(advanced),
    }
}

pub fn device_gate_thresholds(key: Option<LimitsKey<'_>>, advanced: bool, ranges: Option<&Value>) -> (f64, f64) {
    let limits = limits_of(key, advanced);
    let default_pl = if advanced { EXTENDED_PL_MAX_W } else { STD_PL_MAX_W };
    let default_tl = if advanced { EXTENDED_TL_MAX_C } else { STD_TL_MAX_C };
    if !limits.listed { return (default_pl, default_tl); }
    let live_power_max = ranges
        .filter(|ranges| units(Some(ranges), "powerLimitW").as_deref() == Some("W"))
        .and_then(|ranges| ranges.get("powerLimitW")?.get("max").and_then(number));
    let tl = limits.temp_limit_c.and_then(|limit| limit.max).unwrap_or(default_tl);
    if advanced && key.is_some_and(|key| super::device_limits::is_a380_pci(key.pci_device_id)) {
        let power_range = ranges.and_then(|ranges| ranges.get("powerLimitW"));
        let ceiling = power_range.and_then(a380_v1_power_ceiling)
            .or(live_power_max).unwrap_or(0.0);
        return (ceiling, tl);
    }
    let pl = limits.power_limit_w.and_then(|limit| limit.max)
        .or(live_power_max)
        .unwrap_or(default_pl);
    (pl, tl)
}

pub fn oc_mode_refusal(mode: &str, settings: &Value, ranges: Option<&Value>, key: Option<LimitsKey<'_>>) -> Option<OcRefusal> {
    if !settings.is_object() { return None; }
    let advanced = mode == OC_MODE_ADVANCED;
    let (pl_max, tl_max) = device_gate_thresholds(key, advanced, ranges);
    let mut controls = Vec::new();
    if setting(settings, "powerLimitW").is_some_and(|value| value > pl_max && is_wc_units(ranges, "powerLimitW")) {
        controls.push("powerLimitW");
    }
    if setting(settings, "tempLimitC").is_some_and(|value| value > tl_max && is_wc_units(ranges, "tempLimitC")) {
        controls.push("tempLimitC");
    }
    if controls.is_empty() { return None; }
    Some(OcRefusal {
        mode: if advanced { OC_MODE_ADVANCED } else { OC_MODE_STOCK },
        controls,
        message: if advanced { OC_CEILING_REFUSAL_MSG } else { OC_MODE_REFUSAL_MSG },
    })
}

pub fn refusal_per_control(refusal: &OcRefusal) -> Value {
    let mut out = Map::new();
    for control in &refusal.controls {
        out.insert((*control).to_owned(), json!({
            "ok": false, "errorCode": "out-of-range", "message": refusal.message,
        }));
    }
    Value::Object(out)
}

/// Classify a leased temperature apply reply as a pre-setter capability/mode
/// refusal: the OC gate (or an equivalent pre-setter capability refusal) answered
/// before any setter ran, so the apply never changed hardware.
///
/// A pre-setter mode-gate refusal (`ocModeRefused`) arrives with an `out-of-range`
/// per-control entry that carries no capability ceiling and no attempted setter
/// value. The temperature lease finish contract cannot publish that shape as a
/// driver refusal (the finish requires an attempted value or a finite capability
/// ceiling for an `out-of-range` refusal), so such a decline must finish the lease
/// as `not-applied`; compatibility hosts return the broker's authoritative
/// envelope, while native-only hosts return the already-known refusal without
/// attempting an unavailable broker request.
///
/// Anything that reached a setter (`attempted_temperature == Some`) keeps the
/// fail-closed unknown path instead of falling back and re-applying.
pub fn is_pre_setter_refusal(
    result: &Value,
    attempted_temperature: Option<f64>,
    oc_mode_refused: bool,
) -> bool {
    attempted_temperature.is_none()
        && result.get("ok").and_then(Value::as_bool) == Some(false)
        && oc_mode_refused
}

pub fn is_sysman_primary_power_request(settings: &Value, ranges: Option<&Value>, has_sysman: bool) -> bool {
    has_sysman
        && setting(settings, "powerLimitW").is_some_and(|value| value > EXTENDED_PL_MAX_W)
        && units(ranges, "powerLimitW").as_deref() == Some("W")
}

pub fn extended_unavailable_refusal(settings: &Value, caps: &Value, has_sysman: bool) -> Option<ExtendedUnavailable> {
    if !settings.is_object() { return None; }
    let ranges = caps.get("ranges");
    let explicit = caps.get("extendedControls").filter(|value| value.is_object());
    let mut controls = Vec::new();
    if let Some(explicit) = explicit {
        if setting(settings, "powerLimitW").is_some_and(|value| value > STD_PL_MAX_W
            && is_wc_units(ranges, "powerLimitW")
            && (explicit.get("powerLimitW") != Some(&Value::Bool(true))
                || (value > EXTENDED_PL_MAX_W && !has_sysman))
            && !is_sysman_primary_power_request(settings, ranges, has_sysman)) {
            controls.push("powerLimitW");
        }
        if setting(settings, "tempLimitC").is_some_and(|value| value > STD_TL_MAX_C
            && is_wc_units(ranges, "tempLimitC")
            && explicit.get("tempLimitC") != Some(&Value::Bool(true))) {
            controls.push("tempLimitC");
        }
        return (!controls.is_empty()).then_some(ExtendedUnavailable { controls, message: EXTENDED_UNAVAILABLE_MSG });
    }
    let sysman_primary = is_sysman_primary_power_request(settings, ranges, has_sysman);
    let over_extended = setting(settings, "powerLimitW").is_some_and(|value| value > EXTENDED_PL_MAX_W);
    if caps.get("extendedRanges") == Some(&Value::Bool(true)) && !(over_extended && !has_sysman) {
        return None;
    }
    if over_extended && is_wc_units(ranges, "powerLimitW") && !has_sysman {
        controls.push("powerLimitW");
    }
    if setting(settings, "powerLimitW").is_some_and(|value| value > STD_PL_MAX_W)
        && is_wc_units(ranges, "powerLimitW") && !sysman_primary {
        controls.push("powerLimitW");
    }
    if setting(settings, "tempLimitC").is_some_and(|value| value > STD_TL_MAX_C
        && is_wc_units(ranges, "tempLimitC")) {
        controls.push("tempLimitC");
    }
    controls.dedup();
    (!controls.is_empty()).then_some(ExtendedUnavailable { controls, message: EXTENDED_UNAVAILABLE_MSG })
}

pub fn wc_unit_controls(settings: &Value, ranges: Option<&Value>) -> Vec<&'static str> {
    let mut out = Vec::new();
    if setting(settings, "powerLimitW").is_some() && is_wc_units(ranges, "powerLimitW") { out.push("powerLimitW"); }
    if setting(settings, "tempLimitC").is_some() && is_wc_units(ranges, "tempLimitC") { out.push("tempLimitC"); }
    out
}

/// Verify every selected V1 control before the apply transaction starts.
pub fn unsupported_legacy_targets(targets: &[&str], caps: &Value) -> Vec<&'static str> {
    let controls = caps.get("extendedControls").and_then(Value::as_object);
    targets.iter().filter_map(|control| {
        let key = match *control {
            "powerLimitW" => "powerLimitW",
            "tempLimitC" => "tempLimitC",
            _ => return None,
        };
        (controls.and_then(|controls| controls.get(key)) != Some(&Value::Bool(true))).then_some(key)
    }).collect()
}

pub fn extended_unavailable_per_control(controls: &[&str]) -> Value {
    let mut out = Map::new();
    for control in controls {
        out.insert((*control).to_owned(), json!({
            "ok": false, "errorCode": "unsupported", "message": EXTENDED_UNAVAILABLE_MSG,
        }));
    }
    Value::Object(out)
}

pub fn temp_capability_refusal(settings: &Value, ranges: Option<&Value>) -> Option<TempCapabilityRefusal> {
    let value = setting(settings, "tempLimitC")?;
    let range = ranges?.get("tempLimitC")?;
    let units = range.get("units").and_then(Value::as_str)?;
    if !matches!(units, "C" | "%") { return None; }
    let min = range.get("min").and_then(number)?;
    let max = range.get("max").and_then(number)?;
    if max < min || value <= max { return None; }
    Some(TempCapabilityRefusal {
        controls: vec!["tempLimitC"],
        capability_ceiling: max,
        message: if units == "C" {
            format!("temperature limit {} °C exceeds the effective capability ceiling of {} °C. Nothing was changed.",
                js_number(value), js_number(max))
        } else {
            format!("temperature limit {}% exceeds the effective capability ceiling of {}%. Nothing was changed.",
                js_number(value), js_number(max))
        },
    })
}

pub fn temp_capability_per_control(refusal: &TempCapabilityRefusal) -> Value {
    let mut out = Map::new();
    for control in &refusal.controls {
        out.insert((*control).to_owned(), json!({
            "ok": false, "errorCode": "out-of-range",
            "capabilityCeiling": refusal.capability_ceiling,
            "message": refusal.message,
        }));
    }
    Value::Object(out)
}

pub fn valid_learned_temp_ceiling(learned: f64, range: &Value) -> bool {
    let min = range.get("min").and_then(number);
    let max = range.get("max").and_then(number);
    let step = range.get("step").and_then(number);
    let (Some(min), Some(max), Some(step)) = (min, max, step) else { return false; };
    let unit_max = match range.get("units").and_then(Value::as_str) {
        Some("C") => EXTENDED_TL_MAX_C,
        Some("%") => max,
        _ => return false,
    };
    if max < min || step <= 0.0 || learned < min || learned > unit_max { return false; }
    let grid = (learned - min) / step;
    if !grid.is_finite() { return false; }
    let snapped = min + grid.round() * step;
    let scale = 1.0_f64.max(learned.abs()).max(snapped.abs()).max(min.abs());
    (learned - snapped).abs() <= f64::EPSILON * 16.0 * scale
}

pub fn extended_ranges_for(caps: &Value) -> Value {
    let Some(ranges) = caps.get("ranges").and_then(Value::as_object) else { return json!({}); };
    let mut out = ranges.clone();
    if let Some(power) = out.get_mut("powerLimitW") {
        if power.get("units").and_then(Value::as_str) == Some("W") {
            let pci_device_id = caps.get("pciDeviceId").and_then(Value::as_str);
            let advanced = limits_of(Some(LimitsKey {
                pci_device_id,
                aib_vendor: caps.get("aibVendor").and_then(Value::as_str),
            }), true);
            let live = power.get("max").and_then(number);
            let max = if super::device_limits::is_a380_pci(pci_device_id) {
                caps.get("driverRanges").and_then(|ranges| ranges.get("powerLimitW"))
                    .and_then(a380_v1_power_ceiling)
                    .or(live)
                    .unwrap_or(0.0)
            } else {
                advanced.power_limit_w.and_then(|limit| limit.max)
                    .or_else(|| advanced.listed.then_some(live).flatten())
                    .unwrap_or(EXTENDED_PL_MAX_W)
            };
            if let Some(map) = power.as_object_mut() { map.insert("max".into(), json!(max)); }
        }
    }
    if let Some(temp) = out.get_mut("tempLimitC") {
        if matches!(temp.get("units").and_then(Value::as_str), Some("C" | "%")) {
            let learned = caps.get("learnedCeilings").and_then(|value| value.get("tempLimitC")).and_then(number);
            if temp.get("units").and_then(Value::as_str) == Some("C") {
                let max = learned.filter(|value| valid_learned_temp_ceiling(*value, temp)).unwrap_or(EXTENDED_TL_MAX_C);
                if let Some(map) = temp.as_object_mut() { map.insert("max".into(), json!(max)); }
            } else if let Some(ceiling) = learned.filter(|value| valid_learned_temp_ceiling(*value, temp)) {
                let live_max = temp.get("max").and_then(number).unwrap_or(ceiling);
                if let Some(map) = temp.as_object_mut() { map.insert("max".into(), json!(live_max.min(ceiling))); }
            }
        }
    }
    if let Some(volt) = out.get_mut("gpuVoltOffsetV") {
        if volt.get("units").and_then(Value::as_str) == Some("V") {
            if let Some(map) = volt.as_object_mut() {
                map.insert("min".into(), json!(ALCHEMIST_NEGATIVE_VOLT_OFFSET_MIN_V));
            }
        }
    }
    Value::Object(out)
}

pub fn split_by_runtime(settings: &Value, ranges: Option<&Value>, mode: Option<&str>, has_sysman: bool, key: Option<LimitsKey<'_>>) -> (Value, Value) {
    let mut driverstore = Map::new();
    let mut extended = Map::new();
    let advanced_mode = mode == Some(OC_MODE_ADVANCED);
    let advanced_power_threshold = if advanced_mode && key.is_some() {
        device_gate_thresholds(key, false, ranges).0
    } else { STD_PL_MAX_W };
    let Some(entries) = settings.as_object() else { return (Value::Object(driverstore), Value::Object(extended)); };
    for (name, value) in entries {
        if value.is_null() { continue; }
        let Some(number_value) = value.as_f64() else {
            driverstore.insert(name.clone(), value.clone());
            continue;
        };
        let wc = is_wc_units(ranges, name);
        let is_wc_control = name == "powerLimitW" || name == "tempLimitC";
        let advanced_power = advanced_mode && name == "powerLimitW" && wc
            && (key.is_none() || number_value > advanced_power_threshold);
        let advanced_temp = advanced_mode && name == "tempLimitC" && wc && number_value > STD_TL_MAX_C;
        if advanced_power || advanced_temp {
            if !(name == "powerLimitW" && is_sysman_primary_power_request(settings, ranges, has_sysman)) {
                extended.insert(name.clone(), value.clone());
            }
        } else if mode == Some(OC_MODE_STOCK) && is_wc_control && wc {
            driverstore.insert(name.clone(), value.clone());
        } else if name == "powerLimitW" && number_value > STD_PL_MAX_W && wc {
            extended.insert(name.clone(), value.clone());
        } else if name == "tempLimitC" && number_value > STD_TL_MAX_C && wc {
            extended.insert(name.clone(), value.clone());
        } else {
            driverstore.insert(name.clone(), value.clone());
        }
    }
    (Value::Object(driverstore), Value::Object(extended))
}

/// Split profile W/C controls using only the raw, same-device DriverStore
/// range, before UI or profile policy expands it. An absent witness cannot
/// establish which runtime owns the write and must fail before any setter.
pub fn split_profile_by_driver_witness(settings: &Value, driver_ranges: Option<&Value>, sysman_power: bool) -> Result<(Value, Value), String> {
    let mut driver = Map::new();
    let mut legacy = Map::new();
    let entries = settings.as_object().ok_or("Profile settings are invalid")?;
    for (name, value) in entries {
        if value.is_null() { continue; }
        if !matches!(name.as_str(), "powerLimitW" | "tempLimitC") {
            driver.insert(name.clone(), value.clone());
            continue;
        }
        let requested = number(value).ok_or("Profile limit is invalid")?;
        let range = driver_ranges.and_then(|ranges| ranges.get(name))
            .ok_or_else(|| format!("DriverStore range for {name} is unavailable; no settings were written"))?;
        let unit = range.get("units").and_then(Value::as_str)
            .ok_or_else(|| format!("DriverStore units for {name} are unavailable; no settings were written"))?;
        let max = range.get("max").and_then(number)
            .ok_or_else(|| format!("DriverStore ceiling for {name} is unavailable; no settings were written"))?;
        let wc = (name == "powerLimitW" && unit == "W") || (name == "tempLimitC" && unit == "C");
        if unit != "%" && !wc { return Err(format!("DriverStore units for {name} are unsupported; no settings were written")); }
        if name == "powerLimitW" && sysman_power {
            driver.insert(name.clone(), value.clone());
        } else if wc && requested > max {
            legacy.insert(name.clone(), value.clone());
        } else {
            driver.insert(name.clone(), value.clone());
        }
    }
    Ok((Value::Object(driver), Value::Object(legacy)))
}

pub fn profile_driver_witness_still_matches(settings: &Value, before: &Value, fresh: &Value) -> bool {
    ["powerLimitW", "tempLimitC"].into_iter().all(|key| {
        if settings.get(key).is_none_or(Value::is_null) { return true; }
        let old = before.get(key);
        let new = fresh.get(key);
        old.and_then(|range| range.get("units")).and_then(Value::as_str).is_some()
            && old.and_then(|range| range.get("units")) == new.and_then(|range| range.get("units"))
            && old.and_then(|range| range.get("max")).and_then(number).is_some()
            && old.and_then(|range| range.get("max")) == new.and_then(|range| range.get("max"))
    })
}

pub fn requires_extended_range(settings: &Value, ranges: Option<&Value>) -> bool {
    let pl_ok = ranges.and_then(|ranges| ranges.get("powerLimitW")).is_none_or(|range| range.get("units").and_then(Value::as_str) == Some("W"));
    let tl_ok = ranges.and_then(|ranges| ranges.get("tempLimitC")).is_none_or(|range| range.get("units").and_then(Value::as_str) == Some("C"));
    (setting(settings, "powerLimitW").is_some_and(|value| value > STD_PL_MAX_W) && pl_ok)
        || (setting(settings, "tempLimitC").is_some_and(|value| value > STD_TL_MAX_C) && tl_ok)
}

fn js_number(value: f64) -> String {
    if value.fract() == 0.0 { format!("{}", value as i64) } else { format!("{value}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_routes_only_above_raw_driver_witness_to_legacy() {
        let raw = json!({"powerLimitW":{"units":"W","max":247},"tempLimitC":{"units":"C","max":90}});
        let settings = json!({"powerLimitW":247,"tempLimitC":90,"gpuFreqOffsetMhz":10});
        let (driver, legacy) = split_profile_by_driver_witness(&settings, Some(&raw), false).unwrap();
        assert_eq!(driver, settings);
        assert_eq!(legacy, json!({}));
        let (driver, legacy) = split_profile_by_driver_witness(&json!({"powerLimitW":248,"tempLimitC":91}), Some(&raw), false).unwrap();
        assert_eq!(driver, json!({}));
        assert_eq!(legacy, json!({"powerLimitW":248,"tempLimitC":91}));
        let (driver, legacy) = split_profile_by_driver_witness(&json!({"powerLimitW":320}), Some(&raw), true).unwrap();
        assert_eq!(driver, json!({"powerLimitW":320}));
        assert_eq!(legacy, json!({}));
        let sysman_profile = json!({"powerLimitW":320,"tempLimitC":90,"gpuVoltOffsetV":0});
        let (driver, legacy) = split_profile_by_driver_witness(&sysman_profile, Some(&raw), true).unwrap();
        assert_eq!(driver, sysman_profile, "routing must preserve zero-voltage cleanup and Sysman-primary power");
        assert_eq!(legacy, json!({}));
        let undervolt = json!({"powerLimitW":320,"gpuVoltOffsetV":-0.1});
        assert_eq!(split_profile_by_driver_witness(&undervolt, Some(&raw), true).unwrap().0, undervolt);
        assert!(split_profile_by_driver_witness(&settings, None, false).is_err());
        assert!(split_profile_by_driver_witness(&settings, Some(&json!({"powerLimitW":{"units":"W"}})), false).is_err());
        assert!(profile_driver_witness_still_matches(&settings, &raw, &raw));
        let mut changed = raw.clone();
        changed["powerLimitW"]["max"] = json!(246);
        assert!(!profile_driver_witness_still_matches(&settings, &raw, &changed));
    }

    #[test]
    fn a380_v1_exception_requires_advanced_waiver_unique_identity_and_valid_raw_grid() {
        let raw = json!({"units":"W","min":21,"max":43,"step":1,"default":31});
        assert_eq!(a380_power_exception_route(Some("0x000056a5"), "advanced", true, Some(true), Some(&raw), 43.0).unwrap(),
            A380PowerRoute::DriverStore);
        assert_eq!(a380_power_exception_route(Some("0x000056a5"), "advanced", true, Some(true), Some(&raw), 44.0).unwrap(),
            A380PowerRoute::LegacyV1 { ceiling_w: 75.0 });
        assert_eq!(a380_power_exception_route(Some("0x000056a5"), "advanced", true, None, Some(&raw), 50.0).unwrap(),
            A380PowerRoute::LegacyV1 { ceiling_w: 75.0 },
            "a plan that cannot yet prove V1 handle uniqueness defers that proof to the setter boundary");
        assert_eq!(a380_power_exception_route(Some("0x000056a5"), "advanced", true, Some(true), Some(&raw), 75.0).unwrap(),
            A380PowerRoute::LegacyV1 { ceiling_w: 75.0 });
        assert_eq!(a380_power_exception_route(Some("0x000056a5"), "advanced", true, Some(true), Some(&raw), 76.0).unwrap_err().kind,
            A380PowerRefusalKind::Ceiling);
        assert_eq!(a380_power_exception_route(Some("0x000056a5"), "stock", true, Some(true), Some(&raw), 44.0).unwrap_err().kind,
            A380PowerRefusalKind::Waiver);
        assert_eq!(a380_power_exception_route(Some("0x000056a5"), "advanced", false, Some(true), Some(&raw), 44.0).unwrap_err().kind,
            A380PowerRefusalKind::Waiver);
        assert_eq!(a380_power_exception_route(Some("0x000056a5"), "advanced", true, Some(false), Some(&raw), 44.0).unwrap_err().kind,
            A380PowerRefusalKind::Identity);
        assert_eq!(a380_power_exception_route(Some("0x000056a5"), "advanced", true, Some(true), None, 44.0).unwrap_err().kind,
            A380PowerRefusalKind::Witness);
        assert_eq!(a380_power_exception_route(Some("0x000056a5"), "advanced", true, Some(true),
            Some(&json!({"units":"%","min":21,"max":43,"step":1})), 44.0).unwrap_err().kind,
            A380PowerRefusalKind::Witness);
        assert_eq!(a380_power_exception_route(Some("0x000056a5"), "advanced", true, Some(true),
            Some(&json!({"units":"W","min":21,"max":43,"step":0})), 44.0).unwrap_err().kind,
            A380PowerRefusalKind::Witness);
        assert_eq!(a380_power_exception_route(Some("0x000056a5"), "advanced", true, Some(true), Some(&raw), 44.5).unwrap_err().kind,
            A380PowerRefusalKind::Ceiling);
        assert_eq!(a380_power_exception_route(Some("0x000056a6"), "advanced", true, Some(true), Some(&raw), 44.0).unwrap(),
            A380PowerRoute::NotApplicable, "A310 and other devices keep the existing route");
        assert_eq!(a380_power_exception_route(Some("56a5"), "advanced", true, Some(true), Some(&raw), 44.0).unwrap(),
            A380PowerRoute::LegacyV1 { ceiling_w: 75.0 },
            "the PCI id is normalized the same way as every device row");

        let mut stale_min = raw.clone();
        stale_min["min"] = json!(22);
        assert!(!a380_power_witness_still_matches(&raw, &stale_min),
            "a changed min invalidates the setter-time witness");
        let mut stale_step = raw.clone();
        stale_step["step"] = json!(2);
        assert!(!a380_power_witness_still_matches(&raw, &stale_step),
            "a changed step invalidates the setter-time witness");
    }

    #[test]
    fn a380_raw_max_routes_v2_below_or_equal_and_bounds_the_v1_exception_at_policy_ceiling() {
        let raw = json!({"powerLimitW":{"units":"W","min":21,"max":43,"step":1,"default":31}});
        let policy_caps = json!({
            "pciDeviceId":"0x000056a5",
            "ranges":{"powerLimitW":{"units":"W","min":21,"max":43,"step":1,"default":31}},
            "driverRanges":{"powerLimitW":{"units":"W","min":21,"max":43,"step":1,"default":31}}
        });
        let shaped = extended_ranges_for(&policy_caps);
        assert_eq!(shaped["powerLimitW"]["max"], 75.0,
            "policy may extend past raw V2 max but never beyond the anchored <=75W grid");

        let (normal, exceptional) = split_profile_by_driver_witness(&json!({"powerLimitW":43}), Some(&raw), false).unwrap();
        assert_eq!(normal, json!({"powerLimitW":43}));
        assert_eq!(exceptional, json!({}));
        let (normal, exceptional) = split_profile_by_driver_witness(&json!({"powerLimitW":75}), Some(&raw), false).unwrap();
        assert_eq!(normal, json!({}));
        assert_eq!(exceptional, json!({"powerLimitW":75}));

        let refusal = oc_mode_refusal(OC_MODE_ADVANCED, &json!({"powerLimitW":76}), Some(&shaped), Some(a380()));
        assert!(refusal.is_some_and(|refusal| refusal.controls == ["powerLimitW"]),
            "the next out-of-policy value must be rejected before either writer");
        assert_eq!(oc_mode_refusal(OC_MODE_ADVANCED, &json!({"powerLimitW":75}), Some(&shaped), Some(a380())), None);
    }

    fn a380() -> LimitsKey<'static> {
        LimitsKey { pci_device_id: Some("0x000056a5"), aib_vendor: None }
    }

    #[test]
    fn a380_setter_witness_rejects_changed_power_grid_even_when_max_is_unchanged() {
        let before = json!({"units":"W","min":21,"max":43,"step":1});
        let mut min_changed = before.clone();
        min_changed["min"] = json!(22);
        let mut step_changed = before.clone();
        step_changed["step"] = json!(2);
        assert!(!a380_power_witness_still_matches(&before, &min_changed));
        assert!(!a380_power_witness_still_matches(&before, &step_changed));
    }

    fn a750() -> LimitsKey<'static> {
        LimitsKey { pci_device_id: Some("0x000056a1"), aib_vendor: Some("ASRock") }
    }

    #[test]
    fn thresholds_and_mode_gates_match_electron() {
        assert_eq!(device_gate_thresholds(Some(a750()), false, None), (216.0, 90.0));
        assert_eq!(device_gate_thresholds(Some(a750()), true, None), (270.0, 115.0));
        assert_eq!(device_gate_thresholds(None, false, None), (252.0, 90.0));
        let ranges = json!({"powerLimitW":{"units":"W","max":300},"tempLimitC":{"units":"C","max":100}});
        let refusal = oc_mode_refusal(OC_MODE_STOCK, &json!({"powerLimitW":250,"tempLimitC":95}), Some(&ranges), Some(a750())).unwrap();
        assert_eq!(refusal.mode, OC_MODE_STOCK);
        assert_eq!(refusal.controls, vec!["powerLimitW", "tempLimitC"]);
        assert_eq!(refusal.message, OC_MODE_REFUSAL_MSG);
        let advanced = oc_mode_refusal(OC_MODE_ADVANCED, &json!({"powerLimitW":280}), Some(&ranges), Some(a750())).unwrap();
        assert_eq!(advanced.controls, vec!["powerLimitW"]);
        assert_eq!(advanced.message, OC_CEILING_REFUSAL_MSG);
        assert_eq!(oc_mode_refusal(OC_MODE_STOCK, &json!({"powerLimitW":250}), Some(&ranges), Some(LimitsKey { pci_device_id: Some("0x0000e20b"), aib_vendor: None })), None);
        assert_eq!(refusal_per_control(&refusal)["powerLimitW"]["ok"], false);
    }

    #[test]
    fn pre_setter_refusals_are_declined_not_published_as_driver_refusals() {
        // An above-ceiling profile: the mode gate refuses before any setter
        // ran, so the leased apply must finish `not-applied` and hand the
        // authoritative envelope to the broker instead of poisoning the
        // refusal cache through the driver-refusal finish.
        let envelope = json!({"ok": false, "perControl": {"tempLimitC": {
            "ok": false, "errorCode": "out-of-range", "message": OC_CEILING_REFUSAL_MSG,
        }}});
        assert!(is_pre_setter_refusal(&envelope, None, true));
        // A power-only above-ceiling refusal carries no tempLimitC entry at
        // all; the classification still declines before any setter ran.
        let power_only = json!({"ok": false, "perControl": {"powerLimitW": {
            "ok": false, "errorCode": "out-of-range", "message": OC_CEILING_REFUSAL_MSG,
        }}});
        assert!(is_pre_setter_refusal(&power_only, None, true));
        // A capability-ceiling refusal carries a finite ceiling and stays on
        // the native driver-refusal finish (no pre-setter decline).
        let capability = json!({"ok": false, "perControl": {"tempLimitC": {
            "ok": false, "errorCode": "out-of-range", "capabilityCeiling": 100.0,
            "message": "temperature limit 95 °C exceeds the effective capability ceiling of 90 °C. Nothing was changed.",
        }}});
        assert!(!is_pre_setter_refusal(&capability, None, false));
        // A refusal that reached a setter keeps the fail-closed unknown path.
        assert!(!is_pre_setter_refusal(&json!({"ok": false, "perControl": {}}), Some(90.0), true));
        // A successful apply is not a refusal.
        assert!(!is_pre_setter_refusal(&json!({"ok": true, "perControl": {}}), None, false));
    }

    #[test]
    fn extended_refusals_are_unit_aware_and_sysman_exempt() {
        let caps = json!({"ranges":{"powerLimitW":{"units":"W"},"tempLimitC":{"units":"C"}},"extendedRanges":false});
        let refusal = extended_unavailable_refusal(&json!({"powerLimitW":260,"tempLimitC":95}), &caps, false).unwrap();
        assert_eq!(refusal.controls, vec!["powerLimitW", "tempLimitC"]);
        assert_eq!(refusal.message, EXTENDED_UNAVAILABLE_MSG);
        assert_eq!(extended_unavailable_refusal(&json!({"powerLimitW":330}), &caps, true), None);
        assert!(is_sysman_primary_power_request(&json!({"powerLimitW":320}), Some(&json!({"powerLimitW":{"units":"W"}})), true));
        assert!(!is_sysman_primary_power_request(&json!({"powerLimitW":260}), Some(&json!({"powerLimitW":{"units":"W"}})), true));
        let explicit = json!({"ranges":{"powerLimitW":{"units":"W"},"tempLimitC":{"units":"C"}},"extendedControls":{"powerLimitW":true,"tempLimitC":true}});
        assert_eq!(extended_unavailable_refusal(&json!({"powerLimitW":260,"tempLimitC":100}), &explicit, false), None);
        assert_eq!(wc_unit_controls(&json!({"powerLimitW":260,"tempLimitC":95,"gpuFreqOffsetMhz":50}), Some(&json!({"powerLimitW":{"units":"W"},"tempLimitC":{"units":"%"}}))), vec!["powerLimitW"]);
        assert_eq!(extended_unavailable_per_control(&["tempLimitC"])["tempLimitC"]["errorCode"], "unsupported");
    }

    #[test]
    fn selected_legacy_controls_require_per_control_support() {
        let caps = json!({"extendedControls":{"powerLimitW":false,"tempLimitC":true}});
        assert_eq!(
            unsupported_legacy_targets(&["powerLimitW", "tempLimitC"], &caps),
            vec!["powerLimitW"],
        );
        assert!(unsupported_legacy_targets(&["tempLimitC"], &caps).is_empty());
        assert_eq!(unsupported_legacy_targets(&["powerLimitW"], &json!({})), vec!["powerLimitW"]);
    }

    #[test]
    fn temperature_capability_and_extended_range_shaping_match_electron() {
        let ranges = json!({"tempLimitC":{"units":"C","min":50,"max":90}});
        let refusal = temp_capability_refusal(&json!({"tempLimitC":95}), Some(&ranges)).unwrap();
        assert_eq!(refusal.capability_ceiling, 90.0);
        assert_eq!(refusal.message, "temperature limit 95 °C exceeds the effective capability ceiling of 90 °C. Nothing was changed.");
        assert_eq!(temp_capability_per_control(&refusal)["tempLimitC"]["errorCode"], "out-of-range");
        let caps = json!({
            "pciDeviceId":"0x000056a1","aibVendor":"ASRock",
            "ranges":{
                "powerLimitW":{"units":"W","max":216,"min":0,"step":1},
                "tempLimitC":{"units":"C","max":90,"min":50,"step":1},
                "gpuVoltOffsetV":{"units":"V","min":0,"max":0.2,"step":0.001}
            }
        });
        let shaped = extended_ranges_for(&caps);
        assert_eq!(shaped["powerLimitW"]["max"], 270.0);
        assert_eq!(shaped["tempLimitC"]["max"], 115.0);
        assert_eq!(shaped["gpuVoltOffsetV"]["min"], -0.2);
        let learned = json!({"ranges":{"tempLimitC":{"units":"C","min":50,"max":90,"step":1}},"learnedCeilings":{"tempLimitC":85}});
        assert_eq!(extended_ranges_for(&learned)["tempLimitC"]["max"], 85.0);
        assert_eq!(extended_ranges_for(&json!({"ranges":{"tempLimitC":{"units":"C","min":50,"max":90,"step":1}},"learnedCeilings":{"tempLimitC":85.5}}))["tempLimitC"]["max"], 115.0);
    }

    #[test]
    fn battlemage_percent_temperature_refusal_keeps_percent_units() {
        let ranges = json!({"tempLimitC":{"units":"%","min":60,"max":100,"step":1}});
        let refusal = temp_capability_refusal(&json!({"tempLimitC":101}), Some(&ranges)).unwrap();
        assert_eq!(refusal.capability_ceiling, 100.0);
        assert!(refusal.message.contains("100%"));
        assert!(!valid_learned_temp_ceiling(101.0, &ranges["tempLimitC"]));
        let wider_percent_range = json!({"units":"%","min":50,"max":120,"step":1});
        assert!(valid_learned_temp_ceiling(110.0, &wider_percent_range));
        assert!(!valid_learned_temp_ceiling(121.0, &wider_percent_range));
        let caps = json!({
            "ranges":{"tempLimitC":{"units":"%","min":60,"max":100,"step":1}},
            "learnedCeilings":{"tempLimitC":99}
        });
        assert_eq!(extended_ranges_for(&caps)["tempLimitC"]["max"], 99.0);
    }

    #[test]
    fn runtime_split_matches_electron() {
        let ranges = json!({"powerLimitW":{"units":"W"},"tempLimitC":{"units":"C"}});
        let settings = json!({"powerLimitW":250,"tempLimitC":95,"gpuFreqOffsetMhz":50});
        let (driverstore, extended) = split_by_runtime(&settings, Some(&ranges), Some(OC_MODE_ADVANCED), false, Some(LimitsKey { pci_device_id: Some("0x0000e20b"), aib_vendor: None }));
        assert_eq!(driverstore, json!({"powerLimitW":250,"gpuFreqOffsetMhz":50}));
        assert_eq!(extended, json!({"tempLimitC":95}));
        let (driverstore, extended) = split_by_runtime(&json!({"powerLimitW":250,"tempLimitC":95}), Some(&ranges), Some(OC_MODE_ADVANCED), false, Some(a750()));
        assert_eq!(driverstore, json!({}));
        assert_eq!(extended, json!({"powerLimitW":250,"tempLimitC":95}));
        assert!(requires_extended_range(&json!({"powerLimitW":260}), Some(&json!({"powerLimitW":{"units":"W"}}))));
        assert!(!requires_extended_range(&json!({"powerLimitW":260}), Some(&json!({"powerLimitW":{"units":"%"}}))));
    }

}
