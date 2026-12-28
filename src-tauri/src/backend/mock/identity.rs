//! Mock device identity, unified-inventory subset, capability shaping and
//! the per-device limits table.
//!
//! Ported from the JS oracle surfaces the goldens were recorded through:
//! 'src/main/backend/units.js' (name formatting + hardware key),
//! 'src/main/gpu-inventory.js' (PNP-first inventory merge for one IGCL row
//! plus the Windows controller fixture), 'src/renderer/pure/aib.ts',
//! 'src/renderer/pure/device-limits.ts', 'src/renderer/pure/lock-ranges.ts'
//! and 'MockBackend._buildDevice/_buildCaps/_finalizeCaps'.
//!
//! Nothing here touches real hardware or the real registry: the Windows
//! controller row is the recorded mock sysinfo fixture.

use serde_json::{json, Map, Value};

use super::featureset::Featureset;
use super::fixtures;

pub const MOCK_PCI_VENDOR_ID: &str = "0x00008086";
pub const MOCK_BDF_BUS: u64 = 3;

fn pci_id(value: Option<&Value>) -> Option<String> {
    let text = match value? {
        Value::Number(number) => number.as_u64().map(|n| format!("{n:x}"))?,
        Value::String(text) => text.trim().trim_start_matches("0x").to_owned(),
        _ => return None,
    };
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
    let tail: String = text.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    Some(format!("0x{:0>4}", tail.to_lowercase()))
}

/// 'deviceHardwareKey': the raw PCI ids lowercased plus the BDF (or -1s).
pub fn device_hardware_key(vendor: &str, device: &str, bus: i64, slot: i64, function: i64) -> String {
    let has_bdf = bus != 0 || slot != 0 || function != 0;
    format!(
        "pci:{vendor}:{device}@{bus}:{slot}.{function}",
        vendor = vendor.to_lowercase(),
        device = device.to_lowercase(),
        bus = if has_bdf { bus } else { -1 },
        slot = if has_bdf { slot } else { -1 },
        function = if has_bdf { function } else { -1 },
    )
}

/// 'legacyKeyOf(vendorId, deviceId, bdf)': the canonical short-BDF key.
fn legacy_key_of(vendor: Option<&Value>, device: Option<&Value>) -> String {
    let vendor = pci_id(vendor).unwrap_or_else(|| "0x0000".into());
    let device = pci_id(device).unwrap_or_else(|| "0x0000".into());
    device_hardware_key(&vendor, &device, MOCK_BDF_BUS as i64, 0, 0)
}

/// 'formatDeviceName': append the VRAM size + memory type when known.
pub fn format_device_name(name: &str, vram_bytes: Option<u64>, mem_type: Option<&str>) -> String {
    let Some(vram_bytes) = vram_bytes.filter(|bytes| *bytes > 0) else { return name.to_owned(); };
    let mem_type = mem_type.filter(|text| !text.is_empty()).unwrap_or_default();
    let suffix = if mem_type.is_empty() { String::new() } else { format!(" {mem_type}") };
    if vram_bytes >= 1024 * 1024 * 1024 {
        let gib = (vram_bytes + 1024 * 1024 * 1024 - 1) / (1024 * 1024 * 1024);
        format!("{name} {gib}GB{suffix}")
    } else {
        format!("{name} {} MB", vram_bytes / (1024 * 1024))
    }
}

/// One raw IGCL device exactly as 'MockBackend._buildDevice' returns it.
pub fn mock_device(fs: &Featureset) -> Value {
    let device_name = format_device_name(fs.device_name(), fs.vram_bytes(), fs.mem_type());
    let pci_device_id = fs.pci_device_id().unwrap_or("0x000056a0");
    json!({
        "id": 0,
        "name": device_name,
        "type": "GRAPHICS",
        "pciVendorId": MOCK_PCI_VENDOR_ID,
        "pciDeviceId": pci_device_id,
        "revId": 8,
        "bdf": {"bus": MOCK_BDF_BUS, "device": 0, "function": 0},
        "driverVersion": fs.driver_version(),
        "graphicsClockMHz": fs.get("graphicsClockMHz").cloned().unwrap_or(json!(0)),
        "numXeCores": fs.num_xe_cores(),
        "integrated": false,
        "mobile": false,
        "vramBytes": fs.vram_bytes().map(Value::from).unwrap_or(Value::Null),
        "sharedMemoryBytes": Value::Null,
        "sharedMemorySource": Value::Null,
        "memType": fs.mem_type().map(Value::from).unwrap_or(Value::Null),
        "deviceKey": device_hardware_key(MOCK_PCI_VENDOR_ID, pci_device_id, MOCK_BDF_BUS as i64, 0, 0),
        "pciSubsysVendorId": fs.pci_subsys_vendor_id().map(Value::from).unwrap_or(Value::Null),
        "pciSubsysId": fs.pci_subsys_id().map(Value::from).unwrap_or(Value::Null),
    })
}

