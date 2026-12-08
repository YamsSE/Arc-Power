//! Sysman voltage-target policy (legacy Alchemist frequency-domain API).
//! The adapter supplies raw driver values; this module owns unit inference,
//! the -200 mV write floor, waiver gating, target preservation, and read-back.
use serde::Serialize;
use serde_json::{json, Value};

pub const ALCHEMIST_NEGATIVE_VOLT_OFFSET_MIN_V: f64 = -0.200;
pub const VOLT_EPSILON: f64 = 0.0005;

/// The nine fixed Sysman failure sites. Producers tag their result with these
/// constants and the boot diagnostics layer allowlists exactly this set, so a
/// new site cannot be added without reaching the allowlist as well.
pub const STAGE_READ_BEFORE: &str = "read-before";
pub const STAGE_SCALE: &str = "scale";
pub const STAGE_TARGET: &str = "target";
pub const STAGE_FREQUENCY: &str = "frequency";
pub const STAGE_SET_MODE: &str = "set-mode";
pub const STAGE_SET_FREQUENCY_TARGET: &str = "set-frequency-target";
pub const STAGE_SET_VOLTAGE_TARGET: &str = "set-voltage-target";
pub const STAGE_READ_AFTER: &str = "read-after";
pub const STAGE_VERIFY: &str = "verify";
pub const FAILURE_SITES: [&str; 9] = [
    STAGE_READ_BEFORE, STAGE_SCALE, STAGE_TARGET, STAGE_FREQUENCY, STAGE_SET_MODE,
    STAGE_SET_FREQUENCY_TARGET, STAGE_SET_VOLTAGE_TARGET, STAGE_READ_AFTER, STAGE_VERIFY,
];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VoltageReading {
    pub target_native: f64,
    pub offset_native: f64,
    pub frequency_target_mhz: Option<f64>,
    pub state_voltage_native: Option<f64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VoltageCapabilities {
    pub max_factory_default_voltage: f64,
    pub min_oc_voltage_offset: f64,
    pub max_oc_voltage_offset: f64,
    pub max_oc_voltage: f64,
}

pub trait SysmanVoltage {
    fn read_voltage(&mut self) -> Result<VoltageReading, u32>;
    fn max_frequency_mhz(&self) -> f64;
    fn read_capabilities(&mut self) -> Option<VoltageCapabilities>;
    fn set_mode(&mut self, mode: u32) -> u32;
    fn set_frequency_target(&mut self, mhz: f64) -> u32;
    fn set_voltage_target(&mut self, target_native: f64, offset_native: f64) -> u32;
    /// Optional informational replay; the caller already holds the IGCL waiver.
    fn apply_waiver(&mut self) -> Option<u32>;
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VoltageRequest {
    pub offset_v: f64,
    pub target_v: Option<f64>,
    pub frequency_target_mhz: Option<f64>,
    pub waiver_accepted: bool,
}

/// Numeric context for one Sysman voltage failure, harvested exclusively from
/// readings this apply already performed (the pre-write read, the derived
/// request values and the chosen native scale). It never triggers an extra
/// driver read and never carries a string. A non-finite or unavailable value
/// serializes as null.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SysmanContext {
    pub scale: Option<f64>,
    pub requested_offset_v: Option<f64>,
    pub offset_v: Option<f64>,
    pub target_v: Option<f64>,
    pub target_native: Option<f64>,
    pub offset_native: Option<f64>,
    pub frequency_target_mhz: Option<f64>,
    pub baseline_target_native: Option<f64>,
    pub baseline_offset_native: Option<f64>,
    pub baseline_frequency_mhz: Option<f64>,
}

fn finite_or_none(value: f64) -> Option<f64> {
    value.is_finite().then_some(value)
}

/// Attach the fixed failure site and the already-harvested numeric context.
/// This only promotes values the apply already knows; it never probes.
fn sysman_failure(mut value: Value, stage: &'static str, context: SysmanContext) -> Value {
    // Every caller passes the object built by fail()/ze_failure/setter_failure.
    // Overwriting a scalar would silently discard the driver text, so a
    // non-object is left untouched (and trips the debug assertion in tests).
    let Some(object) = value.as_object_mut() else {
        debug_assert!(false, "sysman_failure requires an object");
        return value;
    };
    object.insert("sysmanStage".into(), json!(stage));
    object.insert("sysmanContext".into(), serde_json::to_value(context).unwrap_or(Value::Null));
    value
}

fn fail(code: &str, message: impl Into<String>) -> Value {
    json!({"ok": false, "errorCode": code, "message": message.into()})
}

fn finish(value: Value) -> Value { value }

/// Once a driver setter is attempted, even a failure status does not prove it
/// left the prior mode/frequency/voltage intact. This API cannot currently
/// capture and restore the previous OC mode, so expose the uncertain state.
fn partial_failure(mut value: Value) -> Value {
    value["stateMayHaveChanged"] = json!(true);
    value["message"] = json!(format!("{} Driver state may have changed; refresh before another apply.",
        value["message"].as_str().unwrap_or("Sysman voltage apply failed.")));
    value
}

pub fn describe_ze_result(code: u32) -> &'static str {
    match code {
        0x0000_0000 => "SUCCESS",
        0x0000_0001 => "NOT_READY",
        0x7800_0001 => "ERROR_UNINITIALIZED",
        0x7800_0002 => "ERROR_DEVICE_LOST",
        0x7800_0003 => "ERROR_INVALID_ARGUMENT",
        0x7800_0004 => "ERROR_OUT_OF_HOST_MEMORY",
        0x7800_0005 => "ERROR_OUT_OF_DEVICE_MEMORY",
        0x7800_0006 => "ERROR_MODULE_BUILD_FAILURE",
        0x7800_0007 => "ERROR_MODULE_LINK_FAILURE",
        0x7800_0008 => "ERROR_INSUFFICIENT_PERMISSIONS",
        0x7800_0009 => "ERROR_NOT_AVAILABLE",
        0x7800_000a => "ERROR_NOT_IMPLEMENTED",
        0x7800_000b => "ERROR_INVALID_NULL_HANDLE",
        0x7800_000c => "ERROR_INVALID_NULL_POINTER",
        0x7800_000d => "ERROR_INVALID_SIZE",
        0x7800_000e => "ERROR_UNSUPPORTED_SIZE",
        0x7800_000f => "ERROR_UNSUPPORTED_VERSION",
        0x7800_0010 => "ERROR_INVALID_FORMAT",
        0x7800_0011 => "ERROR_INVALID_SYNCHRONIZATION_OBJECT",
        0x7800_0012 => "ERROR_INVALID_ENUMERATION",
        0x7800_0013 => "ERROR_UNSUPPORTED_ENUMERATION",
        0x7800_0014 => "ERROR_UNSUPPORTED_IMAGE_FORMAT",
        0x7800_0015 => "ERROR_INVALID_NATIVE_BINARY",
        0x7800_0016 => "ERROR_INVALID_GLOBAL_NAME",
        0x7800_0017 => "ERROR_INVALID_KERNEL_NAME",
        0x7800_0018 => "ERROR_INVALID_FUNCTION_NAME",
        0x7800_0019 => "ERROR_INVALID_GROUP_SIZE_DIMENSION",
        0x7800_001a => "ERROR_INVALID_GLOBAL_WIDTH_DIMENSION",
        0x7800_001b => "ERROR_INVALID_KERNEL_ARGUMENT_INDEX",
        0x7800_001c => "ERROR_INVALID_KERNEL_ARGUMENT_SIZE",
        0x7800_001d => "ERROR_INVALID_KERNEL_ATTRIBUTE_VALUE",
        0x7800_001e => "ERROR_INVALID_MODULE_UNLINKED",
        0x7800_001f => "ERROR_INVALID_COMMAND_LIST_TYPE",
        0x7800_0020 => "ERROR_OVERLAPPING_REGIONS",
        0x7800_0021 => "ERROR_UNKNOWN",
        0x7800_0022 => "ERROR_UNSUPPORTED_FEATURE",
        0x7800_0023 => "ERROR_INVALID_OVERCLOCK_SETTING",
        0x7800_0024 => "ERROR_OVERCLOCK_NOT_SUPPORTED",
        0x7800_0025 => "ERROR_OVERCLOCK_OUT_OF_RANGE",
        0x7800_0026 => "ERROR_OVERCLOCK_WAIVER_NOT_SET",
        0x7800_0027 => "ERROR_OVERCLOCK_IGNORE_VOLTAGE_LIMIT_REQUIRED",
        0x7800_0028 => "ERROR_OVERCLOCK_INSUFFICIENT_PERMISSIONS",
        0x7800_0029 => "ERROR_INVALID_DEVICE",
        0x7800_002c => "ERROR_OPERATIONS_SYNCHRONIZATION",
        0x7800_0030 => "ERROR_INVALID_OVERCLOCK_VOLTAGE",
        0x7800_0032 => "ERROR_OVERCLOCK_FAILURE",
        0x7000_0001 => "ERROR_DEVICE_LOST",
        0x7001_0001 => "ERROR_NOT_AVAILABLE",
        0x7fff_fffe => "ERROR_UNKNOWN",
        _ => "UNKNOWN",
    }
}

