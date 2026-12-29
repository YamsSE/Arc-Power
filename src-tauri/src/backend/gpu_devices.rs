//! Read-only GPU inventory mapped to the existing DeviceInfo contract.
//! Enumeration is opt-in: `list_devices` is only called by the live probe or
//! after the caller supplies the trusted IntelControlLib.dll path.
use super::driver_package::{discover_active_intel_display_packages, DiscoveryStatus};
use super::igcl_read_only::{AdapterInfo, IgclError, ReadOnlyIgcl};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const GDDR6_TOKENS: &[&str] = &["a310", "a350", "a370", "a380", "a580", "a750", "a770", "b50", "b570", "b580", "b60"];

/// Intel is the only vendor IGCL can own. Every read path must check this
/// before it loads a driver library.
pub(crate) const INTEL_VENDOR_ID: u16 = 0x8086;
/// AMD display adapters can be APUs. The vendor-neutral name classifier below
/// is Intel-only for historical reasons, so AMD gets its own rule.
const AMD_VENDOR_ID: u16 = 0x1002;

#[cfg(windows)]
pub(crate) fn registry_vram_bytes(adapter: &AdapterInfo) -> Option<u64> {
    let subsys = (adapter.pci_subsys_id != 0 && adapter.pci_subsys_vendor_id != 0)
        .then(|| format!("{:04X}{:04X}", adapter.pci_subsys_id, adapter.pci_subsys_vendor_id));
    super::os_gpu_inventory::registry_memory(adapter.pci_vendor_id as u16, adapter.pci_device_id as u16, subsys.as_deref())
}

#[cfg(not(windows))]
fn registry_vram_bytes(_adapter: &AdapterInfo) -> Option<u64> { None }

fn strip_vram_suffix(name: &str) -> String {
    regex::Regex::new(r"(?i)\s+\d+\s*GB(?:\s+\S+)?$").unwrap().replace(name, "").into_owned()
}

pub(crate) fn is_integrated_style(name: &str) -> bool {
    let name = strip_vram_suffix(name);
    let has = |pattern: &str| regex::Regex::new(pattern).unwrap().is_match(&name);
    if has(r"(?i)\b(?:iris|uhd|hd graphics|xe graphics)\b") { return true; }
    if has(r"(?i)\barc\b") && has(r"(?i)\b(?:[ab]\d{2,4}m|b(?:370|390)|mobile|integrated|igpu)\b") { return true; }
    if has(r"(?i)\bintel(?:\s*\([^)]*\))?\s+graphics\b") && !has(r"(?i)\barc\b") { return true; }
    has(r"(?i)\barc\b") && !has(r"(?i)\b(?:a\d{3}|b\d{2,3}|pro)\b")
}

pub(crate) fn is_mobile(name: &str) -> bool {
    regex::Regex::new(r"(?i)\b(?:[ab]\d{3,4}m|b(?:370|390)|mobile)\b").unwrap().is_match(name)
}

/// AMD APU/IGP name rule. Mirrors `device_selection::is_integrated_focus_device`
/// and the renderer's `isIntegratedStyleDevice` so every layer agrees on the
/// same OS row. A discrete Radeon name (for example "AMD Radeon RX 9070 XT")
/// never matches these patterns.
pub(crate) fn is_amd_integrated_style(name: &str) -> bool {
    let name = strip_vram_suffix(name);
    let has = |pattern: &str| regex::Regex::new(pattern).unwrap().is_match(&name);
    has(r"(?i)\b(?:igpu|integrated)\b")
        || has(r"(?i)\b(?:amd\s+)?radeon(?:\s*\([^)]*\))?\s+graphics\b")
        || has(r"(?i)\b(?:radeon|vega)(?:\s*\([^)]*\))?\s+\d{3,4}m\b")
}

/// The `integrated` flag the OS inventory reports for one adapter.
///
/// `is_integrated_style` stays the Intel-only building block (its pins must
/// not change), and AMD display rows add the APU rule above. Every other
/// vendor keeps today's classification byte-for-byte.
pub(crate) fn is_integrated_for_vendor(name: &str, vendor_id: u16) -> bool {
    is_integrated_style(name) || (vendor_id == AMD_VENDOR_ID && is_amd_integrated_style(name))
}

fn mem_type(name: &str) -> Value {
    let tokens: std::collections::HashSet<String> = regex::Regex::new(r"[a-z0-9]+").unwrap()
        .find_iter(&name.to_lowercase()).map(|token| token.as_str().to_owned()).collect();
    if GDDR6_TOKENS.iter().any(|token| tokens.contains(*token)) { json!("GDDR6") } else { Value::Null }
}

fn format_device_name(name: &str, vram_bytes: Option<u64>) -> String {
    let Some(bytes) = vram_bytes.filter(|bytes| *bytes > 0) else { return name.to_owned(); };
    if bytes >= 1024 * 1024 * 1024 {
        let gib = (bytes + (1024 * 1024 * 1024) - 1) / (1024 * 1024 * 1024);
        let suffix = match mem_type(name) { Value::String(value) => format!(" {value}"), _ => String::new() };
        format!("{name} {gib}GB{suffix}")
    } else {
        format!("{name} {} MB", bytes / (1024 * 1024))
    }
}

/// Decode IGCL's little-endian 8-byte device id into the Windows LUID pair.
/// The string is formatted byte-by-byte from `to_le_bytes()`, so the first
/// four bytes are the low part and the next four are the high part.
fn luid_parts(text: &str) -> Option<(u32, u32)> {
    if text.len() != 16 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) { return None; }
    let mut bytes = [0u8; 8];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    let value = u64::from_le_bytes(bytes);
    Some(((value >> 32) as u32, value as u32))
}

/// Canonical Windows LUID spelling from the raw pDeviceID hex:
/// `0x{high:08x}:{low:08x}`. A zero or malformed raw id is unavailable
/// (`None`), never a comparable string. Both the renderer inventory and
/// legacy observations use this one helper.
pub(crate) fn canonical_luid(raw: Option<&str>) -> Option<String> {
    let (high, low) = luid_parts(raw?)?;
    (high != 0 || low != 0).then(|| format!("0x{high:08x}:0x{low:08x}"))
}

pub(crate) fn device_key(device: &Value) -> String {
    let vendor = device["pciVendorId"].as_str().unwrap_or("").to_lowercase();
    let pci = device["pciDeviceId"].as_str().unwrap_or("").to_lowercase();
    let bus = device["bdf"]["bus"].as_i64().unwrap_or(-1);
    let slot = device["bdf"]["device"].as_i64().unwrap_or(-1);
    let function = device["bdf"]["function"].as_i64().unwrap_or(-1);
    // A zeroed adapter_bdf is the binding's "not supplied" shape.
    let has_bdf = bus != 0 || slot != 0 || function != 0;
    format!("pci:{vendor}:{pci}@{}:{}.{}", if has_bdf { bus } else { -1 },
        if has_bdf { slot } else { -1 }, if has_bdf { function } else { -1 })
}