/// Normalize a PNP device id exactly like 'normalizePnpDeviceId'.
pub fn normalize_pnp_device_id(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?;
    let normalized: String = text.chars()
        .filter(|ch| !ch.is_whitespace() && *ch != '\u{0000}')
        .collect::<String>()
        .to_uppercase();
    (!normalized.is_empty()).then_some(normalized)
}

fn os_controller() -> Value {
    fixtures::sysinfo()["videoControllers"][0].clone()
}

fn os_controller_row() -> Value {
    let controller = os_controller();
    let pnp = normalize_pnp_device_id(controller.get("pnpDeviceId"));
    let mut row = Map::new();
    row.insert("id".into(), json!(0));
    row.insert("sessionId".into(), json!(0));
    row.insert("backendId".into(), Value::Null);
    row.insert("backendKind".into(), json!("os"));
    row.insert("synthetic".into(), json!(true));
    row.insert("deviceKey".into(), Value::Null);
    row.insert("deviceKeys".into(), json!([]));
    row.insert("pnpDeviceId".into(), pnp.clone().map(Value::from).unwrap_or(Value::Null));
    row.insert("gpuVendor".into(), json!("intel"));
    row.insert("vendorIndex".into(), json!(0));
    row.insert("name".into(), controller.get("name").cloned().unwrap_or(json!("GPU")));
    row.insert("type".into(), json!("GRAPHICS"));
    row.insert("pciVendorId".into(), json!("0x8086"));
    row.insert("pciDeviceId".into(), json!("0x56a0"));
    row.insert("revId".into(), json!(0));
    row.insert("bdf".into(), Value::Null);
    row.insert("driverVersion".into(), controller.get("driverVersion").cloned().unwrap_or(json!("")));
    row.insert("graphicsClockMHz".into(), json!(0));
    row.insert("numXeCores".into(), json!(0));
    row.insert("vramBytes".into(), controller.get("vramBytes").cloned().unwrap_or(Value::Null));
    row.insert("sharedMemoryBytes".into(), Value::Null);
    row.insert("sharedMemorySource".into(), Value::Null);
    row.insert("integrated".into(), json!(false));
    row.insert("mobile".into(), json!(false));
    row.insert("displayActive".into(), Value::Null);
    row.insert("memType".into(), Value::Null);
    row.insert("osController".into(), json!({
        "name": controller.get("name").cloned().unwrap_or(Value::Null),
        "vramBytes": controller.get("vramBytes").cloned().unwrap_or(Value::Null),
        "sharedMemoryBytes": Value::Null,
        "sharedMemorySource": Value::Null,
        "pnpDeviceId": pnp,
        "pciVendorId": "0x8086",
        "pciDeviceId": "0x56a0",
        "bdf": Value::Null,
        "driverVersion": controller.get("driverVersion").cloned().unwrap_or(Value::Null),
        "displayActive": Value::Null,
        "rebarActive": controller.get("rebarActive").cloned().unwrap_or(Value::Null),
        "luid": Value::Null,
        "physicalToken": Value::Null,
    }));
    row.insert("osLuid".into(), Value::Null);
    row.insert("physicalToken".into(), Value::Null);
    Value::Object(row)
}

