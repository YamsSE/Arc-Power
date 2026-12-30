//! Wave 2 native mock backend.
//!
//! Mock dispatch is checked FIRST from 'services::invoke_inner' when
//! 'ServiceContext::mock_mode' is set, before any real backend channel. A
//! channel the mock does not serve fails closed with a clear error inside
//! the mock path - it never falls through to 'broker.request' and reaches
//! real hardware. The JS mock remains the parity oracle: its recorded
//! responses live under 'src-tauri/src/backend/fixtures/mock-golden/'.
//! The capture tool ('src-tauri/tests/mock-golden/capture.mjs') was removed
//! with the Electron host; regenerating the goldens now needs that tool from
//! git history, run against the JS oracle closure.
//!
//! Store-backed channels keep working through the native store (profiles,
//! device selection, settings); every hardware-facing channel is answered
//! from the featureset or an embedded fixture, never from the real native
//! modules (TD4 isolation).

pub mod featureset;
mod fixtures;
mod identity;

use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::backend::native_store::NativeStore;
use crate::backend::services::native_json;
use crate::backend::wire::{decode, WireValue};
use featureset::{featuresets_dir, load_featureset_or_fallback, list_featuresets, Featureset};

/// A mock reply: ordinary JSON, or the JS 'undefined' the wire codec keeps.
#[derive(Debug, Clone, PartialEq)]
pub enum MockReply {
    Json(Value),
    Undefined,
}

impl MockReply {
    fn json(value: Value) -> Self { Self::Json(value) }
}

type MockResult = Result<MockReply, String>;

/// One in-process mock session, keyed by store root + featureset selection.
struct MockSession {
    featureset: Featureset,
    warning: Option<String>,
    state: Value,
    telemetry: Option<u64>,
    telemetry_generation: u64,
    voltage_offset_v: f64,
}

fn sessions() -> &'static Mutex<HashMap<String, MockSession>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, MockSession>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(test)]
thread_local! {
    static TEST_FEATURESET: std::cell::RefCell<Option<(String, PathBuf)>> = const { std::cell::RefCell::new(None) };
}

/// Test-only featureset selection, thread-local so parallel tests never race
/// on the process environment.
#[cfg(test)]
pub fn with_featureset_for_test<T>(id: &str, dir: &Path, run: impl FnOnce() -> T) -> T {
    let previous = TEST_FEATURESET.with(|slot| slot.borrow_mut().replace((id.to_owned(), dir.to_path_buf())));
    let result = run();
    TEST_FEATURESET.with(|slot| *slot.borrow_mut() = previous);
    result
}

fn selected_featureset() -> (Option<String>, PathBuf) {
    #[cfg(test)]
    if let Some((id, dir)) = TEST_FEATURESET.with(|slot| slot.borrow().clone()) {
        return (Some(id), dir);
    }
    (std::env::var("RID_MOCK_FEATURESET").ok(), featuresets_dir())
}

fn session_key(store: &NativeStore, featureset_id: &str) -> String {
    format!("{}|{featureset_id}", store.root().to_string_lossy().to_lowercase())
}

fn with_session<T>(store: &NativeStore, run: impl FnOnce(&mut MockSession) -> T) -> T {
    let (selected, dir) = selected_featureset();
    let key = session_key(store, selected.as_deref().unwrap_or(featureset::DEFAULT_FEATURESET_ID));
    let mut guard = sessions().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let session = guard.entry(key).or_insert_with(|| {
        let (featureset, warning) = load_featureset_or_fallback(selected.as_deref(), &dir);
        let state = initial_state(&featureset);
        MockSession { featureset, warning, state, telemetry: None, telemetry_generation: 0, voltage_offset_v: 0.0 }
    });
    run(session)
}

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------

/// Serve one channel from the native mock.
///
/// 'None' means the channel is served by an existing native store arm (for
/// example profiles-list/device-get). In mock mode the caller treats an
/// unserved channel as a closed failure - never as a reason to reach the
/// Electron broker or a live backend call.
pub fn invoke(cmd: &str, args: &Value, store: &NativeStore) -> Option<MockResult> {
    let result = dispatch(cmd, args, store)?;
    // JavaScript has one number type: an integral float serializes as an
    // integer. Normalize once so every reply compares equal to the oracle.
    Some(result.map(|reply| match reply {
        MockReply::Json(mut value) => { js_numbers(&mut value); MockReply::Json(value) }
        other => other,
    }))
}