/// Map IGCL adapters to the renderer's exact listDevices shape. `vram` is
/// injected so the sysinfo owner can supply the registry value; without it
/// the plain adapter name is preserved.
pub fn map_adapters(adapters: &[AdapterInfo], vram: impl Fn(&AdapterInfo) -> Option<u64>) -> Value {
    let mut mapped: Vec<(bool, String, usize, Value)> = Vec::new();
    for (index, adapter) in adapters.iter().enumerate() {
        let name = adapter.name.trim().to_owned();
        let integrated = (adapter.graphics_adapter_properties & 1) != 0 || is_integrated_style(&name);
        let vram_bytes = vram(adapter);
        let luid = canonical_luid(adapter.luid.as_deref());
        let mut device = json!({
            "id": 0,
            "name": format_device_name(&name, vram_bytes),
            "type": "GRAPHICS",
            "pciVendorId": format!("0x{:08x}", adapter.pci_vendor_id),
            "pciDeviceId": format!("0x{:08x}", adapter.pci_device_id),
            "revId": adapter.rev_id,
            "bdf": {"bus": adapter.bdf.bus, "device": adapter.bdf.device, "function": adapter.bdf.function},
            "luid": luid,
            "driverVersion": adapter.driver_version,
            "graphicsClockMHz": adapter.graphics_clock_mhz,
            "numXeCores": adapter.num_xe_cores,
            "integrated": integrated,
            "mobile": is_mobile(&name),
            "vramBytes": vram_bytes,
            "sharedMemoryBytes": Value::Null,
            "sharedMemorySource": Value::Null,
            "memType": mem_type(&name),
            "pciSubsysVendorId": if adapter.pci_subsys_vendor_id == 0 { Value::Null } else { json!(adapter.pci_subsys_vendor_id) },
            "pciSubsysId": if adapter.pci_subsys_id == 0 { Value::Null } else { json!(adapter.pci_subsys_id) },
            "deviceKey": Value::Null,
        });
        let key = device_key(&device);
        device["deviceKey"] = json!(key);
        mapped.push((integrated, key, index, device));
    }
    // Discrete first, then stable hardware key, then enumeration order.
    mapped.sort_by(|left, right| left.0.cmp(&right.0).then(left.1.cmp(&right.1)).then(left.2.cmp(&right.2)));
    Value::Array(mapped.into_iter().enumerate().map(|(id, (_, _, _, mut device))| {
        device["id"] = json!(id);
        device
    }).collect())
}

fn list_devices_detailed(dll_path: &Path) -> Result<Value, IgclError> {
    let mut igcl = ReadOnlyIgcl::load(dll_path)?;
    let adapters = match igcl.enumerate_adapters() {
        Ok(adapters) => adapters,
        Err(error) => { let _ = igcl.close(); return Err(error); }
    };
    igcl.close()?;
    Ok(map_adapters(&adapters, registry_vram_bytes))
}

pub fn list_devices(dll_path: &Path) -> Result<Value, String> {
    list_devices_detailed(dll_path).map_err(|error| error.to_string())
}

/// Distinct once-per-process graphics-diagnostic codes for locate/enumerate
/// failures (REQ-G2). The enumerate-error code embeds the IGCL status so
/// different driver refusals stay distinguishable in the support bundle.
pub(crate) const DLL_NOT_FOUND_CODE: &str = "dll-not-found";
pub(crate) const ENUMERATE_EMPTY_CODE: &str = "enumerate-empty";

pub(crate) fn enumerate_failure_code(status: Option<u32>) -> String {
    match status {
        Some(status) => format!("enumerate-error:0x{status:08x}"),
        None => "enumerate-error:unknown".to_owned(),
    }
}

/// INF basename (never a full path) for a located DLL's package directory,
/// for diagnostic logging. Falls back to the package folder name itself.
fn inf_basename_for_dll(dll_path: &Path) -> Option<String> {
    let parent = dll_path.parent()?;
    if let Ok(entries) = std::fs::read_dir(parent) {
        let mut infs: Vec<String> = entries.flatten().filter_map(|entry| {
            let path = entry.path();
            path.extension().and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("inf"))
                .then(|| entry.file_name().to_string_lossy().into_owned())
        }).collect();
        infs.sort();
        if let Some(inf) = infs.into_iter().next() { return Some(inf); }
    }
    parent.file_name().map(|name| name.to_string_lossy().into_owned())
}

fn log_igcl_probe_failure(code: &str, driver: &str, message: &str) {
    super::graphics::log_graphics_unavailable(code, "igcl-enumeration", "unknown adapter", driver, message);
}

/// Locate + enumerate for the merged inventory. Failures are logged once per
/// process with distinct codes instead of being swallowed into an empty row
/// set (REQ-G2); the synthetic OS presentation downstream is unchanged.
fn locate_and_enumerate() -> Option<Value> {
    let path = locate_dll()?;
    match list_devices_detailed(&path) {
        Ok(devices) => {
            if devices.as_array().is_some_and(|rows| rows.is_empty()) {
                let driver = inf_basename_for_dll(&path).unwrap_or_else(|| "unknown".to_owned());
                log_igcl_probe_failure(ENUMERATE_EMPTY_CODE, &driver,
                    "enumerate-empty: IGCL enumerated zero adapters");
            }
            Some(devices)
        }
        Err(error) => {
            let code = enumerate_failure_code(error.status);
            let status = error.status.map(|s| format!("0x{s:08x}")).unwrap_or_else(|| "unknown".to_owned());
            let driver = inf_basename_for_dll(&path).unwrap_or_else(|| "unknown".to_owned());
            // Operation + status + INF basename only: a driver detail string
            // could embed a full DLL path, which must never reach the log.
            log_igcl_probe_failure(&code, &driver,
                &format!("enumerate-error operation={} status={status}", error.operation));
            None
        }
    }
}

/// Which IGCL decision the process-wide OS display inventory proves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IgclReadGate {
    /// An Intel adapter is present (or the inventory cannot prove otherwise):
    /// the historical Intel path is untouched.
    Allowed,
    /// A non-empty display inventory contains no Intel adapter. IGCL can never
    /// succeed here, so it must not even be initialised.
    NoIntelAdapter,
    /// Hybrid inventory: the vendor of the requested row decides.
    PerAdapter,
}

/// The cached vendor list of the OS display-class inventory. `None` means the
/// enumeration produced nothing, so no gate can be proven and every caller
/// keeps its previous behaviour. Read-only SetupAPI/registry, no driver call.
pub(crate) fn os_display_vendors() -> Option<Vec<u16>> {
    static CACHED: OnceLock<Option<Vec<u16>>> = OnceLock::new();
    CACHED.get_or_init(|| {
        let adapters = super::os_gpu_inventory::enumerate();
        (!adapters.is_empty()).then(|| adapters.iter().map(|adapter| adapter.vendor_id).collect())
    }).clone()
}

/// Pure decision over a proven vendor list. Extracted so the gate can be
/// pinned without touching SetupAPI or a driver library.
pub(crate) fn read_gate(vendors: Option<&[u16]>) -> IgclReadGate {
    let Some(vendors) = vendors.filter(|vendors| !vendors.is_empty()) else {
        return IgclReadGate::Allowed;
    };
    if !vendors.contains(&INTEL_VENDOR_ID) { return IgclReadGate::NoIntelAdapter; }
    if vendors.iter().all(|vendor| *vendor == INTEL_VENDOR_ID) { return IgclReadGate::Allowed; }
    IgclReadGate::PerAdapter
}

/// Enumerate IGCL rows only when the inventory allows it. The enumerator is a
/// parameter so a test can prove it is never invoked for a non-Intel machine
/// (no ctlInit, no DLL load).
fn igcl_rows_for_inventory(
    vendors: Option<&[u16]>,
    enumerate: impl FnOnce() -> Option<Value>,
) -> Vec<Value> {
    if read_gate(vendors) == IgclReadGate::NoIntelAdapter { return Vec::new(); }
    enumerate().and_then(|devices| devices.as_array().cloned()).unwrap_or_default()
}