/// 'igclMatchesController' score for the mock device row.
fn igcl_controller_score(device: &Value, controller: &Value) -> u32 {
    let device_pnp = normalize_pnp_device_id(device.get("pnpDeviceId"));
    let controller_pnp = normalize_pnp_device_id(controller.get("pnpDeviceId"));
    let device_vendor = pci_id(device.get("pciVendorId"));
    let device_device = pci_id(device.get("pciDeviceId"));
    let controller_vendor = controller.get("pciVendorId").and_then(Value::as_str).map(str::to_owned)
        .or_else(|| {
            let pnp = controller_pnp.as_deref()?;
            pnp.split(['\\', '&']).find_map(|part| part.strip_prefix("VEN_")).map(|v| format!("0x{}", v.to_lowercase()))
        });
    let controller_device = controller.get("pciDeviceId").and_then(Value::as_str).map(str::to_owned)
        .or_else(|| {
            let pnp = controller_pnp.as_deref()?;
            pnp.split(['\\', '&']).find_map(|part| part.strip_prefix("DEV_")).map(|v| format!("0x{}", v.to_lowercase()))
        });
    if device_pnp.is_some() && controller_pnp.is_some() {
        if device_pnp != controller_pnp { return 0; }
        return 100;
    }
    if device_vendor.is_some() && device_device.is_some()
        && controller_vendor == device_vendor && controller_device == device_device {
        return 80;
    }
    0
}

/// The unified inventory subset: the mock IGCL row merged with the recorded
/// Windows controller when they prove the same adapter, plus any unmatched
/// OS-only row. Equivalent of 'buildGpuInventory' for one IGCL device.
pub fn build_inventory(fs: &Featureset) -> Vec<Value> {
    let device = mock_device(fs);
    let controller = os_controller();
    let matched = igcl_controller_score(&device, &controller) > 0;
    let mut rows: Vec<Value> = Vec::new();
    let mut aliases: Vec<String> = Vec::new();
    let push_alias = |alias: Option<String>, aliases: &mut Vec<String>| {
        if let Some(alias) = alias.filter(|alias| !alias.trim().is_empty()) {
            if !aliases.contains(&alias) { aliases.push(alias); }
        }
    };
    let pnp = if matched { normalize_pnp_device_id(controller.get("pnpDeviceId")) } else { None };
    push_alias(device.get("deviceKey").and_then(Value::as_str).map(str::to_owned), &mut aliases);
    push_alias(pnp.as_ref().map(|pnp| format!("pnp:{pnp}")), &mut aliases);
    let vendor = pci_id(device.get("pciVendorId"));
    let device_id = pci_id(device.get("pciDeviceId"));
    if let (Some(vendor), Some(device_id)) = (&vendor, &device_id) {
        push_alias(Some(format!("pci:{vendor}:{device_id}@0000:03:00.0")), &mut aliases);
        push_alias(Some(legacy_key_of(device.get("pciVendorId"), device.get("pciDeviceId"))), &mut aliases);
    }
    let base = pnp.as_ref().map(|pnp| format!("pnp:{pnp}"))
        .or_else(|| match (&vendor, &device_id) {
            (Some(vendor), Some(device_id)) => Some(format!("pci:{vendor}:{device_id}@0000:03:00.0")),
            _ => None,
        })
        .unwrap_or_else(|| "pci:unknown:unknown".into());
    let mut row = device.as_object().cloned().unwrap_or_default();
    row.insert("id".into(), json!(0));
    row.insert("sessionId".into(), json!(0));
    row.insert("backendId".into(), json!(0));
    row.insert("backendKind".into(), json!("mock"));
    row.insert("synthetic".into(), json!(false));
    row.insert("deviceKey".into(), json!(base));
    row.insert("deviceKeys".into(), json!(aliases));
    row.insert("pnpDeviceId".into(), pnp.clone().map(Value::from).unwrap_or(Value::Null));
    row.insert("gpuVendor".into(), json!(if pnp.is_some() { "intel" } else { "unknown" }));
    row.insert("displayActive".into(), Value::Null);
    row.insert("physicalToken".into(), Value::Null);
    row.insert("osController".into(), if matched {
        os_controller_row().get("osController").cloned().unwrap_or(Value::Null)
    } else { Value::Null });
    row.insert("osLuid".into(), Value::Null);
    row.insert("vendorIndex".into(), json!(0));
    row.insert("vendorCount".into(), json!(1));
    rows.push(Value::Object(row));
    if !matched {
        let mut os_row = os_controller_row().as_object().cloned().unwrap_or_default();
        os_row.insert("id".into(), json!(1));
        os_row.insert("sessionId".into(), json!(1));
        os_row.insert("deviceKey".into(), json!(format!("pnp:{}", normalize_pnp_device_id(controller.get("pnpDeviceId")).unwrap_or_default())));
        os_row.insert("deviceKeys".into(), json!([os_row["deviceKey"].clone()]));
        os_row.insert("vendorCount".into(), json!(1));
        rows.push(Value::Object(os_row));
    }
    rows
}