fn ze_failure(code: u32) -> Value {
    let name = describe_ze_result(code);
    fail(name, format!("{name} (0x{code:08x})"))
}

fn setter_failure(stage: &str, code: u32) -> Value {
    let name = describe_ze_result(code);
    fail(name, format!("{stage} failed: {name} (0x{code:08x})"))
}

fn voltage_set_failure(stage: &str, code: u32) -> Value {
    partial_failure(setter_failure(stage, code))
}

/// Undo the overclock mode a mid-sequence write enabled.
///
/// `zesFrequencyOcSetMode(2)` succeeded, so the OC mode is on even when a later
/// setter fails. Sysman exposes no OC-mode getter, so the best available proof
/// is the `set_mode(0)` result plus a fresh read whose voltage offset is clear.
/// When that cannot be established the apply is `cleanup-pending` and names
/// what the driver still reports.
fn restore_oc_mode(backend: &mut dyn SysmanVoltage, cause: Value) -> Value {
    let cause_message = cause["message"].as_str().unwrap_or("Sysman voltage apply failed.").to_owned();
    let set_result = backend.set_mode(0);
    let read_back = backend.read_voltage().ok();
    let scale = read_back.as_ref().map(read_scale).unwrap_or(1.0);
    let offset_clear = read_back.as_ref().is_some_and(|reading| {
        reading.offset_native.is_finite() && (reading.offset_native / scale).abs() <= VOLT_EPSILON
    });
    let verified = set_result == 0 && offset_clear;
    let read_back_json = read_back.as_ref().map(|reading| {
        let mut value = json!({
            "offsetV": if reading.offset_native.is_finite() { json!(reading.offset_native / scale) } else { Value::Null },
        });
        if reading.target_native.is_finite() { value["targetV"] = json!(reading.target_native / scale); }
        if let Some(frequency) = reading.frequency_target_mhz.filter(|value| value.is_finite() && *value > 0.0) {
            value["frequencyTargetMhz"] = json!(frequency);
        }
        value
    }).unwrap_or(Value::Null);
    let rollback_message = if verified {
        "the overclock mode was disabled and the voltage offset read-back is clear"
    } else if set_result != 0 {
        "disabling the overclock mode failed; the OC mode state could not be verified"
    } else {
        "the overclock mode setter accepted, but the read-back does not show a cleared voltage offset"
    };
    let mut result = cause;
    result["stateMayHaveChanged"] = json!(true);
    result["rollback"] = json!({
        "attempted": true,
        "ok": verified,
        "mode": 0,
        "setResult": set_result,
        "readBack": read_back_json,
        "message": rollback_message,
    });
    if verified {
        result["message"] = json!(format!(
            "{cause_message} The overclock mode was disabled; Sysman exposes no OC-mode getter, so the mode state is inferred from a clear voltage-offset read-back."
        ));
    } else {
        result["errorCode"] = json!("cleanup-pending");
        result["message"] = json!(format!(
            "{cause_message} The overclock mode could not be verified off (zesFrequencyOcSetMode(0) result 0x{set_result:08x}); the previous OC mode, frequency and voltage target may still be applied. Refresh before another apply."
        ));
    }
    result
}