fn merged_row(device_id: u64) -> Option<Value> {
    let index = usize::try_from(device_id).ok()?;
    list_devices_merged().as_array()?.get(index).cloned()
}

/// `Some(row)` when IGCL must not be touched for this device ordinal.
///
/// The row is the merged inventory row (when resolvable) so a caller can build
/// the non-Intel read surface without a second enumeration. `None` keeps the
/// historical Intel path.
pub(crate) fn denied_igcl_row(device_id: u64) -> Option<Option<Value>> {
    denied_igcl_row_with(device_id, os_display_vendors().as_deref(), merged_row)
}

/// Pure form of the per-device gate: the vendor list and the row lookup are
/// parameters so the predicate can be pinned without SetupAPI or a driver.
fn denied_igcl_row_with(
    device_id: u64,
    vendors: Option<&[u16]>,
    row_for: impl FnOnce(u64) -> Option<Value>,
) -> Option<Option<Value>> {
    match read_gate(vendors) {
        IgclReadGate::Allowed => None,
        IgclReadGate::NoIntelAdapter => Some(row_for(device_id)),
        IgclReadGate::PerAdapter => {
            let row = row_for(device_id);
            let non_intel = row.as_ref()
                .is_some_and(|row| vendor_id_of(row) != INTEL_VENDOR_ID);
            non_intel.then_some(row)
        }
    }
}

/// IGCL rows keep their existing ids; OS-only rows are appended afterwards.
/// This preserves native control/capability routing for Intel adapters while
/// making non-Intel and hybrid inventory visible to the renderer.
pub fn list_devices_merged() -> Value {
    let mut rows: Vec<Value> = igcl_rows_for_inventory(os_display_vendors().as_deref(), locate_and_enumerate);
    // This complete snapshot is used only to prove backwards-compatible
    // aliases. A partial display inventory is useful for showing OS-only
    // rows, but cannot establish that an alias is unique.
    if let Ok(alias_adapters) = super::os_gpu_inventory::enumerate_for_alias_validation() {
        add_unique_legacy_aliases(&mut rows, &alias_adapters);
    }
    let os_adapters = super::os_gpu_inventory::enumerate();
    // One cached DXGI snapshot per inventory pass; every OS row selects from it.
    let dxgi_adapters = super::adapter_luid::adapters_snapshot();
    rows = merge_os_rows(rows, os_adapters, &dxgi_adapters);
    let mut next_index: HashMap<String, u32> = HashMap::new();
    for row in rows.iter_mut() {
        let vendor = row.get("gpuVendor").and_then(Value::as_str).map(str::to_owned)
            .unwrap_or_else(|| super::os_gpu_inventory::vendor_name(vendor_id_of(row)).to_owned());
        let next = next_index.entry(vendor.clone()).or_insert(0);
        row["gpuVendor"] = json!(vendor);
        row["vendorIndex"] = json!(*next);
        *next += 1;
    }
    let counts: HashMap<String, u32> = rows.iter().filter_map(|row| {
        row.get("gpuVendor").and_then(Value::as_str).map(str::to_owned)
    }).fold(HashMap::new(), |mut counts, vendor| { *counts.entry(vendor).or_insert(0) += 1; counts });
    for row in rows.iter_mut() {
        let count = row.get("gpuVendor").and_then(Value::as_str)
            .and_then(|vendor| counts.get(vendor)).copied().unwrap_or(1);
        row["vendorCount"] = json!(count);
    }
    Value::Array(rows)
}

/// Append synthetic OS rows for adapters IGCL did not already claim. An
/// empty IGCL row set appends every OS adapter; a non-empty one suppresses
/// Intel OS duplicates by PCI+BDF identity (REQ-G3/G4). Extracted for tests.
fn merge_os_rows(
    mut rows: Vec<Value>,
    os_adapters: Vec<super::os_gpu_inventory::OsAdapter>,
    dxgi_adapters: &[super::adapter_luid::DxgiAdapter],
) -> Vec<Value> {
    let append_all = rows.is_empty();
    let mut os_rows = Vec::new();
    for adapter in os_adapters {
        if !append_all && adapter.vendor_id == 0x8086 { continue; }
        if rows.iter().any(|row| os_matches_igcl(&adapter, row)) { continue; }
        let utilization_luid = super::adapter_luid::select_luid(
            adapter.vendor_id,
            adapter.device_id,
            adapter.subsys_id,
            adapter.subsys_vendor_id,
            dxgi_adapters,
        ).map(super::adapter_luid::format_luid);
        os_rows.push(os_row(&adapter, rows.len() + os_rows.len(), utilization_luid));
    }
    rows.extend(os_rows);
    rows
}

fn vendor_id_of(row: &Value) -> u16 {
    row.get("pciVendorId").and_then(Value::as_str)
        .and_then(|value| u32::from_str_radix(value.trim_start_matches("0x"), 16).ok())
        .map(|value| value as u16)
        .unwrap_or(0)
}

fn pci_device_id_of(row: &Value) -> Option<u16> {
    row.get("pciDeviceId").and_then(Value::as_str)
        .and_then(|value| u32::from_str_radix(value.trim_start_matches("0x"), 16).ok())
        .map(|value| value as u16)
}

fn os_matches_igcl(adapter: &super::os_gpu_inventory::OsAdapter, row: &Value) -> bool {
    if vendor_id_of(row) != adapter.vendor_id { return false; }
    if pci_device_id_of(row) != Some(adapter.device_id) { return false; }
    let row_bdf = (row["bdf"]["bus"].as_u64(), row["bdf"]["device"].as_u64(), row["bdf"]["function"].as_u64());
    if let (Some((bus, device, function)), (Some(row_bus), Some(row_device), Some(row_function))) = (adapter.bdf, row_bdf) {
        return bus as u64 == row_bus && device as u64 == row_device && function as u64 == row_function;
    }
    true
}

/// Keep the pre-1.3 PNP identity as an alias for profiles saved by the
/// Electron inventory. Add it to an IGCL row only when PCI ids and a complete
/// nonzero BDF prove one OS row maps to one IGCL row. Matching by model, PCI
/// ids alone, or enumeration order is not sufficient for a writable alias.
fn add_unique_legacy_aliases(rows: &mut [Value], adapters: &[super::os_gpu_inventory::OsAdapter]) {
    let aliases: Vec<(usize, Vec<String>)> = rows.iter().enumerate().filter_map(|(index, row)| {
        let matches: Vec<&super::os_gpu_inventory::OsAdapter> = adapters.iter()
            .filter(|adapter| strict_os_matches_igcl(adapter, row))
            .collect();
        if matches.len() != 1 { return None; }
        let adapter = matches[0];
        if adapter.pnp.trim().is_empty() || adapters.iter().filter(|candidate| candidate.pnp == adapter.pnp).count() != 1 {
            return None;
        }
        if rows.iter().filter(|candidate| strict_os_matches_igcl(adapter, candidate)).count() != 1 {
            return None;
        }
        let (bus, device, function) = adapter.bdf?;
        let vendor = format!("0x{:04x}", adapter.vendor_id);
        let pci_device = format!("0x{:04x}", adapter.device_id);
        Some((index, vec![
            format!("pnp:{}", adapter.pnp),
            // Legacy Electron `deviceHardwareKey` spelling.
            format!("pci:{vendor}:{pci_device}@{bus}:{device}.{function}"),
            // Legacy enriched-inventory alias with a canonical Windows BDF.
            format!("pci:{vendor}:{pci_device}@0000:{bus:02x}:{device:02x}.{function}"),
        ]))
    }).collect();
    for (index, candidates) in aliases {
        let aliases = rows[index]["deviceKeys"].as_array_mut();
        if let Some(aliases) = aliases {
            for alias in candidates {
                if !aliases.iter().any(|existing| existing.as_str() == Some(&alias)) {
                    aliases.push(json!(alias));
                }
            }
        } else {
            let key = rows[index].get("deviceKey").cloned();
            let mut keys = key.into_iter().collect::<Vec<_>>();
            keys.extend(candidates.into_iter().map(|alias| json!(alias)));
            rows[index]["deviceKeys"] = json!(keys);
        }
    }
}