/// The primary (writable) inventory row, session id 0.
pub fn primary_row(fs: &Featureset) -> Value {
    build_inventory(fs).into_iter().next().unwrap_or_else(|| mock_device(fs))
}

/// 'aibOf': the subsystem vendor/model decode.
pub fn aib_of(subsys_vendor: Option<u64>, subsys_id: Option<u64>) -> Option<(String, Option<String>)> {
    let vendor_id = subsys_vendor.unwrap_or(u64::MAX);
    let sub_id = subsys_id.unwrap_or(u64::MAX);
    let vendor = match vendor_id {
        0x1849 => "ASRock",
        0x8086 => "Intel (Limited Edition)",
        0x1025 => "Acer",
        0x1043 => "ASUS",
        0x1458 => "Gigabyte",
        0x1462 => "MSI",
        0x3842 => "EVGA",
        0x19da => "ZOTAC",
        0x1acc => "Palit",
        0x1da2 => "Sapphire",
        0x1682 => "XFX",
        0x1eae => "XFX",
        0x148c => "PowerColor",
        _ => return None,
    };
    let model = match (sub_id, vendor_id) {
        (0x6001, 0x1849) => Some("Phantom Gaming"),
        (0xB102, 0x1025) => Some("Predator BiFrost"),
        (0x6021, 0x1849) => Some("Challenger"),
        _ => None,
    };
    Some((vendor.to_owned(), model.map(str::to_owned)))
}

/// The stock/advanced limits row (only the controls this app documents).
pub fn default_limits_of(advanced: bool) -> Value {
    if advanced {
        json!({"listed": false, "powerLimitW": {"max": 315.0}, "tempLimitC": {"max": 115.0}, "gpuVoltOffsetV": {"min": -0.800, "step": 0.001}})
    } else {
        json!({"listed": false, "powerLimitW": {"max": 252.0}, "tempLimitC": {"max": 90.0}, "gpuVoltOffsetV": {"min": -0.500, "step": 0.001}})
    }
}

fn is_alchemist_device_id(pci_device_id: Option<&str>) -> bool {
    let Some(text) = pci_device_id else { return false; };
    let text = text.trim().trim_start_matches("0x").to_lowercase();
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_hexdigit()) { return false; }
    let tail: String = text.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    tail.len() == 4 && tail.starts_with("56")
}

fn a770_pl_max_of(aib_vendor: Option<&str>) -> Option<f64> {
    (aib_vendor == Some("Intel (Limited Edition)")).then_some(228.0)
}