fn voltage_from_native(value: f64) -> Option<f64> {
    if !value.is_finite() { return None; }
    Some(if value.abs() > 10.0 { value / 1000.0 } else { value })
}

fn native_scale(caps: Option<VoltageCapabilities>) -> f64 {
    let Some(caps) = caps else { return 1000.0; };
    [
        caps.max_factory_default_voltage,
        caps.max_oc_voltage,
        caps.min_oc_voltage_offset,
        caps.max_oc_voltage_offset,
    ]
    .into_iter()
    .any(|value| value.is_finite() && value.abs() > 10.0)
    .then_some(1000.0)
    .unwrap_or(1.0)
}

fn voltage_to_native(value: f64, scale: f64) -> f64 {
    if scale == 1000.0 { (value * 1000.0).round() } else { value }
}

fn read_scale(reading: &VoltageReading) -> f64 {
    if reading.target_native.is_finite() && reading.target_native.abs() > 10.0 { 1000.0 } else { 1.0 }
}

/// The setters' native scale. Frequency capabilities are authoritative; when
/// they are absent the just-read target's own units decide, exactly as the
/// getter does. With neither signal the write is refused rather than guessed:
/// writing a volts target as millivolts is a 1000x overvoltage.
fn write_scale(caps: Option<VoltageCapabilities>, reading: &VoltageReading) -> Option<f64> {
    // A present-but-zeroed capability block carries no unit signal; treat it
    // exactly like absent capabilities instead of assuming millivolts.
    let usable_caps = caps.filter(|caps| [
        caps.max_factory_default_voltage,
        caps.max_oc_voltage,
        caps.min_oc_voltage_offset,
        caps.max_oc_voltage_offset,
    ].into_iter().any(|value| value.is_finite() && value.abs() > 0.0));
    if usable_caps.is_some() { return Some(native_scale(usable_caps)); }
    (reading.target_native.is_finite() && reading.target_native.abs() > 0.0)
        .then(|| read_scale(reading))
}

fn clamp_offset(offset_v: f64) -> f64 { offset_v.max(ALCHEMIST_NEGATIVE_VOLT_OFFSET_MIN_V) }

pub fn read_voltage_offset(backend: &mut dyn SysmanVoltage) -> Value {
    let reading = match backend.read_voltage() {
        Ok(reading) => reading,
        Err(code) => return ze_failure(code),
    };
    let scale = read_scale(&reading);
    let (Some(target), Some(offset)) = (
        voltage_from_native(reading.target_native / scale),
        voltage_from_native(reading.offset_native / scale),
    ) else {
        return fail("io-failed", "the Sysman voltage offset read returned non-finite values");
    };
    let mut result = json!({"ok": true, "targetV": target, "offsetV": offset});
    if let Some(frequency) = reading.frequency_target_mhz.filter(|value| value.is_finite() && *value > 0.0) {
        result["frequencyTargetMhz"] = json!(frequency);
    }
    result
}

pub fn clear_voltage_offset(backend: &mut dyn SysmanVoltage, waiver_accepted: bool) -> Value {
    if let Ok(reading) = backend.read_voltage() {
        let scale = read_scale(&reading);
        if reading.offset_native.is_finite() && (reading.offset_native / scale).abs() <= VOLT_EPSILON {
            return json!({"ok": true, "readBackEqual": true});
        }
    }
    apply_voltage_offset(backend, VoltageRequest {
        offset_v: 0.0, target_v: None, frequency_target_mhz: None, waiver_accepted,
    })
}