fn strict_os_matches_igcl(adapter: &super::os_gpu_inventory::OsAdapter, row: &Value) -> bool {
    if vendor_id_of(row) != adapter.vendor_id || pci_device_id_of(row) != Some(adapter.device_id) {
        return false;
    }
    let Some((bus, device, function)) = adapter.bdf else { return false; };
    if (bus, device, function) == (0, 0, 0) { return false; }
    let row_bdf = (row["bdf"]["bus"].as_u64(), row["bdf"]["device"].as_u64(), row["bdf"]["function"].as_u64());
    row_bdf == (Some(bus as u64), Some(device as u64), Some(function as u64))
}

/// Capture the user's raw SUBSYS token once per process. Board-partner decode
/// happens in the renderer; this line keeps the hardware evidence visible when
/// a subsystem vendor is not in the decode table.
fn log_os_subsys_once(adapter: &super::os_gpu_inventory::OsAdapter) {
    let Some(token) = adapter.subsys.as_deref().filter(|token| !token.is_empty()) else { return; };
    let (Some(id), Some(vendor)) = (adapter.subsys_id, adapter.subsys_vendor_id) else { return; };
    static LOGGED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let logged = LOGGED.get_or_init(|| Mutex::new(HashSet::new()));
    let Ok(mut logged) = logged.lock() else { return; };
    if !logged.insert(token.to_owned()) { return; }
    eprintln!("[gpu] SUBSYS_{token} -> id=0x{id:04x}, vendor=0x{vendor:04x}");
}

fn os_row(
    adapter: &super::os_gpu_inventory::OsAdapter,
    id: usize,
    utilization_luid: Option<String>,
) -> Value {
    log_os_subsys_once(adapter);
    let bdf = adapter.bdf.map(|(bus, device, function)| json!({
        "bus": bus, "device": device, "function": function,
    })).unwrap_or(Value::Null);
    let key = format!("pnp:{}", adapter.pnp);
    let mut keys = vec![key.clone()];
    if let Some((bus, device, function)) = adapter.bdf {
        keys.push(format!("pci:0x{:08x}:0x{:08x}@{}:{}.{}", adapter.vendor_id, adapter.device_id, bus, device, function));
    }
    let driver_version = Value::String(String::new());
    json!({
        "id": id,
        "name": adapter.name,
        "type": "GRAPHICS",
        "pciVendorId": format!("0x{:08x}", adapter.vendor_id),
        "pciDeviceId": format!("0x{:08x}", adapter.device_id),
        "revId": 0,
        "bdf": bdf,
        "luid": Value::Null,
        "utilizationLuid": utilization_luid,
        "driverVersion": driver_version,
        "graphicsClockMHz": 0,
        "numXeCores": 0,
        // Recomputed so an OS row is self-consistent even when its adapter
        // snapshot predates the vendor-aware classifier.
        "integrated": adapter.integrated
            || is_integrated_for_vendor(&adapter.name, adapter.vendor_id),
        "mobile": adapter.mobile,
        "synthetic": true,
        "backendKind": "os",
        "deviceKey": key,
        "deviceKeys": keys,
        "pnpDeviceId": adapter.pnp,
        "gpuVendor": adapter.gpu_vendor,
        "vendorIndex": 0,
        "vendorCount": 0,
        "vramBytes": adapter.vram_bytes,
        "sharedMemoryBytes": Value::Null,
        "sharedMemorySource": Value::Null,
        "memType": Value::Null,
        "pciSubsysVendorId": adapter.subsys_vendor_id.map_or(Value::Null, |value| json!(value)),
        "pciSubsysId": adapter.subsys_id.map_or(Value::Null, |value| json!(value)),
        "displayActive": Value::Null,
        "osController": {
            "name": adapter.name,
            "vramBytes": adapter.vram_bytes,
            "sharedMemoryBytes": Value::Null,
            "sharedMemorySource": Value::Null,
            "pnpDeviceId": adapter.pnp,
            "driverVersion": Value::Null,
            "displayActive": Value::Null,
            "rebarActive": Value::Null,
            "luid": Value::Null,
        },
        "osLuid": Value::Null,
    })
}

const DRIVER_STORE_ROOT: &str = r"C:\Windows\System32\DriverStore\FileRepository";
/// Both Intel display package families: Panther Lake iGPUs install the
/// non-"_d" iigd_dch package, Battlemage/Alchemist the iigd_dch_d one.
const DRIVER_STORE_PREFIXES: &[&str] = &["iigd_dch.inf_amd64_", "iigd_dch_d.inf_amd64_"];

/// The exact active-package answer (REQ-G1 step 1), cached once per process.
/// `dll` is only `Some` for a complete (Available) discovery; a partial one
/// fails closed and contributes at most its driver version as a DriverStore
/// preference, never a guessed DLL path.
#[derive(Clone, Debug, Default)]
struct ActivePackage {
    dll: Option<PathBuf>,
    version: Option<String>,
    inf_basename: Option<String>,
}

fn active_package() -> ActivePackage {
    static CACHED: OnceLock<ActivePackage> = OnceLock::new();
    CACHED.get_or_init(|| {
        let Ok(discovery) = discover_active_intel_display_packages() else {
            return ActivePackage::default();
        };
        if discovery.status == DiscoveryStatus::Available {
            if let Some(package) = discovery.packages.first() {
                let basename = package.store_inf.file_name()
                    .map(|name| name.to_string_lossy().into_owned());
                if package.dll_path.is_file() {
                    return ActivePackage {
                        dll: Some(package.dll_path.clone()),
                        version: Some(package.version.clone()),
                        inf_basename: basename,
                    };
                }
            }
        }
        let first = discovery.packages.first();
        ActivePackage {
            dll: None,
            version: first.map(|package| package.version.clone()),
            inf_basename: first.and_then(|package| package.store_inf.file_name()
                .map(|name| name.to_string_lossy().into_owned())),
        }
    }).clone()
}

/// The `DriverVer` version declared by a package folder's INF, if any.
fn inf_driver_version(dir: &Path) -> Option<String> {
    let mut infs: Vec<PathBuf> = std::fs::read_dir(dir).ok()?.flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("inf")))
        .collect();
    infs.sort();
    for inf in infs {
        let Ok(bytes) = std::fs::read(&inf) else { continue; };
        for line in String::from_utf8_lossy(&bytes).lines() {
            let Some((lhs, rhs)) = line.split_once('=') else { continue; };
            if !lhs.trim().eq_ignore_ascii_case("DriverVer") { continue; }
            let version = rhs.rsplit(',').next().unwrap_or("").trim().trim_matches('"').trim();
            if !version.is_empty() { return Some(version.to_owned()); }
        }
    }
    None
}