/// 'deviceLimitsOf' for the rows the mock distribution can name.
pub fn device_limits_of(pci_device_id: Option<&str>, aib_vendor: Option<&str>, advanced: bool) -> Value {
    let pci = pci_device_id.map(str::to_lowercase);
    match pci.as_deref() {
        Some("0x000056a0") => {
            let volt = json!({"min": -0.2, "max": 0.234, "step": 0.001});
            if advanced {
                json!({"listed": true, "gpuVoltOffsetV": volt, "powerLimitW": {"max": 375.0}, "tempLimitC": {"max": 115.0}})
            } else {
                let mut row = Map::new();
                row.insert("listed".into(), json!(true));
                row.insert("gpuVoltOffsetV".into(), volt);
                row.insert("tempLimitC".into(), json!({"max": 90.0}));
                if let Some(pl) = a770_pl_max_of(aib_vendor) {
                    row.insert("powerLimitW".into(), json!({"max": pl}));
                }
                Value::Object(row)
            }
        }
        Some("0x000056a1") => {
            if advanced {
                json!({"listed": true, "gpuVoltOffsetV": {"min": -0.2, "step": 0.001}, "powerLimitW": {"max": 270.0}, "tempLimitC": {"max": 115.0}})
            } else {
                let pl = match aib_vendor {
                    Some("Intel (Limited Edition)") => json!({"max": 228.0}),
                    Some("ASRock") => json!({"max": 216.0}),
                    Some("Acer") => json!({"max": 216.0}),
                    _ => Value::Null,
                };
                let mut row = Map::new();
                row.insert("listed".into(), json!(true));
                row.insert("gpuVoltOffsetV".into(), json!({"min": -0.2, "step": 0.001}));
                row.insert("tempLimitC".into(), json!({"max": 90.0}));
                if !pl.is_null() { row.insert("powerLimitW".into(), pl); }
                Value::Object(row)
            }
        }
        Some("0x000056a5") => {
            if advanced { json!({"listed": true, "gpuVoltOffsetV": {"min": -0.2, "step": 0.001}, "powerLimitW": {"max": 225.0}, "tempLimitC": {"max": 90.0}}) }
            else { json!({"listed": true, "gpuVoltOffsetV": {"min": -0.2, "step": 0.001}, "powerLimitW": {"max": 66.0}, "tempLimitC": {"max": 90.0}}) }
        }
        Some("0x000056a6") => json!({"listed": true, "gpuVoltOffsetV": {"min": -0.2, "step": 0.001}, "powerLimitW": {"max": 75.0}, "tempLimitC": {"max": 90.0}}),
        Some("0x000056a2") => {
            if advanced { json!({"listed": true, "gpuVoltOffsetV": {"min": -0.2, "step": 0.001}, "powerLimitW": {"max": 300.0}, "tempLimitC": {"max": 90.0}}) }
            else { json!({"listed": true, "gpuVoltOffsetV": {"min": -0.2, "step": 0.001}, "powerLimitW": {"max": 180.0}, "tempLimitC": {"max": 90.0}}) }
        }
        _ if is_alchemist_device_id(pci_device_id) => {
            let mut row = default_limits_of(advanced);
            row["gpuVoltOffsetV"]["min"] = json!(-0.2);
            row
        }
        _ => default_limits_of(advanced),
    }
}

/// 'lockRangeOf' for the listed cards.
pub fn lock_range_of(pci_device_id: Option<&str>) -> Option<Value> {
    let pci = pci_device_id?.to_lowercase();
    match pci.as_str() {
        "0x000056a0" => Some(json!({"voltMin": 0, "voltMax": 1.1, "freqMin": 0, "freqMax": 5000})),
        "0x000056a1" => Some(json!({"voltMin": 0, "voltMax": 1.5, "freqMin": 0, "freqMax": 5000})),
        _ => None,
    }
}

/// 'MockBackend._finalizeCaps': apply the active mode's limits row.
pub fn finalize_caps(caps: &mut Value, mode: &str) {
    let pci_device_id = caps.get("pciDeviceId").and_then(Value::as_str).map(str::to_owned);
    let aib_vendor = caps.get("aibVendor").and_then(Value::as_str).map(str::to_owned);
    let advanced = mode == "advanced";
    caps["ocMode"] = json!(mode);
    let limits = device_limits_of(pci_device_id.as_deref(), aib_vendor.as_deref(), advanced);
    let listed = limits.get("listed") == Some(&Value::Bool(true));
    let row = if listed { limits } else { default_limits_of(advanced) };
    let Some(entries) = row.as_object() else { return; };
    let Some(ranges) = caps.get_mut("ranges").and_then(Value::as_object_mut) else { return; };
    for (canonical, over) in entries {
        if canonical == "listed" { continue; }
        let Some(range) = ranges.get(canonical).cloned() else { continue };
        let units = range.get("units").and_then(Value::as_str);
        if canonical == "powerLimitW" && units != Some("W") { continue; }
        if canonical == "tempLimitC" && units != Some("C") { continue; }
        if canonical == "gpuVoltOffsetV" && units != Some("V") { continue; }
        let mut next = range.clone();
        if let Some(max) = over.get("max").and_then(Value::as_f64) {
            let max = if canonical == "gpuVoltOffsetV" || advanced {
                max
            } else {
                next["max"].as_f64().map(|current| current.min(max)).unwrap_or(max)
            };
            next["max"] = json!(max);
            if let Some(default) = next.get("default").and_then(Value::as_f64).filter(|value| value.is_finite()) {
                next["default"] = json!(default.min(max));
            }
        }
        if let Some(step) = over.get("step").and_then(Value::as_f64) {
            next["step"] = json!(step);
        }
        if canonical == "gpuVoltOffsetV" {
            if let Some(min) = over.get("min").and_then(Value::as_f64) {
                next["min"] = json!(min);
            }
        }
        ranges.insert(canonical.clone(), next);
    }
}