pub fn apply_voltage_offset(backend: &mut dyn SysmanVoltage, request: VoltageRequest) -> Value {
    if !request.offset_v.is_finite() {
        return fail("invalid-argument", "offsetV must be a finite number");
    }
    if request.offset_v > 0.0 {
        return fail("invalid-argument", "the Sysman voltage offset path accepts only negative offsets or zero to clear");
    }
    if !request.waiver_accepted {
        return fail("waiver-not-set", "the Sysman voltage write requires an accepted overclock waiver");
    }
    let offset_v = clamp_offset(request.offset_v);
    let mut context = SysmanContext {
        requested_offset_v: finite_or_none(request.offset_v),
        offset_v: finite_or_none(offset_v),
        ..SysmanContext::default()
    };
    let current = match backend.read_voltage() {
        Ok(reading) => reading,
        Err(code) => return sysman_failure(ze_failure(code), STAGE_READ_BEFORE, context),
    };
    context.baseline_target_native = finite_or_none(current.target_native);
    context.baseline_offset_native = finite_or_none(current.offset_native);
    context.baseline_frequency_mhz = current.frequency_target_mhz.and_then(finite_or_none);
    let caps = backend.read_capabilities();
    let Some(scale) = write_scale(caps, &current) else {
        return sysman_failure(
            fail("unavailable", "the Sysman voltage target units could not be established from the driver capabilities or the current target; no write was sent"),
            STAGE_SCALE,
            context,
        );
    };
    context.scale = finite_or_none(scale);
    // Derived from the scale already chosen above; no extra driver read.
    context.offset_native = finite_or_none(voltage_to_native(offset_v, scale));
    let current_target = voltage_from_native(current.target_native);
    let target_v = request.target_v.filter(|value| value.is_finite() && *value > 0.0)
        .or_else(|| current_target.filter(|value| *value > 0.0))
        .or_else(|| caps.and_then(|caps| voltage_from_native(caps.max_factory_default_voltage))
            .filter(|value| *value > 0.0))
        .or_else(|| current.state_voltage_native.and_then(voltage_from_native)
            .filter(|value| *value > 0.0));
    let frequency_target_mhz = request.frequency_target_mhz.filter(|value| value.is_finite() && *value > 0.0)
        .or_else(|| current.frequency_target_mhz.filter(|value| value.is_finite() && *value > 0.0))
        .or_else(|| Some(backend.max_frequency_mhz()).filter(|value| value.is_finite() && *value > 0.0));
    let Some(target_v) = target_v else {
        return sysman_failure(
            fail("unavailable", "the Sysman voltage offset setter could not establish the current/factory voltage target"),
            STAGE_TARGET,
            context,
        );
    };
    context.target_v = finite_or_none(target_v);
    context.target_native = finite_or_none(voltage_to_native(target_v, scale));
    let Some(frequency_target_mhz) = frequency_target_mhz else {
        return sysman_failure(
            fail("unavailable", "the Sysman voltage offset setter could not establish the current core-frequency target"),
            STAGE_FREQUENCY,
            context,
        );
    };
    context.frequency_target_mhz = finite_or_none(frequency_target_mhz);
    // The per-process waiver normally comes from IGCL. This replay is
    // informational: an unsupported legacy entry point must not block a
    // working IGCL waiver.
    let _ = backend.apply_waiver();
    let mode = backend.set_mode(2);
    if mode != 0 {
        return sysman_failure(voltage_set_failure("zesFrequencyOcSetMode", mode), STAGE_SET_MODE, context);
    }
    // Every failure from here on has already enabled OC mode, so it must be
    // disabled again (and verified) instead of reporting the bare setter error.
    let frequency = backend.set_frequency_target(frequency_target_mhz);
    if frequency != 0 {
        return restore_oc_mode(backend, sysman_failure(
            setter_failure("zesFrequencyOcSetFrequencyTarget", frequency), STAGE_SET_FREQUENCY_TARGET, context));
    }
    let voltage = backend.set_voltage_target(
        voltage_to_native(target_v, scale),
        voltage_to_native(offset_v, scale),
    );
    if voltage != 0 {
        return restore_oc_mode(backend, sysman_failure(
            setter_failure("zesFrequencyOcSetVoltageTarget", voltage), STAGE_SET_VOLTAGE_TARGET, context));
    }
    let after = match backend.read_voltage() {
        Ok(reading) => reading,
        Err(code) => return restore_oc_mode(backend, sysman_failure(ze_failure(code), STAGE_READ_AFTER, context)),
    };
    let after_scale = read_scale(&after);
    let after_offset = if after.offset_native.is_finite() {
        Some(after.offset_native / after_scale)
    } else { None };
    let after_target = voltage_from_native(after.target_native);
    let offset_matches = after_offset.is_some_and(|value| (value - offset_v).abs() <= VOLT_EPSILON);
    let target_valid = after_target.is_some_and(|value| if offset_v == 0.0 { value >= 0.0 } else { value > 0.0 });
    let frequency_valid = after.frequency_target_mhz.is_none_or(|value| value.is_finite() && value > 0.0);
    if !offset_matches || !target_valid || !frequency_valid {
        let mut result = fail("io-failed",
            "the Sysman voltage offset write did not persist (target, offset, or frequency read-back was invalid)");
        if let Some(target) = after_target { result["targetV"] = json!(target); }
        if let Some(offset) = after_offset { result["offsetV"] = json!(offset); }
        if let Some(frequency) = after.frequency_target_mhz { result["frequencyTargetMhz"] = json!(frequency); }
        // The sequence completed but the driver's own state does not match the
        // request; OC mode is still on, so disable and verify it.
        return restore_oc_mode(backend, sysman_failure(result, STAGE_VERIFY, context));
    }
    let mut result = json!({"ok": true, "targetV": after_target, "offsetV": after_offset});
    if let Some(frequency) = after.frequency_target_mhz { result["frequencyTargetMhz"] = json!(frequency); }
    finish(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mock {
        target_native: f64,
        offset_native: f64,
        frequency: Option<f64>,
        state_voltage: Option<f64>,
        /// The driver's advertised maximum core frequency; zero means absent.
        max_frequency: f64,
        caps: Option<VoltageCapabilities>,
        read_error: Option<u32>,
        mode_error: u32,
        mode_restore_error: u32,
        frequency_error: u32,
        voltage_error: u32,
        waiver: Option<u32>,
        oc_mode_enabled: bool,
        oc_disabled_once: bool,
        read_error_after_oc_disable: Option<u32>,
        read_error_after_write: Option<u32>,
        readback_offset_delta: f64,
        calls: Vec<String>,
    }
    impl Default for Mock {
        fn default() -> Self {
            Self {
                target_native: 883.0, offset_native: 0.0,
                frequency: Some(2400.0), state_voltage: Some(883.0),
                caps: Some(VoltageCapabilities {
                    max_factory_default_voltage: 883.0,
                    min_oc_voltage_offset: -200.0,
                    max_oc_voltage_offset: 234.0,
                    max_oc_voltage: 1200.0,
                }),
                max_frequency: 2400.0,
                read_error: None, mode_error: 0, mode_restore_error: 0, frequency_error: 0,
                voltage_error: 0, waiver: Some(0), oc_mode_enabled: false, oc_disabled_once: false,
                read_error_after_oc_disable: None, read_error_after_write: None,
                readback_offset_delta: 0.0, calls: Vec::new(),
            }
        }
    }
    impl SysmanVoltage for Mock {
        fn read_voltage(&mut self) -> Result<VoltageReading, u32> {
            if let Some(code) = self.read_error { return Err(code); }
            if self.calls.iter().any(|call| call.starts_with("volt:")) {
                if let Some(code) = self.read_error_after_write.take() { return Err(code); }
            }
            if self.oc_disabled_once {
                if let Some(code) = self.read_error_after_oc_disable { return Err(code); }
            }
            Ok(VoltageReading {
                target_native: self.target_native,
                offset_native: self.offset_native,
                frequency_target_mhz: self.frequency,
                state_voltage_native: self.state_voltage,
            })
        }
        fn max_frequency_mhz(&self) -> f64 { self.max_frequency }
        fn read_capabilities(&mut self) -> Option<VoltageCapabilities> { self.caps }
        fn set_mode(&mut self, mode: u32) -> u32 {
            self.calls.push(format!("mode:{mode}"));
            if mode == 0 {
                self.oc_mode_enabled = false;
                self.oc_disabled_once = true;
                self.mode_restore_error
            } else {
                if self.mode_error == 0 { self.oc_mode_enabled = true; }
                self.mode_error
            }
        }
        fn set_frequency_target(&mut self, mhz: f64) -> u32 {
            self.calls.push(format!("freq:{mhz}"));
            if self.frequency_error == 0 { self.frequency = Some(mhz); }
            self.frequency_error
        }
        fn set_voltage_target(&mut self, target_native: f64, offset_native: f64) -> u32 {
            self.calls.push(format!("volt:{target_native}:{offset_native}"));
            if self.voltage_error == 0 {
                self.target_native = target_native;
                self.offset_native = offset_native + self.readback_offset_delta;
            }
            self.voltage_error
        }
        fn apply_waiver(&mut self) -> Option<u32> {
            self.calls.push("waiver".into());
            self.waiver
        }
    }

    fn request(offset_v: f64) -> VoltageRequest {
        VoltageRequest { offset_v, waiver_accepted: true, ..VoltageRequest::default() }
    }

    #[test]
    fn reads_the_canonical_target_and_offset() {
        let mut mock = Mock::default();
        let result = read_voltage_offset(&mut mock);
        assert_eq!(result["ok"], true);
        assert_eq!(result["targetV"], 0.883);
        assert_eq!(result["offsetV"], 0.0);
        assert_eq!(result["frequencyTargetMhz"], 2400.0);
        let mut failed = Mock { read_error: Some(0x7800_0009), ..Mock::default() };
        assert_eq!(read_voltage_offset(&mut failed)["errorCode"], "ERROR_NOT_AVAILABLE");
    }

    #[test]
    fn applies_a_clamped_offset_through_the_mode_frequency_voltage_sequence() {
        let mut mock = Mock::default();
        let result = apply_voltage_offset(&mut mock, request(-0.500));
        assert_eq!(result["ok"], true);
        assert_eq!(result["targetV"], 0.883);
        assert_eq!(result["offsetV"], -0.200);
        assert_eq!(result["frequencyTargetMhz"], 2400.0);
        assert_eq!(mock.calls, vec!["waiver", "mode:2", "freq:2400", "volt:883:-200"]);
    }

    #[test]
    fn rejects_positive_offsets_and_missing_waivers() {
        let mut mock = Mock::default();
        assert_eq!(apply_voltage_offset(&mut mock, request(0.05))["errorCode"], "invalid-argument");
        let mut request = request(-0.1);
        request.waiver_accepted = false;
        assert_eq!(apply_voltage_offset(&mut mock, request)["errorCode"], "waiver-not-set");
        assert!(mock.calls.is_empty());
    }

    #[test]
    fn preserves_the_requested_target_and_frequency() {
        let mut mock = Mock::default();
        let mut request = request(-0.1);
        request.target_v = Some(0.91);
        request.frequency_target_mhz = Some(2300.0);
        let result = apply_voltage_offset(&mut mock, request);
        assert_eq!(result["ok"], true);
        assert_eq!(mock.calls, vec!["waiver", "mode:2", "freq:2300", "volt:910:-100"]);
    }

    #[test]
    fn falls_back_to_factory_capabilities_and_uses_the_volt_scale() {
        let mut mock = Mock { target_native: 0.0, state_voltage: None, ..Mock::default() };
        let result = apply_voltage_offset(&mut mock, request(-0.1));
        assert_eq!(result["ok"], true);
        assert_eq!(mock.calls, vec!["waiver", "mode:2", "freq:2400", "volt:883:-100"]);
    }

    #[test]
    fn missing_native_units_uses_the_driver_float_scale() {
        let mut mock = Mock {
            target_native: 0.883, offset_native: 0.0,
            caps: Some(VoltageCapabilities {
                max_factory_default_voltage: 0.883,
                min_oc_voltage_offset: -0.2,
                max_oc_voltage_offset: 0.234,
                max_oc_voltage: 1.2,
            }),
            ..Mock::default()
        };
        let result = apply_voltage_offset(&mut mock, request(-0.1));
        assert_eq!(result["ok"], true);
        assert_eq!(mock.calls, vec!["waiver", "mode:2", "freq:2400", "volt:0.883:-0.1"]);
    }

    #[test]
    fn volts_without_frequency_capabilities_is_scaled_from_the_read_target() {
        // A legacy driver that reports its target in volts and exposes no
        // frequency OC capabilities must not be scaled as millivolts: writing
        // 0.883 as 883 would be a 1000x overvoltage.
        let mut mock = Mock {
            target_native: 0.883, offset_native: 0.0,
            state_voltage: Some(0.883), caps: None,
            ..Mock::default()
        };
        let result = apply_voltage_offset(&mut mock, request(-0.1));
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(mock.calls, vec!["waiver", "mode:2", "freq:2400", "volt:0.883:-0.1"]);
    }

    #[test]
    fn zeroed_capabilities_fall_back_to_the_read_target_instead_of_guessing() {
        let mut mock = Mock {
            target_native: 0.883, offset_native: 0.0,
            caps: Some(VoltageCapabilities::default()),
            ..Mock::default()
        };
        let result = apply_voltage_offset(&mut mock, request(-0.1));
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(mock.calls.last().unwrap(), "volt:0.883:-0.1");
        let mut cold = Mock {
            target_native: 0.0, offset_native: 0.0, state_voltage: Some(0.883),
            caps: Some(VoltageCapabilities::default()),
            ..Mock::default()
        };
        let refused = apply_voltage_offset(&mut cold, request(-0.1));
        assert_eq!(refused["errorCode"], "unavailable");
        assert!(cold.calls.is_empty());
    }

    #[test]
    fn refuses_the_write_when_neither_caps_nor_the_target_establish_native_units() {
        let mut mock = Mock {
            target_native: 0.0, offset_native: 0.0,
            state_voltage: Some(0.883), caps: None,
            ..Mock::default()
        };
        let result = apply_voltage_offset(&mut mock, request(-0.1));
        assert_eq!(result["ok"], false);
        assert_eq!(result["errorCode"], "unavailable");
        assert!(mock.calls.is_empty(), "a refused unit guess must not reach any setter");
    }

    #[test]
    fn a_mid_sequence_failure_disables_the_oc_mode_it_enabled() {
        let mut mock = Mock { frequency_error: 0x7800_0030, ..Mock::default() };
        let result = apply_voltage_offset(&mut mock, request(-0.1));
        assert_eq!(result["ok"], false);
        assert_eq!(result["errorCode"], "ERROR_INVALID_OVERCLOCK_VOLTAGE");
        assert_eq!(result["stateMayHaveChanged"], true);
        assert_eq!(result["rollback"]["attempted"], true);
        assert_eq!(result["rollback"]["ok"], true);
        assert_eq!(result["rollback"]["mode"], 0);
        assert_eq!(mock.calls, vec!["waiver", "mode:2", "freq:2400", "mode:0"]);
        assert!(!mock.oc_mode_enabled, "the enabled OC mode must be turned back off");
    }

    #[test]
    fn a_mid_sequence_failure_after_the_target_write_also_disables_the_oc_mode() {
        let mut mock = Mock { voltage_error: 0x7800_0032, ..Mock::default() };
        let result = apply_voltage_offset(&mut mock, request(-0.1));
        assert_eq!(result["errorCode"], "ERROR_OVERCLOCK_FAILURE");
        assert_eq!(result["rollback"]["ok"], true);
        assert_eq!(mock.calls, vec!["waiver", "mode:2", "freq:2400", "volt:883:-100", "mode:0"]);
        assert!(!mock.oc_mode_enabled);
    }

    #[test]
    fn an_unverifiable_oc_mode_restore_reports_cleanup_pending() {
        let mut mock = Mock {
            voltage_error: 0x7800_0032, mode_restore_error: 0x7800_0009,
            ..Mock::default()
        };
        let result = apply_voltage_offset(&mut mock, request(-0.1));
        assert_eq!(result["ok"], false);
        assert_eq!(result["errorCode"], "cleanup-pending");
        assert_eq!(result["rollback"]["attempted"], true);
        assert_eq!(result["rollback"]["ok"], false);
        assert_eq!(result["rollback"]["setResult"], 0x7800_0009);
        assert!(result["message"].as_str().unwrap().contains("could not be verified"));
        assert_eq!(mock.calls, vec!["waiver", "mode:2", "freq:2400", "volt:883:-100", "mode:0"]);
    }

    #[test]
    fn an_unreadable_state_after_the_restore_is_also_cleanup_pending() {
        let mut mock = Mock {
            frequency_error: 0x7800_0030,
            read_error_after_oc_disable: Some(0x7800_0009),
            ..Mock::default()
        };
        let result = apply_voltage_offset(&mut mock, request(-0.1));
        assert_eq!(result["errorCode"], "cleanup-pending");
        assert_eq!(result["rollback"]["ok"], false);
        assert_eq!(result["rollback"]["readBack"], Value::Null);
    }

    #[test]
    fn getter_and_setter_failures_are_mapped() {
        let mut getter = Mock { read_error: Some(0x7800_0009), ..Mock::default() };
        let failed = apply_voltage_offset(&mut getter, request(-0.1));
        assert_eq!(failed["errorCode"], "ERROR_NOT_AVAILABLE");
        assert!(failed.get("stateMayHaveChanged").is_none());
        let mut mode = Mock { mode_error: 0x7800_0026, ..Mock::default() };
        let failed = apply_voltage_offset(&mut mode, request(-0.1));
        assert_eq!(failed["errorCode"], "ERROR_OVERCLOCK_WAIVER_NOT_SET");
        assert_eq!(failed["stateMayHaveChanged"], true);
        assert!(failed["message"].as_str().unwrap().contains("zesFrequencyOcSetMode"));
        assert!(failed["message"].as_str().unwrap().contains("0x78000026"));
        assert_eq!(mode.calls, vec!["waiver", "mode:2"]);
        let mut frequency = Mock { frequency_error: 0x7800_0030, ..Mock::default() };
        let failed = apply_voltage_offset(&mut frequency, request(-0.1));
        assert_eq!(failed["errorCode"], "ERROR_INVALID_OVERCLOCK_VOLTAGE");
        assert_eq!(failed["stateMayHaveChanged"], true);
        assert!(failed["message"].as_str().unwrap().contains("zesFrequencyOcSetFrequencyTarget"));
        assert!(failed["message"].as_str().unwrap().contains("0x78000030"));
        assert_eq!(frequency.calls, vec!["waiver", "mode:2", "freq:2400", "mode:0"]);
        let mut voltage = Mock { voltage_error: 0x7800_0032, ..Mock::default() };
        let failed = apply_voltage_offset(&mut voltage, request(-0.1));
        assert_eq!(failed["errorCode"], "ERROR_OVERCLOCK_FAILURE");
        assert_eq!(failed["stateMayHaveChanged"], true);
        assert!(failed["message"].as_str().unwrap().contains("zesFrequencyOcSetVoltageTarget"));
        assert!(failed["message"].as_str().unwrap().contains("0x78000032"));
        assert_eq!(voltage.calls, vec!["waiver", "mode:2", "freq:2400", "volt:883:-100", "mode:0"]);
    }

    #[test]
    fn a_cold_or_mismatched_read_back_is_a_failure() {
        struct Cold(Mock);
        impl SysmanVoltage for Cold {
            fn read_voltage(&mut self) -> Result<VoltageReading, u32> { Ok(VoltageReading::default()) }
            fn max_frequency_mhz(&self) -> f64 { 2400.0 }
            fn read_capabilities(&mut self) -> Option<VoltageCapabilities> { self.0.caps }
            fn set_mode(&mut self, _mode: u32) -> u32 { 0 }
            fn set_frequency_target(&mut self, _mhz: f64) -> u32 { 0 }
            fn set_voltage_target(&mut self, _target: f64, _offset: f64) -> u32 { 0 }
            fn apply_waiver(&mut self) -> Option<u32> { Some(0) }
        }
        let mut cold = Cold(Mock::default());
        let result = apply_voltage_offset(&mut cold, request(-0.1));
        assert_eq!(result["ok"], false);
        assert_eq!(result["errorCode"], "io-failed");
    }

    #[test]
    fn zero_clears_and_accepts_a_zero_target() {
        let mut mock = Mock { offset_native: -150.0, ..Mock::default() };
        let result = apply_voltage_offset(&mut mock, request(0.0));
        assert_eq!(result["ok"], true);
        assert_eq!(result["offsetV"], 0.0);
        assert_eq!(mock.calls, vec!["waiver", "mode:2", "freq:2400", "volt:883:0"]);
    }

    #[test]
    fn an_already_clear_offset_is_not_rewritten_or_blocked_by_a_waiver() {
        let mut mock = Mock::default();
        let result = clear_voltage_offset(&mut mock, false);
        assert_eq!(result["ok"], true);
        assert_eq!(result["readBackEqual"], true);
        assert!(mock.calls.is_empty());
        let mut stale = Mock { offset_native: -150.0, ..Mock::default() };
        let result = clear_voltage_offset(&mut stale, true);
        assert_eq!(result["ok"], true);
        assert_eq!(stale.calls, vec!["waiver", "mode:2", "freq:2400", "volt:883:0"]);
    }

    fn assert_numbers_or_nulls(context: &Value) {
        let object = context.as_object().expect("sysmanContext must be an object");
        for (key, value) in object {
            assert!(value.is_number() || value.is_null(),
                "sysmanContext.{key} must be a number or null, got {value}");
        }
    }

    #[test]
    fn every_failure_site_names_its_sysman_stage_and_keeps_the_driver_text() {
        let mut seen: Vec<String> = Vec::new();
        // read-before: the preflight read itself failed, so only the request
        // offset and the clamped offset are known.
        let mut read = Mock { read_error: Some(0x7800_0009), ..Mock::default() };
        let failed = apply_voltage_offset(&mut read, request(-0.1));
        assert_eq!(failed["sysmanStage"], "read-before");
        seen.push(failed["sysmanStage"].as_str().unwrap().to_string());
        assert_eq!(failed["errorCode"], "ERROR_NOT_AVAILABLE");
        assert_eq!(failed["sysmanContext"]["requestedOffsetV"], json!(-0.1));
        assert_eq!(failed["sysmanContext"]["offsetV"], json!(-0.1));
        assert!(failed["sysmanContext"]["scale"].is_null());
        assert_numbers_or_nulls(&failed["sysmanContext"]);

        // scale: the write units could not be established, so no setter ran.
        let mut scale = Mock {
            target_native: 0.0, offset_native: 0.0,
            state_voltage: Some(0.883), caps: None, ..Mock::default()
        };
        let failed = apply_voltage_offset(&mut scale, request(-0.1));
        assert_eq!(failed["sysmanStage"], "scale");
        seen.push(failed["sysmanStage"].as_str().unwrap().to_string());
        assert_eq!(failed["errorCode"], "unavailable");
        assert!(scale.calls.is_empty(), "a refused unit guess must never reach a setter");
        assert!(failed["sysmanContext"]["scale"].is_null());
        assert_eq!(failed["sysmanContext"]["baselineFrequencyMhz"], json!(2400.0));
        assert_numbers_or_nulls(&failed["sysmanContext"]);

        // set-mode: the message keeps the historical setter name + code text.
        let mut mode = Mock { mode_error: 0x7800_0026, ..Mock::default() };
        let failed = apply_voltage_offset(&mut mode, request(-0.1));
        assert_eq!(failed["sysmanStage"], "set-mode");
        seen.push(failed["sysmanStage"].as_str().unwrap().to_string());
        assert_eq!(failed["errorCode"], "ERROR_OVERCLOCK_WAIVER_NOT_SET");
        assert!(failed["message"].as_str().unwrap().contains("zesFrequencyOcSetMode"));
        assert!(failed["message"].as_str().unwrap().contains("(0x78000026)"));
        assert_numbers_or_nulls(&failed["sysmanContext"]);

        // set-frequency-target: restore_oc_mode still marks the coarse rollback.
        let mut frequency = Mock { frequency_error: 0x7800_0030, ..Mock::default() };
        let failed = apply_voltage_offset(&mut frequency, request(-0.1));
        assert_eq!(failed["sysmanStage"], "set-frequency-target");
        seen.push(failed["sysmanStage"].as_str().unwrap().to_string());
        assert_eq!(failed["errorCode"], "ERROR_INVALID_OVERCLOCK_VOLTAGE");
        assert!(failed["message"].as_str().unwrap().contains("zesFrequencyOcSetFrequencyTarget"));
        assert!(failed["message"].as_str().unwrap().contains("(0x78000030)"));
        assert_eq!(failed["rollback"]["attempted"], true);
        assert_numbers_or_nulls(&failed["sysmanContext"]);

        // set-voltage-target.
        let mut voltage = Mock { voltage_error: 0x7800_0032, ..Mock::default() };
        let failed = apply_voltage_offset(&mut voltage, request(-0.1));
        assert_eq!(failed["sysmanStage"], "set-voltage-target");
        seen.push(failed["sysmanStage"].as_str().unwrap().to_string());
        assert_eq!(failed["errorCode"], "ERROR_OVERCLOCK_FAILURE");
        assert!(failed["message"].as_str().unwrap().contains("zesFrequencyOcSetVoltageTarget"));
        assert!(failed["message"].as_str().unwrap().contains("(0x78000032)"));
        assert_numbers_or_nulls(&failed["sysmanContext"]);

        // read-after: the post-write read failed; the pre-write readings still
        // supply the context.
        let mut read_after = Mock { read_error_after_write: Some(0x7800_0009), ..Mock::default() };
        let failed = apply_voltage_offset(&mut read_after, request(-0.1));
        assert_eq!(failed["sysmanStage"], "read-after");
        seen.push(failed["sysmanStage"].as_str().unwrap().to_string());
        // The restore still runs; the mock keeps the written offset, so the
        // existing cleanup-pending path remains (unchanged behaviour).
        assert_eq!(failed["rollback"]["attempted"], true);
        assert_numbers_or_nulls(&failed["sysmanContext"]);

        // verify: the read-back succeeded but did not match the request.
        // 5 native mV = 0.005 V, well outside the 0.5 mV read-back epsilon.
        let mut verify = Mock { readback_offset_delta: 5.0, ..Mock::default() };
        let failed = apply_voltage_offset(&mut verify, request(-0.1));
        assert_eq!(failed["sysmanStage"], "verify");
        seen.push(failed["sysmanStage"].as_str().unwrap().to_string());
        // The mock keeps the mismatched offset after the restore, so the
        // existing cleanup-pending path remains (unchanged behaviour).
        assert_eq!(failed["rollback"]["attempted"], true);
        assert_numbers_or_nulls(&failed["sysmanContext"]);

        // target: the read and the capabilities establish the native scale but
        // expose no positive voltage target, so the derivation stops before any
        // setter ran. Fields that are genuinely unknown are null, not missing.
        let mut target = Mock {
            target_native: 0.0, offset_native: 0.0, state_voltage: None,
            caps: Some(VoltageCapabilities {
                max_factory_default_voltage: 0.0, min_oc_voltage_offset: -200.0,
                max_oc_voltage_offset: 234.0, max_oc_voltage: 0.0,
            }),
            ..Mock::default()
        };
        let failed = apply_voltage_offset(&mut target, request(-0.1));
        assert_eq!(failed["sysmanStage"], "target");
        seen.push(failed["sysmanStage"].as_str().unwrap().to_string());
        assert_eq!(failed["errorCode"], "unavailable");
        assert!(failed.get("stateMayHaveChanged").is_none(), "no setter ran");
        assert_eq!(failed["sysmanContext"]["scale"], json!(1000.0));
        assert_eq!(failed["sysmanContext"]["offsetNative"], json!(-100.0));
        assert!(failed["sysmanContext"]["targetV"].is_null());
        assert!(failed["sysmanContext"]["targetNative"].is_null());
        assert!(failed["sysmanContext"]["frequencyTargetMhz"].is_null());
        assert_eq!(failed["sysmanContext"].as_object().unwrap().len(), 10);
        assert_numbers_or_nulls(&failed["sysmanContext"]);

        // frequency: the voltage target resolves but neither the read, the
        // capabilities nor the driver maximum offers a core-frequency target.
        let mut frequency = Mock { frequency: None, max_frequency: 0.0, ..Mock::default() };
        let failed = apply_voltage_offset(&mut frequency, request(-0.1));
        assert_eq!(failed["sysmanStage"], "frequency");
        seen.push(failed["sysmanStage"].as_str().unwrap().to_string());
        assert_eq!(failed["errorCode"], "unavailable");
        assert!(frequency.calls.is_empty(), "no setter ran");
        assert_eq!(failed["sysmanContext"]["targetV"], json!(0.883));
        assert_eq!(failed["sysmanContext"]["targetNative"], json!(883.0));
        assert!(failed["sysmanContext"]["frequencyTargetMhz"].is_null());
        assert_eq!(failed["sysmanContext"].as_object().unwrap().len(), 10);
        assert_numbers_or_nulls(&failed["sysmanContext"]);

        // Producer/allowlist parity: every allowlisted literal is exercised
        // above, and every literal produced above is allowlisted.
        seen.sort_unstable();
        let mut allowlisted: Vec<String> = FAILURE_SITES.iter().map(|site| site.to_string()).collect();
        allowlisted.sort_unstable();
        assert_eq!(seen, allowlisted);
    }

    #[test]
    fn sysman_context_round_trips_all_ten_numeric_fields() {
        let mut mock = Mock { mode_error: 0x7800_0026, ..Mock::default() };
        let failed = apply_voltage_offset(&mut mock, request(-0.1));
        assert_eq!(failed["sysmanStage"], "set-mode");
        let context = failed["sysmanContext"].as_object().expect("sysmanContext must be an object");
        assert_eq!(context.len(), 10, "exactly the ten documented fields");
        assert_eq!(context["scale"], json!(1000.0));
        assert_eq!(context["requestedOffsetV"], json!(-0.1));
        assert_eq!(context["offsetV"], json!(-0.1));
        assert_eq!(context["targetV"], json!(0.883));
        assert_eq!(context["targetNative"], json!(883.0));
        assert_eq!(context["offsetNative"], json!(-100.0));
        assert_eq!(context["frequencyTargetMhz"], json!(2400.0));
        assert_eq!(context["baselineTargetNative"], json!(883.0));
        assert_eq!(context["baselineOffsetNative"], json!(0.0));
        assert_eq!(context["baselineFrequencyMhz"], json!(2400.0));
        for (key, value) in context {
            assert!(value.is_number(), "{key} must round-trip as a number, got {value}");
        }
    }

    #[test]
    fn non_finite_observations_become_null_and_never_a_string() {
        // A non-finite pre-write target collapses to null while the derived
        // request fields stay numeric.
        let mut nan_target = Mock { target_native: f64::NAN, mode_error: 0x7800_0026, ..Mock::default() };
        let failed = apply_voltage_offset(&mut nan_target, request(-0.1));
        assert!(failed["sysmanContext"]["baselineTargetNative"].is_null());
        assert_eq!(failed["sysmanContext"]["scale"], json!(1000.0));
        assert_numbers_or_nulls(&failed["sysmanContext"]);

        // Non-finite offset/frequency observations also collapse to null.
        let mut infinite = Mock {
            offset_native: f64::INFINITY, frequency: Some(f64::INFINITY),
            mode_error: 0x7800_0026, ..Mock::default()
        };
        let failed = apply_voltage_offset(&mut infinite, request(-0.1));
        assert!(failed["sysmanContext"]["baselineOffsetNative"].is_null());
        assert!(failed["sysmanContext"]["baselineFrequencyMhz"].is_null());
        assert_numbers_or_nulls(&failed["sysmanContext"]);

        // A successful apply never carries the failure-only diagnostic.
        let mut success = Mock::default();
        let applied = apply_voltage_offset(&mut success, request(-0.1));
        assert_eq!(applied["ok"], true);
        assert!(applied.get("sysmanStage").is_none());
        assert!(applied.get("sysmanContext").is_none());
    }
}