fn driver_store_dll_in(root: &Path, active_version: Option<&str>) -> Option<PathBuf> {
    struct Candidate { path: PathBuf, modified: std::time::SystemTime, version: Option<String> }
    let mut candidates = Vec::new();
    for entry in std::fs::read_dir(root).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !DRIVER_STORE_PREFIXES.iter().any(|prefix| name.starts_with(prefix)) { continue; }
        let dir = entry.path();
        let path = dir.join("IntelControlLib.dll");
        if !path.is_file() { continue; }
        let modified = std::fs::metadata(&path).and_then(|metadata| metadata.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        // The INF is only read when an active version exists to match
        // against; the common no-version scan stays a directory listing.
        let version = active_version.map(|_| inf_driver_version(&dir)).flatten();
        candidates.push(Candidate { version, path, modified });
    }
    // Active-driver-version match beats folder mtime (REQ-G1 step 2): a stale
    // but newer package folder must not shadow the installed driver.
    if active_version.is_some() {
        let matched = candidates.iter()
            .filter(|candidate| candidate.version.as_deref()
                .is_some_and(|version| version.eq_ignore_ascii_case(active_version.unwrap_or_default())));
        if let Some(best) = matched.max_by(|a, b| a.modified.cmp(&b.modified).then_with(|| a.path.cmp(&b.path))) {
            return Some(best.path.clone());
        }
    }
    candidates.into_iter()
        .max_by(|a, b| a.modified.cmp(&b.modified).then_with(|| a.path.cmp(&b.path)))
        .map(|candidate| candidate.path)
}

/// Locate the trusted IGCL runtime.
///
/// The bundled 2023 `IntelControlLib.dll` is present in every packaged build,
/// so path presence alone used to make every read channel call `ctlInit` on a
/// machine with no Intel adapter (status 0x40000009 on AMD). When the OS
/// display inventory is non-empty and proves there is no Intel adapter, IGCL
/// cannot succeed: report the runtime as absent instead of loading it. An
/// empty/unavailable inventory keeps the historical behaviour.
fn bundled_dll_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(root) = std::env::current_exe().ok().and_then(|path| path.parent().map(Path::to_path_buf)) {
        candidates.push(root.join("resources/app.asar.unpacked/src/main/backend/igcl2023/IntelControlLib.dll"));
    }
    candidates.push(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
        .join("src-tauri/resources/igcl2023/IntelControlLib.dll"));
    candidates
}

/// Locate order (REQ-G1): explicit env override, then the exact active
/// package, then the DriverStore scan (both prefixes, active-version
/// preferred), then the bundled 2023 DLL as the final fallback.
fn locate_dll_with(
    env_override: Option<PathBuf>,
    active: &ActivePackage,
    store_root: &Path,
    bundled: &[PathBuf],
) -> Option<PathBuf> {
    if let Some(path) = env_override.filter(|path| path.is_file()) { return Some(path); }
    if let Some(path) = active.dll.as_ref().filter(|path| path.is_file()) { return Some(path.clone()); }
    if let Some(path) = driver_store_dll_in(store_root, active.version.as_deref()) { return Some(path); }
    bundled.iter().find(|path| path.is_file()).cloned()
}