/// 'MockBackend._buildCaps' plus the 'getCapabilities' handler additions
/// (waiver flag + finalize) and the unified wrapper's key override.
pub fn mock_caps(fs: &Featureset, row: &Value, mode: &str, waiver: bool) -> Value {
    let mut controls = Map::new();
    for control in ["gpuFreqOffset", "gpuVoltOffset", "gpuLock", "vramFreqOffset", "vramVoltOffset", "powerLimit", "tempLimit", "vfCurve"] {
        controls.insert(control.into(), json!(fs.supports(control)));
    }
    let mut ranges = fs.ranges();
    let extended = fs.extended_ranges();
    let advanced = mode == "advanced";
    if extended && advanced {
        if let Some(pl) = fs.extended_pl_max() {
            if let Some(range) = ranges.get_mut("powerLimitW") { range["max"] = json!(pl); }
        }
        if let Some(tl) = fs.extended_tl_max() {
            if let Some(range) = ranges.get_mut("tempLimitC") { range["max"] = json!(tl); }
        }
    }
    let controls_value = Value::Object(controls);
    let overclocking_supported = controls_value.as_object()
        .is_some_and(|controls| controls.values().any(|value| value == &Value::Bool(true)));
    let fan = if !fs.has_fan() {
        json!({"canControl": false, "modes": [], "maxRpm": -1, "maxCurvePoints": 0})
    } else if fs.fan_can_control() {
        json!({"canControl": true, "modes": ["auto", "curve"], "maxRpm": 3000,
            "maxCurvePoints": if fs.fan_max_curve_points() > 0 { fs.fan_max_curve_points() } else { 10 }})
    } else {
        json!({"canControl": false, "modes": ["auto", "curve"], "maxRpm": -1,
            "maxCurvePoints": if fs.fan_max_curve_points() > 0 { fs.fan_max_curve_points() } else { 10 }})
    };
    let pci_device_id = fs.pci_device_id();
    let power_capable = extended;
    let mut caps = Map::new();
    caps.insert("oemName".into(), json!("Intel (mock)"));
    caps.insert("deviceKey".into(), row.get("deviceKey").cloned().unwrap_or(Value::Null));
    caps.insert("deviceName".into(), row.get("name").cloned().unwrap_or(Value::Null));
    if let Some(vf_range) = fs.vf_curve_range() { caps.insert("vfCurveRange".into(), vf_range.clone()); }
    caps.insert("memType".into(), fs.mem_type().map(Value::from).unwrap_or(Value::Null));
    caps.insert("controls".into(), controls_value);
    caps.insert("overclockingSupported".into(), json!(overclocking_supported));
    caps.insert("ranges".into(), Value::Object(ranges));
    caps.insert("fan".into(), fan);
    caps.insert("extendedControls".into(), json!({
        "powerLimitW": power_capable && units_are(fs, "powerLimitW", "W"),
        "tempLimitC": extended && units_are(fs, "tempLimitC", "C"),
    }));
    if extended && advanced { caps.insert("extendedRanges".into(), json!(true)); }
    caps.insert("ocMode".into(), json!(mode));
    caps.insert("pciDeviceId".into(), pci_device_id.map(Value::from).unwrap_or(Value::Null));
    let lock_range = fs.lock_range().cloned().or_else(|| {
        (fs.supports("gpuLock")).then(|| lock_range_of(pci_device_id)).flatten()
    });
    if let Some(lock_range) = lock_range { caps.insert("lockRange".into(), lock_range); }
    let aib = aib_of(fs.pci_subsys_vendor_id(), fs.pci_subsys_id());
    caps.insert("aibVendor".into(), aib.as_ref().map(|(vendor, _)| json!(vendor)).unwrap_or(Value::Null));
    caps.insert("aibModel".into(), aib.and_then(|(_, model)| model).map(Value::from).unwrap_or(Value::Null));
    let mut caps = Value::Object(caps);
    caps["waiverAccepted"] = json!(waiver);
    finalize_caps(&mut caps, mode);
    caps["deviceKey"] = row.get("deviceKey").cloned().unwrap_or(Value::Null);
    caps["deviceKeys"] = row.get("deviceKeys").cloned().unwrap_or(Value::Null);
    caps
}