fn js_numbers(value: &mut Value) {
    match value {
        Value::Number(number) => {
            if let Some(float) = number.as_f64() {
                if float.is_finite() && float.fract() == 0.0 && float.abs() < 9e15 {
                    *value = json!(float as i64);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(js_numbers),
        Value::Object(map) => map.values_mut().for_each(js_numbers),
        _ => {}
    }
}

fn dispatch(cmd: &str, args: &Value, store: &NativeStore) -> Option<MockResult> {
    match cmd {
        // Store-backed channels stay on their native arms.
        "profiles-list" | "profiles-save" | "device-get" => None,
        "list-devices" => Some(with_session(store, |session| {
            no_payload(cmd, args)?;
            Ok(MockReply::json(Value::Array(identity::build_inventory(&session.featureset))))
        })),
        "device-set" => Some(device_set(cmd, args, store)),
        "get-capabilities" => Some(with_session(store, |session| {
            let device_id = device_id_arg(cmd, args)?;
            let _ = device_id;
            Ok(MockReply::json(caps_for(session, store)?))
        })),
        "get-current-settings" => Some(with_session(store, |session| {
            device_id_arg(cmd, args)?;
            Ok(MockReply::json(current_settings(session)))
        })),
        "health" => Some(with_session(store, |session| {
            no_payload(cmd, args)?;
            Ok(MockReply::json(json!({
                "backend": "mock",
                "igclLoaded": true,
                "driverVersion": format!("{} (mock fixture)", session.featureset.driver_version()),
                "levelZeroOk": true,
            })))
        })),
        // The isolated native mock cannot start a real Arc Sleep policy or
        // Stability workload. Report that mock-only idle state with the full
        // snapshot shape (including additive policy/pause fields); never infer
        // live-host idleness from a failed read.
        "arc-sleep-state-get" => Some((|| {
            no_payload(cmd, args)?;
            Ok(MockReply::json(json!({
                "rtssAvailable": false, "activeLimiter": null, "limiterRoute": null,
                "limiterDeviceName": null, "limiterDeviceKey": null,
                "liveAdjustmentSupported": false, "frameLimitEffectiveNow": false,
                "baseCapFps": null, "baseFrameLimit": null, "currentFrameLimitFps": null,
                "effectiveCapFps": null, "policy": null, "status": "disabled", "message": null,
                "idleEnabled": false, "adaptiveEnabled": false, "baseCapEnabled": false,
                "limiterPaused": false, "journalProtected": false, "protectedLimiter": null,
                "diagnostics": {"gpuUtilPct": null, "reportedFps": null, "fpsStatus": "disabled", "fastAdjustmentApplied": false}
            })))
        })()),
        "stability-run-status" => Some((|| {
            let items = wire_args(args)?;
            if items.len() > 1 || items.first().is_some_and(|item| !matches!(item, WireValue::String(_) | WireValue::Undefined | WireValue::Null)) {
                return Err(format!("{cmd}: invalid run id"));
            }
            Ok(MockReply::json(Value::Null))
        })()),
        "sysinfo:get" => Some((|| {
            no_payload(cmd, args)?;
            Ok(MockReply::json(fixtures::sysinfo().clone()))
        })()),
        "pcie:check-link" => Some((|| {
            let items = wire_args(args)?;
            if items.len() != 1 { return Err("pcie:check-link expects one request".into()); }
            let request = items.into_iter().next().unwrap().into_json()?;
            Ok(MockReply::json(super::pci_state_query::mock_reply(&request)))
        })()),
        "oc-mode-get" => Some(oc_mode_get(cmd, args, store)),
        "oc-mode-set" => Some(oc_mode_set(cmd, args, store)),
        "waiver-get" => Some(waiver_get(cmd, args, store)),
        "waiver-accept" => Some(waiver_accept(cmd, args, store)),
        "graphics:get" => Some(with_session(store, |session| {
            device_id_arg(cmd, args)?;
            Ok(MockReply::json(graphics_state(session)))
        })),
        // Mock Base Cap reads stay coherent with the mock Graphics state
        // instead of failing as an unserved mock channel.
        "arc-sleep-base-cap-get" => Some(with_session(store, |session| {
            let items = wire_args(args)?;
            if items.is_empty() || items.len() > 2 { return Err(format!("{cmd}: expects a device id and optional expected device key")); }
            match &items[0] {
                WireValue::Number(number) if number.as_u64().is_some() => {}
                _ => return Err(format!("{cmd}: invalid device id")),
            }
            match items.get(1) {
                None | Some(WireValue::Undefined) => {}
                Some(WireValue::String(key)) if !key.trim().is_empty() => {}
                Some(_) => return Err("invalid GPU target: expected device key must be a nonempty string".into()),
            }
            Ok(MockReply::json(graphics_state(session)))
        })),
        "display:get" => Some(with_session(store, |session| {
            let items = wire_args(args)?;
            if items.is_empty() || items.len() > 2 { return Err(format!("{cmd}: invalid argument")); }
            match &items[0] {
                WireValue::Number(number) if number.as_u64().is_some() => {}
                _ => return Err(format!("{cmd}: invalid device id")),
            }
            match items.get(1) {
                None | Some(WireValue::Undefined) => {}
                Some(WireValue::String(key)) if !key.trim().is_empty() => {}
                Some(_) => return Err("invalid GPU target: expected device key must be a nonempty string".into()),
            }
            Ok(MockReply::json(display_state(session)))
        })),
        "power-limits:read" => Some(with_session(store, |session| {
            device_id_arg(cmd, args)?;
            let caps = caps_for(session, store)?;
            let power = session.state.get("powerLimitW").and_then(Value::as_f64);
            let Some(power) = power else { return Ok(MockReply::json(Value::Null)); };
            let units = caps.pointer("/ranges/powerLimitW/units").and_then(Value::as_str);
            if units.is_some_and(|units| units != "W" && units != "%") {
                return Ok(MockReply::json(Value::Null));
            }
            let device_name = caps.get("deviceName").and_then(Value::as_str).unwrap_or("");
            let watts = if units == Some("%") && battlemage(device_name) {
                power * 190.0 / 100.0
            } else { power };
            Ok(MockReply::json(json!({"sustainedW": number(watts), "burstW": number(watts), "peakW": 800})))
        })),
        "voltage-offset:read" => Some(with_session(store, |session| {
            device_id_arg(cmd, args)?;
            Ok(MockReply::json(json!({
                "ok": true,
                "targetV": 1.028,
                "offsetV": session.voltage_offset_v,
                "frequencyTargetMhz": 2400,
            })))
        })),
        "registry-catalog" => Some((|| {
            no_payload(cmd, args)?;
            Ok(MockReply::json(fixtures::registry_catalog().clone()))
        })()),
        "telemetry-start" => Some(with_session(store, |session| {
            device_id_arg(cmd, args)?;
            start_telemetry(session);
            Ok(MockReply::Undefined)
        })),
        "telemetry-latest" => Some(with_session(store, |session| {
            device_id_arg(cmd, args)?;
            if session.telemetry.is_none() { start_telemetry(session); }
            let row = identity::primary_row(&session.featureset);
            let sample = telemetry_sample(session, &row);
            if let Some(tick) = session.telemetry.as_mut() { *tick += 1; }
            Ok(MockReply::json(sample))
        })),
        "telemetry-stop" => Some(with_session(store, |session| {
            device_id_arg(cmd, args)?;
            session.telemetry = None;
            session.telemetry_generation += 1;
            Ok(MockReply::Undefined)
        })),
        "mock:list-featuresets" => Some(with_session(store, |session| {
            no_payload(cmd, args)?;
            let (_, dir) = selected_featureset();
            let (featuresets, warnings) = list_featuresets(&dir);
            let warning = session.warning.clone().or_else(|| {
                (!warnings.is_empty()).then(|| format!("unloadable mock featureset file(s): {}", warnings.join("; ")))
            });
            Ok(MockReply::json(json!({
                "featuresets": featuresets,
                "current": session.featureset.id(),
                "warning": warning,
            })))
        })),
        "apply-settings" => Some(apply_settings(cmd, args, store)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Argument decoding
// ---------------------------------------------------------------------------

fn wire_args(args: &Value) -> Result<Vec<WireValue>, String> {
    match decode(args)? {
        WireValue::Array(items) => Ok(items),
        _ => Err("Expected argument array".into()),
    }
}

fn no_payload(channel: &str, args: &Value) -> Result<(), String> {
    let items = wire_args(args)?;
    if items.is_empty() { Ok(()) } else { Err(format!("{channel} takes no payload")) }
}

fn device_id_arg(channel: &str, args: &Value) -> Result<u64, String> {
    let items = wire_args(args)?;
    if items.len() != 1 { return Err(format!("{channel} expects one device id")); }
    match &items[0] {
        WireValue::Number(number) => number.as_u64().ok_or_else(|| format!("{channel}: invalid device id")),
        _ => Err(format!("{channel}: invalid device id")),
    }
}

fn optional_device_id(channel: &str, args: &Value) -> Result<Option<u64>, String> {
    let items = wire_args(args)?;
    if items.len() != 1 { return Err(format!("{channel} expects one device id")); }
    match &items[0] {
        WireValue::Undefined | WireValue::Null => Ok(None),
        WireValue::Number(number) => number.as_u64().map(Some)
            .ok_or_else(|| format!("{channel}: invalid device id")),
        _ => Err(format!("{channel}: invalid device id")),
    }
}

fn payload_arg(channel: &str, args: &Value) -> Result<Value, String> {
    let items = wire_args(args)?;
    if items.len() < 2 { return Err(format!("{channel} expects a device id and a settings object")); }
    items[1].clone().into_json()
}

// ---------------------------------------------------------------------------
// Store-backed settings
// ---------------------------------------------------------------------------

fn load_settings(store: &NativeStore) -> Result<Value, String> {
    native_json(store, "load-settings", json!([]))
}

fn save_settings(store: &NativeStore, settings: &Value) -> Result<(), String> {
    native_json(store, "save-settings", json!([settings]))?;
    Ok(())
}

fn device_key(session: &MockSession) -> String {
    identity::primary_row(&session.featureset)["deviceKey"].as_str().unwrap_or_default().to_owned()
}

fn mode_for(settings: &Value, key: &str) -> String {
    settings.get("ocModes").and_then(|modes| modes.get(key)).and_then(Value::as_str)
        .or_else(|| settings.get("ocMode").and_then(Value::as_str))
        .unwrap_or("stock").to_owned()
}

fn waiver_for(settings: &Value) -> bool {
    settings.get("waiverAccepted") == Some(&Value::Bool(true))
}

fn caps_for(session: &MockSession, store: &NativeStore) -> Result<Value, String> {
    let settings = load_settings(store)?;
    let row = identity::primary_row(&session.featureset);
    let key = row["deviceKey"].as_str().unwrap_or_default();
    Ok(identity::mock_caps(&session.featureset, &row, &mode_for(&settings, key), waiver_for(&settings)))
}

// ---------------------------------------------------------------------------
// Device selection
// ---------------------------------------------------------------------------

fn device_set(channel: &str, args: &Value, store: &NativeStore) -> MockResult {
    with_session(store, |session| {
        let items = wire_args(args)?;
        let payload = items.first().cloned().unwrap_or(WireValue::Undefined).into_json()?;
        let (device_id, requested_key) = match &payload {
            Value::Object(map) => (map.get("deviceId").cloned(), map.get("deviceKey").cloned()),
            other => (Some(other.clone()), None),
        };
        let device_id = device_id.as_ref().and_then(Value::as_u64)
            .ok_or_else(|| format!("{channel}: invalid device id"))?;
        let inventory = identity::build_inventory(&session.featureset);
        let row = inventory.iter().find(|row| row.get("id").and_then(Value::as_u64) == Some(device_id))
            .ok_or_else(|| format!("unknown device id {device_id}"))?;
        let key = row.get("deviceKey").and_then(Value::as_str)
            .ok_or_else(|| format!("{channel}: selected device has no durable identity"))?
            .to_owned();
        if let Some(requested) = requested_key.filter(|value| !value.is_null()) {
            if requested.as_str() != Some(key.as_str()) {
                return Err(format!("device key mismatch for device id {device_id}"));
            }
        }
        let mut settings = load_settings(store)?;
        if !settings.is_object() { settings = json!({}); }
        settings["deviceId"] = json!(device_id);
        settings["deviceKey"] = json!(key);
        save_settings(store, &settings)?;
        Ok(MockReply::json(json!({"deviceId": device_id, "deviceKey": key})))
    })
}

// ---------------------------------------------------------------------------
// Capabilities / state
// ---------------------------------------------------------------------------

fn canonical_default(fs: &Featureset, canonical: &str) -> Value {
    fs.ranges().get(canonical).and_then(|range| range.get("default")).cloned().unwrap_or(Value::Null)
}

fn initial_state(fs: &Featureset) -> Value {
    let mut state = Map::new();
    state.insert("gpuLock".into(), if fs.supports("gpuLock") { json!({"voltageV": 0, "freqMhz": 0}) } else { Value::Null });
    state.insert("vfCurve".into(), fs.vf_curve().cloned().unwrap_or(Value::Null));
    state.insert("vfCurveDefault".into(), fs.vf_curve().cloned().unwrap_or(Value::Null));
    state.insert("fanMode".into(), if fs.has_fan() { json!("curve") } else { Value::Null });
    state.insert("fanCurve".into(), if fs.has_fan() { fixtures::default_fan_curve() } else { Value::Null });
    state.insert("fixedFanPct".into(), Value::Null);
    for (control, canonical) in featureset::CONTROL_TO_CANONICAL {
        let value = if fs.supports(control) && fs.ranges().contains_key(*canonical) {
            canonical_default(fs, canonical)
        } else { Value::Null };
        state.insert((*canonical).into(), value);
    }
    Value::Object(state)
}

fn current_settings(session: &MockSession) -> Value {
    let state = &session.state;
    let curve = state.get("fanCurve").and_then(Value::as_array);
    let flat_curve = state.get("fanMode").and_then(Value::as_str) == Some("curve")
        && curve.is_some_and(|points| points.len() >= 2 && points.iter().all(|point| {
            let speed = point.get("speedPct").and_then(Value::as_f64);
            let first = points[0].get("speedPct").and_then(Value::as_f64);
            matches!((speed, first), (Some(speed), Some(first)) if (speed - first).abs() <= 1.0)
        }));
    json!({
        "powerLimitW": state.get("powerLimitW").cloned().unwrap_or(Value::Null),
        "gpuVoltOffsetV": state.get("gpuVoltOffsetV").cloned().unwrap_or(Value::Null),
        "gpuFreqOffsetMhz": state.get("gpuFreqOffsetMhz").cloned().unwrap_or(Value::Null),
        "tempLimitC": state.get("tempLimitC").cloned().unwrap_or(Value::Null),
        "vramFreqOffsetGts": state.get("vramFreqOffsetGts").cloned().unwrap_or(Value::Null),
        "vramVoltOffsetV": state.get("vramVoltOffsetV").cloned().unwrap_or(Value::Null),
        "gpuLock": state.get("gpuLock").cloned().unwrap_or(Value::Null),
        "vfCurve": state.get("vfCurve").cloned().unwrap_or(Value::Null),
        "vfCurveDefault": state.get("vfCurveDefault").cloned().unwrap_or(Value::Null),
        "fanMode": if flat_curve { json!("fixed") } else { state.get("fanMode").cloned().unwrap_or(Value::Null) },
        "fanCurve": state.get("fanCurve").cloned().unwrap_or(Value::Null),
        "fixedFanPct": if flat_curve {
            curve.and_then(|points| points.first()).and_then(|point| point.get("speedPct")).cloned().unwrap_or(Value::Null)
        } else { state.get("fixedFanPct").cloned().unwrap_or(Value::Null) },
    })
}

// ---------------------------------------------------------------------------
// Apply
// ---------------------------------------------------------------------------

/// Emit an integral float as a JSON integer so the mock's numbers compare
/// equal to the oracle's JavaScript numbers.
fn number(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9e15 { json!(value as i64) } else { json!(value) }
}

fn canonical_to_control(canonical: &str) -> Option<&'static str> {
    featureset::CONTROL_TO_CANONICAL.iter().find(|(_, key)| *key == canonical).map(|(control, _)| *control)
}

fn clamp_and_snap(value: f64, range: &Value) -> f64 {
    let min = range.get("min").and_then(Value::as_f64).unwrap_or(0.0);
    let max = range.get("max").and_then(Value::as_f64).unwrap_or(0.0);
    let step = range.get("step").and_then(Value::as_f64).unwrap_or(0.0);
    if !value.is_finite() { return min; }
    let snapped = if step > 0.0 {
        let snapped = min + ((value - min) / step).round() * step;
        (snapped / step).round() * step
    } else { value };
    max.min(min.max(snapped))
}

fn apply_settings(channel: &str, args: &Value, store: &NativeStore) -> MockResult {
    with_session(store, |session| {
        let items = wire_args(args)?;
        match items.first() {
            Some(WireValue::Number(number)) if number.as_u64().is_some() => {}
            _ => return Err(format!("{channel}: invalid device id")),
        }
        let payload = payload_arg(channel, args)?;
        let caps = caps_for(session, store)?;
        let mut result = json!({"ok": true, "perControl": {}});
        if let Some(entries) = payload.as_object() {
            for (key, value) in entries {
                if value.is_null() { continue; }
                if let Some(control) = canonical_to_control(key) {
                    if caps.pointer(&format!("/controls/{control}")) != Some(&Value::Bool(true)) {
                        result["perControl"][key] = json!({"ok": false, "errorCode": "unsupported", "message": "control not supported on this device"});
                        result["ok"] = json!(false);
                        continue;
                    }
                    let range = caps.pointer(&format!("/ranges/{key}")).cloned().unwrap_or(Value::Null);
                    let clamped = clamp_and_snap(value.as_f64().unwrap_or(0.0), &range);
                    session.state[key] = number(clamped);
                    result["perControl"][key] = json!({"ok": true, "readBackEqual": true});
                } else if key == "gpuLock" {
                    if caps.pointer("/controls/gpuLock") != Some(&Value::Bool(true)) {
                        result["perControl"]["gpuLock"] = json!({"ok": false, "errorCode": "unsupported", "message": "GPU lock not supported on this device"});
                        result["ok"] = json!(false);
                    } else {
                        session.state["gpuLock"] = value.clone();
                        result["perControl"]["gpuLock"] = json!({"ok": true, "readBackEqual": true});
                    }
                } else if key == "vfCurve" {
                    if caps.pointer("/controls/vfCurve") != Some(&Value::Bool(true)) {
                        result["perControl"]["vfCurve"] = json!({"ok": false, "errorCode": "unsupported", "message": "control not supported on this device"});
                        result["ok"] = json!(false);
                    } else {
                        session.state["vfCurve"] = value.clone();
                        result["perControl"]["vfCurve"] = json!({"ok": true, "readBackEqual": true});
                    }
                } else if matches!(key.as_str(), "fanMode" | "fanCurve" | "fixedFanPct") {
                    if caps.pointer("/fan/canControl") != Some(&Value::Bool(true)) {
                        result["perControl"][key] = json!({"ok": false, "errorCode": "unsupported", "message": "fan control is not supported on this device"});
                        result["ok"] = json!(false);
                    } else {
                        session.state[key] = value.clone();
                        result["perControl"][key] = json!({"ok": true, "readBackEqual": true});
                    }
                }
            }
        }
        let units = caps.pointer("/ranges/powerLimitW/units").and_then(Value::as_str);
        let pl_ok = result.pointer("/perControl/powerLimitW/ok") == Some(&Value::Bool(true));
        let pl_value = session.state.get("powerLimitW").and_then(Value::as_f64);
        let pl2_note = match (units, pl_ok, pl_value) {
            (Some("W"), true, Some(value)) => json!({"landed": true, "valueW": value}),
            _ => Value::Null,
        };
        result["pl2Note"] = pl2_note;
        Ok(MockReply::json(json!({"result": result, "state": current_settings(session)})))
    })
}

// ---------------------------------------------------------------------------
// OC mode + waiver
// ---------------------------------------------------------------------------

fn oc_mode_get(channel: &str, args: &Value, store: &NativeStore) -> MockResult {
    with_session(store, |session| {
        let device_id = optional_device_id(channel, args)?;
        let settings = load_settings(store)?;
        if device_id.is_none() {
            return Ok(MockReply::json(json!({"ocMode": settings.get("ocMode").cloned().unwrap_or(json!("stock"))})));
        }
        let key = device_key(session);
        Ok(MockReply::json(json!({"ocMode": mode_for(&settings, &key), "deviceKey": key})))
    })
}

fn oc_mode_set(channel: &str, args: &Value, store: &NativeStore) -> MockResult {
    with_session(store, |session| {
        let items = wire_args(args)?;
        if items.len() != 4 { return Err(format!("{channel} expects mode, device id, device key and current mode")); }
        let mode = match &items[0] { WireValue::String(mode) => mode.clone(), _ => return Err(format!("{channel}: ocMode must be stock or advanced")) };
        if mode != "stock" && mode != "advanced" { return Err(format!("{channel}: ocMode must be stock or advanced")); }
        let device_id = match &items[1] {
            WireValue::Undefined | WireValue::Null => None,
            WireValue::Number(number) => number.as_u64().map(Some).ok_or_else(|| format!("{channel}: invalid device id"))?,
            _ => return Err(format!("{channel}: invalid device id")),
        };
        let expected_key = match &items[2] { WireValue::String(key) => Some(key.clone()), WireValue::Null | WireValue::Undefined => None, _ => return Err(format!("{channel}: expected device key must be a non-empty string or null")) };
        let expected_mode = match &items[3] { WireValue::String(mode) => Some(mode.clone()), WireValue::Null | WireValue::Undefined => None, _ => return Err(format!("{channel}: expected current mode must be stock, advanced or null")) };
        let mut settings = load_settings(store)?;
        let key = device_key(session);
        if let Some(device_id) = device_id {
            let inventory = identity::build_inventory(&session.featureset);
            if !inventory.iter().any(|row| row.get("id").and_then(Value::as_u64) == Some(device_id)) {
                return Err(format!("unknown device id {device_id}"));
            }
            if expected_key.as_deref().is_some_and(|expected| expected != key) {
                return Err(format!("{channel}: device key mismatch"));
            }
            if expected_mode.as_deref().is_some_and(|expected| expected != mode_for(&settings, &key)) {
                return Err(format!("{channel}: current mode changed"));
            }
            let mut modes = settings.get("ocModes").and_then(Value::as_object).cloned().unwrap_or_default();
            modes.insert(key.clone(), json!(mode));
            settings["ocModes"] = Value::Object(modes);
        } else if settings.get("ocMode").and_then(Value::as_str) != Some(mode.as_str()) {
            settings["ocMode"] = json!(mode);
        }
        save_settings(store, &settings)?;
        Ok(MockReply::json(if device_id.is_some() { json!({"ocMode": mode, "deviceKey": key}) } else { json!({"ocMode": mode}) }))
    })
}

fn waiver_get(channel: &str, args: &Value, store: &NativeStore) -> MockResult {
    with_session(store, |session| {
        device_id_arg(channel, args)?;
        let caps = caps_for(session, store)?;
        if caps.get("overclockingSupported") == Some(&Value::Bool(false)) {
            return Ok(MockReply::json(json!({"accepted": false, "required": false})));
        }
        let settings = load_settings(store)?;
        Ok(MockReply::json(json!({"accepted": waiver_for(&settings), "required": true})))
    })
}

fn waiver_accept(channel: &str, args: &Value, store: &NativeStore) -> MockResult {
    with_session(store, |session| {
        // The preload forwards the optional expectedTarget the native host
        // uses for its same-target proof. The mock has one fixture device and
        // never touches hardware, so it validates the device id and ignores
        // the target - the same shape as the native handler.
        let items = wire_args(args)?;
        if items.is_empty() || items.len() > 2 {
            return Err(format!("{channel} expects one device id and an optional target"));
        }
        match &items[0] {
            WireValue::Number(number) if number.as_u64().is_some() => {}
            _ => return Err(format!("{channel}: invalid device id")),
        }
        let caps = caps_for(session, store)?;
        if caps.get("overclockingSupported") == Some(&Value::Bool(false)) {
            return Ok(MockReply::json(json!({"accepted": false, "required": false})));
        }
        let mut settings = load_settings(store)?;
        if !settings.is_object() { settings = json!({}); }
        settings["waiverAccepted"] = json!(true);
        save_settings(store, &settings)?;
        Ok(MockReply::json(json!({"accepted": true, "required": true})))
    })
}

// ---------------------------------------------------------------------------
// Graphics / Display (fixtures, never the real modules)
// ---------------------------------------------------------------------------

fn battlemage(device_name: &str) -> bool {
    let lower = device_name.to_lowercase();
    if lower.contains("battlemage") { return true; }
    // \bB\d{2,4}\b
    let bytes = lower.as_bytes();
    let mut index = 0;
    while index + 1 < bytes.len() {
        if bytes[index] == b'b' && (index == 0 || !bytes[index - 1].is_ascii_alphanumeric()) {
            let mut end = index + 1;
            while end < bytes.len() && bytes[end].is_ascii_digit() { end += 1; }
            let digits = end - index - 1;
            if (2..=4).contains(&digits) && (end == bytes.len() || !bytes[end].is_ascii_alphanumeric()) {
                return true;
            }
        }
        index += 1;
    }
    false
}

fn graphics_state(session: &MockSession) -> Value {
    let mut state = fixtures::graphics().clone();
    let device_name = identity::primary_row(&session.featureset)["name"].as_str().unwrap_or("").to_owned();
    let supported = state.get_mut("supported").and_then(Value::as_object_mut);
    if let Some(supported) = supported {
        if battlemage(&device_name) { supported.insert("prebuiltShaderDownload".into(), json!(true)); }
        else { supported.remove("prebuiltShaderDownload"); }
    }
    state["frameLimitSource"] = json!("igcl");
    state["frameLimitLiveChange"] = json!(false);
    state
}

fn display_state(session: &MockSession) -> Value {
    let row = identity::primary_row(&session.featureset);
    let key = row.get("deviceKey").cloned().unwrap_or(Value::Null);
    let name = row.get("name").cloned().unwrap_or(Value::Null);
    let mut state = fixtures::display().clone();
    state["deviceKey"] = key.clone();
    state["adapterName"] = name.clone();
    if let Some(displays) = state.get_mut("displays").and_then(Value::as_array_mut) {
        for display in displays {
            let suffix = display.get("displayKey").and_then(Value::as_str)
                .and_then(|key| key.split("|display|").nth(1)).unwrap_or("mock-encoder-0").to_owned();
            display["displayKey"] = json!(format!("{}|display|{}", key.as_str().unwrap_or(""), suffix));
            display["adapterName"] = name.clone();
        }
    }
    state
}

// ---------------------------------------------------------------------------
// Telemetry
// ---------------------------------------------------------------------------

fn start_telemetry(session: &mut MockSession) {
    session.telemetry_generation += 1;
    session.telemetry = Some(0);
}

fn telemetry_sample(session: &MockSession, row: &Value) -> Value {
    let tick = session.telemetry.unwrap_or(0);
    let fs = &session.featureset;
    let telemetry = fs.telemetry();
    let power_w = telemetry.get("powerW").and_then(Value::as_f64).unwrap_or(0.0);
    let temp_base = telemetry.get("tempCBase").and_then(Value::as_f64).unwrap_or(0.0);
    let clock_base = telemetry.get("gpuClockBaseMhz").and_then(Value::as_f64).unwrap_or(0.0);
    let mem_clock = telemetry.get("memClockMhz").and_then(Value::as_f64).unwrap_or(0.0);
    let fan_rpm = telemetry.get("fanRpm").cloned().unwrap_or(Value::Null);
    let key = row.get("deviceKey").cloned().unwrap_or(Value::Null);
    let mut keys = vec![key.clone()];
    if let Some(aliases) = row.get("deviceKeys").and_then(Value::as_array) {
        for alias in aliases {
            if *alias != key { keys.push(alias.clone()); }
        }
    }
    json!({
        "deviceId": 0,
        "deviceKey": key,
        "deviceKeys": keys,
        "deviceName": row.get("name").cloned().unwrap_or(Value::Null),
        "sessionGeneration": session.telemetry_generation,
        "cpuUtilPct": 42,
        "cpuTempC": 61,
        "cpuFreqMhz": 4300,
        "gpuMemUsedBytes": 2971324416u64,
        "gpuMemorySource": "dedicated",
        "cpuPowerW": 125.5,
        "gpuUtilPct": 42,
        "memoryUsedBytes": 12400000000u64,
        "t": 9662.768701 + tick as f64 * 0.5,
        "gpuClockMhz": number(clock_base + tick as f64 * 100.0),
        "memClockMhz": number(mem_clock),
        "tempC": number(temp_base + (tick % 30) as f64),
        "vramTempC": number(temp_base + 8.0 + (tick % 10) as f64),
        "gpuVoltageV": 0.652,
        "gpuEnergyJ": number(395809.938172 + tick as f64 * (power_w * 0.5)),
        "fanRpm": fan_rpm,
        "utilPct": 42,
        "throttle": {
            "power": false,
            "temp": tick % 10 == 9,
            "current": false,
            "voltage": false,
            "util": false,
        },
    })
}

// ---------------------------------------------------------------------------
// Tests: golden parity for both shipped featuresets
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::services::{invoke as service_invoke, ServiceContext};
    use crate::backend::native_system::BuildKind;
    use crate::backend::wire::{decode as wire_decode, encode_json, WireValue};
    use serde_json::Map;

    fn golden_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("backend").join("fixtures").join("mock-golden")
    }

    fn featureset_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("mock").join("featuresets")
    }

    fn normalize(value: &Value, store_dir: &str, key: Option<&str>) -> Value {
        match value {
            Value::String(text) => {
                let replaced = text.replace(store_dir, "<storeDir>");
                if key.is_some_and(|key| matches!(key, "createdAt" | "updatedAt" | "savedAt" | "lastUpdated"))
                    && replaced.as_bytes().get(4) == Some(&b'-') {
                    Value::String("<timestamp>".into())
                } else {
                    Value::String(replaced)
                }
            }
            Value::Array(items) => Value::Array(items.iter().map(|item| normalize(item, store_dir, None)).collect()),
            Value::Object(map) => {
                let telemetry_sample = map.contains_key("gpuClockMhz") || map.contains_key("gpuEnergyJ") || map.contains_key("memClockMhz");
                let mut out = Map::new();
                for (child_key, child) in map {
                    if child_key == "sessionGeneration" { out.insert(child_key.clone(), Value::String("<generation>".into())); continue; }
                    if child_key == "t" && telemetry_sample { out.insert(child_key.clone(), Value::String("<timestamp>".into())); continue; }
                    out.insert(child_key.clone(), normalize(child, store_dir, Some(child_key)));
                }
                Value::Object(out)
            }
            other => other.clone(),
        }
    }

    fn golden_reply(reply: &Value) -> Value {
        match wire_decode(reply).expect("wire reply") {
            WireValue::Undefined => json!({"$undefined": true}),
            value => {
                let json = value.into_json().expect("ordinary JSON reply");
                // Non-finite numbers cannot come back as ordinary JSON; the
                // golden sentinel covers them if they ever do.
                json
            }
        }
    }

    fn run_featureset(id: &str) {
        let dir = golden_dir().join(id);
        let index: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("index.json")).unwrap()).unwrap();
        let root = std::env::temp_dir().join(format!("arc-mock-parity-{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&root).unwrap();
        let store = NativeStore::new(root.clone(), "advanced").unwrap();
        let context = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        let store_dir = root.to_string_lossy().into_owned();
        with_featureset_for_test(id, &featureset_dir(), || {
            for case in index["cases"].as_array().unwrap() {
                let file = case["file"].as_str().unwrap();
                let document: Value = serde_json::from_str(&std::fs::read_to_string(golden_dir().join(file)).unwrap()).unwrap();
                let channel = document["channel"].as_str().unwrap();
                let args = encode_json(&document["request"]["args"]).unwrap();
                let reply = service_invoke(channel, &args, context)
                    .unwrap_or_else(|| panic!("{id}/{file}: channel {channel} was not claimed in mock mode"))
                    .unwrap_or_else(|error| panic!("{id}/{file}: channel {channel} failed: {error}"));
                let mut actual = normalize(&golden_reply(&reply), &store_dir, None);
                // The oracle is JavaScript: an integral float and an integer
                // are the same value (JSON.stringify(1.0) === "1").
                js_numbers(&mut actual);
                let expected = document["response"].clone();
                assert_eq!(actual, expected, "{id}/{file} ({channel})");
            }
        });
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn golden_parity_b580() { run_featureset("b580"); }

    #[test]
    fn golden_parity_a770() { run_featureset("a770"); }

    #[test]
    fn unserved_channels_fail_closed_instead_of_reaching_the_broker() {
        let root = std::env::temp_dir().join(format!("arc-mock-closed-{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&root).unwrap();
        let store = NativeStore::new(root.clone(), "advanced").unwrap();
        let context = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        let reply = service_invoke("vendor-info:get", &json!({"t":"array","v":[]}), context)
            .expect("mock mode always claims the channel");
        assert_eq!(reply.unwrap_err(), "vendor-info:get is not available in mock mode");
        let _ = std::fs::remove_dir_all(&root);
    }
}