pub fn locate_dll() -> Option<PathBuf> {
    if read_gate(os_display_vendors().as_deref()) == IgclReadGate::NoIntelAdapter {
        return None;
    }
    let env_override = std::env::var_os("ARC_POWER_IGCL_DLL").map(PathBuf::from);
    let active = active_package();
    let located = locate_dll_with(env_override, &active, Path::new(DRIVER_STORE_ROOT), &bundled_dll_candidates());
    if located.is_none() {
        // Logged here (not at every caller) so the reason reaches
        // graphics-diagnostic.log once per process instead of vanishing
        // into each caller's own fallback (REQ-G2).
        let driver = active.inf_basename.as_deref().unwrap_or("unknown");
        log_igcl_probe_failure(DLL_NOT_FOUND_CODE, driver,
            "dll-not-found: no IGCL runtime located via active package, DriverStore, or bundled fallback");
    }
    located
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::igcl_read_only::AdapterBdf;
    fn adapter(name: &str, device: u32, integrated: bool) -> AdapterInfo {
        AdapterInfo { index: 0, name: name.into(), device_type: 1, pci_vendor_id: 0x8086,
            pci_device_id: device, rev_id: 8, pci_subsys_id: 0, pci_subsys_vendor_id: 0,
            bdf: AdapterBdf { bus: 3, device: 0, function: 0 },
            luid: Some("0100000000000000".into()), driver_version: "0x0000000000000001".into(),
            graphics_adapter_properties: if integrated { 1 } else { 0 },
            graphics_clock_mhz: 2400, num_xe_cores: 512 }
    }
    #[test]
    fn os_only_rows_keep_the_renderer_inventory_shape() {
        let adapter = crate::backend::os_gpu_inventory::OsAdapter {
            name: "NVIDIA GeForce RTX 4070".into(),
            pnp: "PCI\\VEN_10DE&DEV_2684&SUBSYS_146219DA".into(),
            vendor_id: 0x10de, device_id: 0x2684, subsys: Some("146219DA".into()),
            subsys_id: Some(0x1462), subsys_vendor_id: Some(0x19da),
            bdf: Some((1, 0, 0)), vram_bytes: Some(12 * 1024 * 1024 * 1024),
            gpu_vendor: "nvidia", integrated: false, mobile: false,
        };
        let row = os_row(&adapter, 3, None);
        assert_eq!(row["id"], 3);
        assert_eq!(row["synthetic"], true);
        assert_eq!(row["backendKind"], "os");
        assert_eq!(row["deviceKey"], "pnp:PCI\\VEN_10DE&DEV_2684&SUBSYS_146219DA");
        assert_eq!(row["bdf"], json!({"bus":1,"device":0,"function":0}));
        assert_eq!(row["gpuVendor"], "nvidia");
        assert_eq!(row["vendorIndex"], 0);
        assert_eq!(row["osController"]["pnpDeviceId"], adapter.pnp);
        assert_eq!(row["deviceKeys"].as_array().unwrap().len(), 2);
    }
    #[test]
    fn os_row_exposes_subsys_split_and_utilization_luid_but_keeps_identity_luids_null() {
        let adapter = crate::backend::os_gpu_inventory::OsAdapter {
            name: "AMD Radeon RX 9070 XT".into(),
            pnp: "PCI\\VEN_1002&DEV_7550&SUBSYS_88111EAE".into(),
            vendor_id: 0x1002, device_id: 0x7550, subsys: Some("88111EAE".into()),
            subsys_id: Some(0x8811), subsys_vendor_id: Some(0x1eae),
            bdf: Some((3, 0, 0)), vram_bytes: Some(16 * 1024 * 1024 * 1024),
            gpu_vendor: "amd", integrated: false, mobile: false,
        };
        let row = os_row(&adapter, 2, Some("0x00000000:0x0000adfb".into()));
        assert_eq!(row["pciSubsysVendorId"], json!(0x1eae));
        assert_eq!(row["pciSubsysId"], json!(0x8811));
        assert_eq!(row["utilizationLuid"], json!("0x00000000:0x0000adfb"));
        assert_eq!(row["luid"], Value::Null);
        assert_eq!(row["osLuid"], Value::Null);
        assert_eq!(row["osController"]["luid"], Value::Null);
    }
    #[test]
    fn os_rows_match_igcl_identity_by_pci_and_bdf() {
        let adapter = crate::backend::os_gpu_inventory::OsAdapter {
            name: "Intel Arc".into(), pnp: "PCI\\VEN_8086&DEV_56A0".into(),
            vendor_id: 0x8086, device_id: 0x56a0, subsys: None,
            subsys_id: None, subsys_vendor_id: None, bdf: Some((3, 0, 0)),
            vram_bytes: None, gpu_vendor: "intel", integrated: false, mobile: false,
        };
        assert!(os_matches_igcl(&adapter, &json!({"pciVendorId":"0x00008086","pciDeviceId":"0x000056a0","bdf":{"bus":3,"device":0,"function":0}})));
        assert!(!os_matches_igcl(&adapter, &json!({"pciVendorId":"0x00008086","pciDeviceId":"0x000056a0","bdf":{"bus":4,"device":0,"function":0}})));
        assert!(!os_matches_igcl(&adapter, &json!({"pciVendorId":"0x000010de","pciDeviceId":"0x000056a0"})));
    }
    #[test]
    fn legacy_pnp_alias_requires_one_exact_pci_bdf_pair() {
        let first = adapter("Intel Arc B580", 0xe20b, false);
        let mut second = adapter("Intel Arc B580", 0xe20b, false);
        second.bdf.bus = 4;
        let mut rows = map_adapters(&[first, second], |_| None).as_array().unwrap().clone();
        let os = |pnp: &str, bus| crate::backend::os_gpu_inventory::OsAdapter {
            name: "Intel Arc B580".into(), pnp: pnp.into(), vendor_id: 0x8086, device_id: 0xe20b,
            subsys: None, subsys_id: None, subsys_vendor_id: None, bdf: Some((bus, 0, 0)),
            vram_bytes: None, gpu_vendor: "intel", integrated: false, mobile: false,
        };
        add_unique_legacy_aliases(&mut rows, &[os("PCI\\VEN_8086&DEV_E20B&SUBSYS_A", 3), os("PCI\\VEN_8086&DEV_E20B&SUBSYS_B", 4)]);
        assert!(rows[0]["deviceKeys"].as_array().unwrap().iter().any(|key| key == "pnp:PCI\\VEN_8086&DEV_E20B&SUBSYS_A"));
        assert!(rows[0]["deviceKeys"].as_array().unwrap().iter().any(|key| key == "pci:0x8086:0xe20b@0000:03:00.0"));
        assert!(rows[1]["deviceKeys"].as_array().unwrap().iter().any(|key| key == "pnp:PCI\\VEN_8086&DEV_E20B&SUBSYS_B"));

        let mut no_bdf_adapter = adapter("Intel Arc B580", 0xe20b, false);
        no_bdf_adapter.bdf = AdapterBdf { bus: 0, device: 0, function: 0 };
        let mut no_bdf = map_adapters(&[no_bdf_adapter], |_| None).as_array().unwrap().clone();
        add_unique_legacy_aliases(&mut no_bdf, &[os("PCI\\VEN_8086&DEV_E20B&SUBSYS_A", 3)]);
        assert_eq!(no_bdf[0].get("deviceKeys"), None);

        let exact = os("PCI\\VEN_8086&DEV_E20B&SUBSYS_A", 3);
        let duplicate = exact.clone();
        let mut duplicated_os = map_adapters(&[adapter("Intel Arc B580", 0xe20b, false)], |_| None).as_array().unwrap().clone();
        add_unique_legacy_aliases(&mut duplicated_os, &[exact, duplicate]);
        assert_eq!(duplicated_os[0].get("deviceKeys"), None);
    }
    #[test]
    fn the_read_gate_only_denies_a_proven_non_intel_inventory() {
        assert_eq!(read_gate(Some(&[0x8086])), IgclReadGate::Allowed);
        assert_eq!(read_gate(Some(&[0x8086, 0x8086])), IgclReadGate::Allowed);
        assert_eq!(read_gate(Some(&[0x1002, 0x1002])), IgclReadGate::NoIntelAdapter);
        assert_eq!(read_gate(Some(&[0x10de])), IgclReadGate::NoIntelAdapter);
        assert_eq!(read_gate(Some(&[0x8086, 0x1002])), IgclReadGate::PerAdapter);
        // An empty or unavailable enumeration proves nothing: keep the
        // historical Intel path rather than suppressing IGCL on a transient
        // SetupAPI miss.
        assert_eq!(read_gate(Some(&[])), IgclReadGate::Allowed);
        assert_eq!(read_gate(None), IgclReadGate::Allowed);
    }

    #[test]
    fn the_per_device_gate_denies_only_proven_non_intel_rows() {
        let intel = json!({"pciVendorId":"0x00008086","name":"Intel Arc B580"});
        let amd = json!({"pciVendorId":"0x00001002","name":"AMD Radeon RX 9070 XT"});

        // No Intel adapter at all: every ordinal is denied, and the row is
        // still returned so the caller can build the read-only surface.
        let denied = denied_igcl_row_with(7, Some(&[0x1002, 0x1002]), |_| Some(amd.clone()));
        assert_eq!(denied, Some(Some(amd.clone())));
        // Missing row is still a denial (never an IGCL attempt).
        assert_eq!(denied_igcl_row_with(7, Some(&[0x1002]), |_| None), Some(None));

        // A pure Intel machine keeps the exact historical path and never even
        // looks up a merged row.
        let seen = std::cell::Cell::new(false);
        let allowed = denied_igcl_row_with(0, Some(&[0x8086]), |_| {
            seen.set(true);
            Some(intel.clone())
        });
        assert_eq!(allowed, None);
        assert!(!seen.get(), "the Intel path must not pay for a row lookup");

        // Hybrid: the row's own vendor decides.
        assert_eq!(denied_igcl_row_with(0, Some(&[0x8086, 0x1002]), |_| Some(intel.clone())), None);
        assert_eq!(denied_igcl_row_with(1, Some(&[0x8086, 0x1002]), |_| Some(amd.clone())),
            Some(Some(amd)));

        // An unprovable inventory keeps the historical path.
        assert_eq!(denied_igcl_row_with(0, None, |_| Some(intel)), None);
    }

    #[test]
    fn a_non_intel_machine_never_reaches_the_igcl_enumerator() {
        // The seam is the single path from an inventory pass to ctlInit.
        let calls = std::cell::Cell::new(0);
        let rows = igcl_rows_for_inventory(Some(&[0x1002, 0x1002]), || {
            calls.set(calls.get() + 1);
            Some(json!([{"id":0,"name":"Intel Arc B580"}]))
        });
        assert!(rows.is_empty(), "no IGCL row may be surfaced");
        assert_eq!(calls.get(), 0, "IGCL initialization must not be attempted");

        // An Intel machine keeps the exact historical enumeration.
        let rows = igcl_rows_for_inventory(Some(&[0x8086]), || {
            calls.set(calls.get() + 1);
            Some(json!([{"id":0,"name":"Intel Arc B580"}]))
        });
        assert_eq!(rows.len(), 1);
        assert_eq!(calls.get(), 1);

        // An unprovable inventory also keeps the historical path.
        let rows = igcl_rows_for_inventory(None, || {
            calls.set(calls.get() + 1);
            Some(json!([{"id":0,"name":"Intel Arc B580"}]))
        });
        assert_eq!(rows.len(), 1);
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn the_reported_integrated_flag_is_vendor_aware_for_amd_apus() {
        // The Intel building block keeps its exact pins.
        assert!(is_integrated_style("Intel(R) UHD Graphics 770"));
        assert!(!is_integrated_style("Intel(R) Arc(TM) B580 Graphics"));
        assert!(!is_integrated_style("AMD Radeon(TM) Graphics"), "the Intel-only rule is unchanged");
        // The reported flag adds the AMD APU rule.
        assert!(is_integrated_for_vendor("AMD Radeon(TM) Graphics", 0x1002));
        assert!(is_integrated_for_vendor("AMD Radeon 780M Graphics", 0x1002));
        assert!(!is_integrated_for_vendor("AMD Radeon RX 9070 XT", 0x1002));
        assert!(!is_integrated_for_vendor("AMD Radeon RX 9070 XT 16GB GDDR6", 0x1002));
        // Non-AMD vendors are untouched.
        assert!(!is_integrated_for_vendor("AMD Radeon(TM) Graphics", 0x10de));
        assert!(is_integrated_for_vendor("Intel(R) UHD Graphics 770", 0x8086));
    }

    #[test]
    fn an_amd_apu_os_row_reports_integrated_and_a_discrete_radeon_does_not() {
        let apu = crate::backend::os_gpu_inventory::OsAdapter {
            name: "AMD Radeon(TM) Graphics".into(),
            pnp: "PCI\\VEN_1002&DEV_164E&SUBSYS_00000000".into(),
            vendor_id: 0x1002, device_id: 0x164e, subsys: None, subsys_id: None,
            subsys_vendor_id: None, bdf: Some((9, 0, 0)), vram_bytes: None,
            gpu_vendor: "amd", integrated: false, mobile: false,
        };
        let dgpu = crate::backend::os_gpu_inventory::OsAdapter {
            name: "AMD Radeon RX 9070 XT".into(),
            pnp: "PCI\\VEN_1002&DEV_7550&SUBSYS_88111EAE".into(),
            vendor_id: 0x1002, device_id: 0x7550, subsys: Some("88111EAE".into()),
            subsys_id: Some(0x8811), subsys_vendor_id: Some(0x1eae),
            bdf: Some((3, 0, 0)), vram_bytes: None, gpu_vendor: "amd",
            integrated: false, mobile: false,
        };
        assert_eq!(os_row(&apu, 0, None)["integrated"], json!(true));
        assert_eq!(os_row(&dgpu, 1, None)["integrated"], json!(false));
    }

    #[test]
    #[ignore = "live read-only IGCL + SetupAPI inventory"]
    fn live_merged_inventory_when_requested() {
        let devices = list_devices_merged();
        eprintln!("{}", serde_json::to_string_pretty(&devices).unwrap());
        assert!(devices.as_array().is_some_and(|devices| !devices.is_empty()));
    }
    #[test]
    fn canonical_luid_matches_map_adapters_and_rejects_zero_or_invalid_raw_ids() {
        assert_eq!(canonical_luid(Some("0100000000000000")).as_deref(),
            Some("0x00000000:0x00000001"));
        assert_eq!(canonical_luid(Some("0100000000000000")),
            canonical_luid(Some("0100000000000000")),
            "equivalent raw pDeviceID hex reaches one comparable canonical spelling");
        assert_eq!(canonical_luid(Some("0000000000000000")), None,
            "a zero raw pDeviceID is unavailable, never a comparable string");
        assert_eq!(canonical_luid(Some("")), None);
        assert_eq!(canonical_luid(Some("0100")), None);
        assert_eq!(canonical_luid(Some("zzzzzzzzzzzzzzzz")), None);
        assert_eq!(canonical_luid(None), None);

        let mut adapter = adapter("Intel(R) Arc(TM) A770 Graphics", 0x56a0, false);
        adapter.luid = Some("0000000000000000".into());
        let zero = map_adapters(&[adapter.clone()], |_| None);
        assert_eq!(zero[0]["luid"], Value::Null, "zero LUID is unavailable in the inventory too");
        adapter.luid = Some("0100000000000000".into());
        let canonical = map_adapters(&[adapter], |_| None);
        assert_eq!(canonical[0]["luid"], json!("0x00000000:0x00000001"));
    }
    #[test]
    fn maps_and_sorts_discrete_before_integrated() {
        let adapters = vec![adapter("Intel(R) UHD Graphics 770", 0x4680, true), adapter("Intel(R) Arc(TM) A770 Graphics", 0x56a0, false)];
        let devices = map_adapters(&adapters, |adapter| if adapter.pci_device_id == 0x56a0 { Some(16 * 1024 * 1024 * 1024) } else { None });
        let devices = devices.as_array().unwrap();
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0]["id"], json!(0));
        assert_eq!(devices[0]["name"], json!("Intel(R) Arc(TM) A770 Graphics 16GB GDDR6"));
        assert_eq!(devices[0]["integrated"], json!(false));
        assert_eq!(devices[0]["memType"], json!("GDDR6"));
        assert_eq!(devices[0]["deviceKey"], json!("pci:0x00008086:0x000056a0@3:0.0"));
        assert_eq!(devices[0]["luid"], json!("0x00000000:0x00000001"));
        assert_eq!(devices[1]["id"], json!(1));
        assert_eq!(devices[1]["integrated"], json!(true));
        assert_eq!(devices[1]["memType"], Value::Null);
    }
    #[test]
    fn zeroed_bdf_and_subsystem_ids_preserve_the_unknown_shape() {
        let mut adapter = adapter("Intel(R) Arc(TM) A770 Graphics", 0x56a0, false);
        adapter.bdf = AdapterBdf { bus: 0, device: 0, function: 0 };
        let devices = map_adapters(&[adapter], |_| None);
        assert_eq!(devices[0]["deviceKey"], json!("pci:0x00008086:0x000056a0@-1:-1.-1"));
        assert_eq!(devices[0]["pciSubsysVendorId"], Value::Null);
        assert_eq!(devices[0]["pciSubsysId"], Value::Null);
    }
    // --- B390 (Panther Lake iGPU) locate / merge fixtures (REQ-G1..G4) ---

    fn store_fixture_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("arcpower-b390-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn make_store_package(root: &Path, folder: &str, inf_name: &str, version: Option<&str>) -> PathBuf {
        let dir = root.join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        let dll = dir.join("IntelControlLib.dll");
        std::fs::write(&dll, b"fixture").unwrap();
        if let Some(version) = version {
            std::fs::write(dir.join(inf_name), format!("[Version]\nDriverVer=01/02/2024,{version}\n")).unwrap();
        }
        dll
    }

    fn b390_adapter(device_id: u32) -> AdapterInfo {
        let mut adapter = adapter("Intel(R) Arc(TM) B390 Graphics", device_id, true);
        adapter.bdf = AdapterBdf { bus: 0, device: 2, function: 0 };
        adapter
    }

    fn os_adapter(name: &str, vendor_id: u16, device_id: u16, bdf: Option<(u32, u32, u32)>, vendor: &'static str) -> crate::backend::os_gpu_inventory::OsAdapter {
        crate::backend::os_gpu_inventory::OsAdapter {
            name: name.into(),
            pnp: format!("PCI\\VEN_{vendor_id:04X}&DEV_{device_id:04X}"),
            vendor_id, device_id, subsys: None, subsys_id: None, subsys_vendor_id: None,
            bdf, vram_bytes: None, gpu_vendor: vendor.into(), integrated: false, mobile: false,
        }
    }

    #[test]
    fn driver_store_scan_accepts_iigd_dch_prefix_for_b390() {
        // Acceptance: injected DriverStore root with the non-"_d" package
        // (Panther Lake iGPU installs) locates its IntelControlLib.dll.
        let root = store_fixture_root("plain");
        let expected = make_store_package(&root, "iigd_dch.inf_amd64_fixture", "iigd_dch.inf", Some("32.0.101.9999"));
        assert_eq!(driver_store_dll_in(&root, None), Some(expected));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn driver_store_scan_still_locates_b580_iigd_dch_d_prefix() {
        let root = store_fixture_root("dchd");
        let expected = make_store_package(&root, "iigd_dch_d.inf_amd64_fixture", "iigd_dch_d.inf", Some("32.0.101.6078"));
        assert_eq!(driver_store_dll_in(&root, None), Some(expected));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn active_version_matched_package_beats_newer_stale_folder() {
        // Acceptance: both prefixes present; the version-matched package was
        // written first (older mtime) and must still win over the stale one.
        let root = store_fixture_root("version");
        let matched = make_store_package(&root, "iigd_dch_d.inf_amd64_matched", "iigd_dch_d.inf", Some("32.0.101.9999"));
        let _stale = make_store_package(&root, "iigd_dch.inf_amd64_stale", "iigd_dch.inf", Some("32.0.101.1111"));
        assert_eq!(driver_store_dll_in(&root, Some("32.0.101.9999")), Some(matched));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn locate_prefers_exact_active_package_then_store_then_bundled() {
        let root = store_fixture_root("order");
        let store_dll = make_store_package(&root, "iigd_dch.inf_amd64_fixture", "iigd_dch.inf", Some("32.0.101.9999"));
        let bundled_dir = store_fixture_root("bundled");
        let bundled = bundled_dir.join("IntelControlLib.dll");
        std::fs::write(&bundled, b"bundled").unwrap();
        let active_dir = store_fixture_root("active");
        let active_dll = active_dir.join("IntelControlLib.dll");
        std::fs::write(&active_dll, b"active").unwrap();

        // (1) Exact active package wins over store and bundled.
        let active = ActivePackage { dll: Some(active_dll.clone()), version: Some("32.0.101.9999".into()), inf_basename: Some("oem42.inf".into()) };
        assert_eq!(locate_dll_with(None, &active, &root, &[bundled.clone()]), Some(active_dll.clone()));

        // (2) Without an exact package (partial/unavailable discovery fails
        // closed with no dll), the version-matched store package beats bundled.
        let partial = ActivePackage { dll: None, version: Some("32.0.101.9999".into()), inf_basename: None };
        assert_eq!(locate_dll_with(None, &partial, &root, &[bundled.clone()]), Some(store_dll));

        // (3) Bundled 2023 DLL is the last resort only.
        let empty_root = store_fixture_root("empty");
        let none_active = ActivePackage::default();
        assert_eq!(locate_dll_with(None, &none_active, &empty_root, &[bundled.clone()]), Some(bundled));

        for dir in [&root, &bundled_dir, &active_dir, &empty_root] { let _ = std::fs::remove_dir_all(dir); }
    }

    #[test]
    fn fake_b390_igcl_row_is_non_synthetic_and_os_duplicate_is_suppressed() {
        let igcl_rows = map_adapters(&[b390_adapter(0xb080)], |_| None).as_array().unwrap().clone();
        assert_eq!(igcl_rows[0]["pciDeviceId"], json!("0x0000b080"));
        assert_eq!(igcl_rows[0].get("synthetic"), None, "IGCL rows are never synthetic");
        assert_eq!(igcl_rows[0]["bdf"], json!({"bus":0,"device":2,"function":0}));
        let os = os_adapter("Intel(R) Arc(TM) B390 Graphics", 0x8086, 0xb080, Some((0, 2, 0)), "intel");
        assert!(os_matches_igcl(&os, &igcl_rows[0]));
        let merged = merge_os_rows(igcl_rows, vec![os], &[]);
        assert_eq!(merged.len(), 1, "the OS duplicate must not add a second row: {merged:?}");
        assert_eq!(merged[0].get("synthetic"), None);
    }

    #[test]
    fn nvidia_only_stays_synthetic_and_hybrid_keeps_both_rows() {
        let nvidia = os_adapter("NVIDIA GeForce RTX 4070", 0x10de, 0x2684, Some((1, 0, 0)), "nvidia");
        let merged = merge_os_rows(Vec::new(), vec![nvidia.clone()], &[]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0]["synthetic"], json!(true));
        assert_eq!(merged[0]["backendKind"], json!("os"));

        let igcl_rows = map_adapters(&[b390_adapter(0xb080)], |_| None).as_array().unwrap().clone();
        let duplicate = os_adapter("Intel(R) Arc(TM) B390 Graphics", 0x8086, 0xb080, Some((0, 2, 0)), "intel");
        let merged = merge_os_rows(igcl_rows, vec![duplicate, nvidia], &[]);
        assert_eq!(merged.len(), 2, "hybrid keeps the Intel IGCL row and the NVIDIA OS row: {merged:?}");
        let intel = merged.iter().find(|row| row["pciDeviceId"] == json!("0x0000b080")).unwrap();
        assert_eq!(intel.get("synthetic"), None, "hybrid Intel iGPU stays non-synthetic");
        let nvidia_row = merged.iter().find(|row| row["pciVendorId"] == json!("0x000010de")).unwrap();
        assert_eq!(nvidia_row["synthetic"], json!(true));
    }

    #[test]
    fn b390_family_pci_ids_map_with_their_real_device_ids() {
        for device_id in [0xb080u32, 0xb081, 0xb082, 0xb084, 0xb090] {
            let rows = map_adapters(&[b390_adapter(device_id)], |_| None);
            assert_eq!(rows[0]["pciVendorId"], json!("0x00008086"), "{device_id:#x}");
            assert_eq!(rows[0]["pciDeviceId"], json!(format!("0x{device_id:08x}")), "{device_id:#x}");
            assert_eq!(rows[0]["integrated"], json!(true), "{device_id:#x}");
        }
    }

    #[test]
    fn locate_failure_codes_are_distinct() {
        assert_eq!(DLL_NOT_FOUND_CODE, "dll-not-found");
        assert_eq!(ENUMERATE_EMPTY_CODE, "enumerate-empty");
        assert_eq!(enumerate_failure_code(Some(0x4000_0009)), "enumerate-error:0x40000009");
        assert_eq!(enumerate_failure_code(Some(0x4000_000a)), "enumerate-error:0x4000000a");
        assert_eq!(enumerate_failure_code(None), "enumerate-error:unknown");
        let codes = [DLL_NOT_FOUND_CODE, ENUMERATE_EMPTY_CODE, &enumerate_failure_code(Some(0x4000_0009))[..]];
        let unique: HashSet<&str> = codes.iter().copied().collect();
        assert_eq!(unique.len(), 3, "dll-not-found / enumerate-error / enumerate-empty must stay distinct");
    }

    #[cfg(windows)]
    #[test]
    fn inf_basename_logging_never_carries_a_full_path() {
        let dll = Path::new(r"C:\Users\someone\secret\iigd_dch.inf_amd64_fixture\IntelControlLib.dll");
        let basename = inf_basename_for_dll(dll).unwrap();
        assert_eq!(basename, "iigd_dch.inf_amd64_fixture");
        assert!(!basename.contains('\\') && !basename.contains("someone"), "{basename}");
    }

    #[test]
    #[ignore = "live read-only IGCL enumeration; requires the trusted IntelControlLib.dll"]
    fn live_enumeration_when_requested() {
        let path = locate_dll().expect("IGCL DLL not found");
        let devices = list_devices(&path).expect("IGCL enumeration failed");
        eprintln!("{}", serde_json::to_string_pretty(&devices).unwrap());
    }
}