fn units_are(fs: &Featureset, key: &str, units: &str) -> bool {
    fs.ranges().get(key).and_then(|range| range.get("units")).and_then(Value::as_str) == Some(units)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::mock::featureset::load_featureset;

    fn featureset(id: &str) -> Featureset {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("mock").join("featuresets");
        load_featureset(id, &dir).expect(id)
    }

    #[test]
    fn vram_suffix_uses_ceil_gib() {
        assert_eq!(format_device_name("Mock Arc", Some(12 * 1024 * 1024 * 1024), Some("GDDR6")), "Mock Arc 12GB GDDR6");
        assert_eq!(format_device_name("Mock Arc", Some(512 * 1024 * 1024), None), "Mock Arc 512 MB");
        assert_eq!(format_device_name("Mock Arc", None, Some("GDDR6")), "Mock Arc");
    }

    #[test]
    fn inventory_merges_the_windows_controller_only_by_physical_identity() {
        let b580 = build_inventory(&featureset("b580"));
        assert_eq!(b580.len(), 2, "b580 does not share the A770 controller identity");
        assert_eq!(b580[0]["deviceKey"], "pci:0x8086:0xe20b@0000:03:00.0");
        assert_eq!(b580[1]["backendKind"], "os");
        let a770 = build_inventory(&featureset("a770"));
        assert_eq!(a770.len(), 1, "a770 joins the A770 controller by vendor/device");
        assert_eq!(a770[0]["deviceKey"], "pnp:PCI\\VEN_8086&DEV_56A0&SUBSYS_00000000&REV_08");
    }

    #[test]
    fn caps_match_the_mode_shaped_ranges() {
        let fs = featureset("a770");
        let row = primary_row(&fs);
        let advanced = mock_caps(&fs, &row, "advanced", false);
        assert_eq!(advanced["ranges"]["powerLimitW"]["max"], 375.0);
        assert_eq!(advanced["ranges"]["tempLimitC"]["max"], 115.0);
        assert_eq!(advanced["ranges"]["gpuVoltOffsetV"]["min"], -0.2);
        let stock = mock_caps(&fs, &row, "stock", false);
        assert_eq!(stock["ranges"]["powerLimitW"]["max"], 252.0);
        assert_eq!(stock["ranges"]["tempLimitC"]["max"], 90.0);
        assert!(stock.get("extendedRanges").is_none());
        let b580 = featureset("b580");
        let caps = mock_caps(&b580, &primary_row(&b580), "advanced", false);
        assert_eq!(caps["extendedControls"]["powerLimitW"], false);
        assert_eq!(caps["ranges"]["powerLimitW"]["units"], "%");
    }

    #[test]
    fn a580_mock_advanced_matches_native_300w_range() {
        let raw_ranges = || json!({
            "powerLimitW": {"min": 50, "max": 180, "step": 1, "default": 180, "units": "W"},
        });
        let mut advanced = json!({"pciDeviceId": "0x000056a2", "ranges": raw_ranges()});
        finalize_caps(&mut advanced, "advanced");
        assert_eq!(advanced["ranges"]["powerLimitW"]["max"], 300.0);
        let mut stock = json!({"pciDeviceId": "0x000056a2", "ranges": raw_ranges()});
        finalize_caps(&mut stock, "stock");
        assert_eq!(stock["ranges"]["powerLimitW"]["max"], 180.0);
    }
}
