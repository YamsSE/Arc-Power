//! Read-only native system inventory for `sysinfo:get`.
//!
//! The renderer degrades every unknown field to '-' (see `pure/sysinfo.ts`),
//! so a capability we cannot prove natively is reported as null rather than
//! guessed. No driver state is written here.

use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use super::{gpu_devices, memory, native_store::NativeStore, os_gpu_inventory, windows_display_modes};

static WMI_SNAPSHOT: OnceLock<Mutex<WmiCache>> = OnceLock::new();
const WMI_TIMEOUT: Duration = Duration::from_secs(10);
const WMI_MAX_OUTPUT_BYTES: usize = 1024 * 1024;
const WMI_RETRY_AFTER: Duration = Duration::from_secs(30);

#[derive(Default)]
struct WmiCache {
    value: Option<Value>,
    last_attempt: Option<Instant>,
}
static D3D12_EVIDENCE: OnceLock<Mutex<D3d12Evidence>> = OnceLock::new();
const D3D12_HELPER_NAME: &str = "ArcPower.D3D12UploadHeapQuery.exe";
const D3D12_MAX_TARGETS: usize = 16;
const D3D12_MAX_OUTPUT_BYTES: usize = 4096;
const D3D12_TIMEOUT: Duration = Duration::from_millis(4000);

#[derive(Default)]
struct D3d12Evidence {
    started: bool,
    positive_keys: HashSet<String>,
}

#[derive(Clone)]
struct D3d12Target {
    bdf: String,
    vendor_id: u16,
    device_id: u16,
}

impl D3d12Target {
    fn key(&self) -> String {
        format!("{}|{}|{}", self.bdf, self.vendor_id, self.device_id)
    }

    fn input_line(&self) -> String {
        format!("{},{:04x},{:04x}\n", self.bdf, self.vendor_id, self.device_id)
    }
}

/// One cached read-only CIM collection per process, mirroring Electron's
/// `sysinfo.js`. PowerShell is a Windows component, not an app dependency.
fn wmi_snapshot() -> Option<Value> {
    let cache = WMI_SNAPSHOT.get_or_init(|| Mutex::new(WmiCache::default()));
    let mut cache = cache.lock().ok()?;
    if let Some(value) = &cache.value { return Some(value.clone()); }
    // A failed/hung query must not poison the process forever. Retry only after
    // a quiet window so repeated sysinfo reads cannot spawn PowerShell storms.
    if cache.last_attempt.is_some_and(|last| last.elapsed() < WMI_RETRY_AFTER) { return None; }
    cache.last_attempt = Some(Instant::now());
    let script = concat!(
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8;",
        "$ErrorActionPreference='SilentlyContinue';",
        "$cpu=Get-CimInstance Win32_Processor -OperationTimeoutSec 5|Select-Object -First 1 Name,NumberOfCores,NumberOfLogicalProcessors,MaxClockSpeed;",
        "$mem=Get-CimInstance Win32_PhysicalMemory -OperationTimeoutSec 5|Select-Object -First 1 Manufacturer,ConfiguredClockSpeed,SMBIOSMemoryType;",
        "$bb=Get-CimInstance Win32_BaseBoard -OperationTimeoutSec 5|Select-Object -First 1 Manufacturer,Product;",
        "$controllers=@(Get-CimInstance Win32_VideoController -OperationTimeoutSec 5|Select-Object DeviceID,PNPDeviceID);",
        "$ranges=@(Get-CimInstance Win32_DeviceMemoryAddress -OperationTimeoutSec 5|ForEach-Object{[pscustomobject]@{S=[string]$_.StartingAddress;E=[string]$_.EndingAddress}});",
        "$alloc=@(Get-CimInstance Win32_AllocatedResource -OperationTimeoutSec 5|ForEach-Object{[pscustomobject]@{D=[string]$_.Dependent;A=[string]$_.Antecedent}});",
        "[pscustomobject]@{cpu=$cpu;physicalMemory=$mem;baseboard=$bb;controllers=$controllers;ranges=$ranges;allocations=$alloc}|ConvertTo-Json -Depth 4 -Compress",
    );
    let output = run_wmi_script(script)?;
    let parsed: Value = serde_json::from_slice(&output).ok()?;
    // Keep only the exact CIM identities and the two sides of each
    // allocation association needed for per-controller ReBAR fallback.
    let controllers = parsed.get("controllers").cloned().unwrap_or_else(|| json!([]));
    let allocations: Vec<Value> = parsed.get("allocations").and_then(Value::as_array)
        .map(|items| items.iter().map(|item| json!({
            "dependent": item.get("D").cloned().unwrap_or(Value::Null),
            "antecedent": item.get("A").cloned().unwrap_or(Value::Null),
        })).collect())
        .unwrap_or_default();
    let ranges = parsed.get("ranges").cloned().unwrap_or_else(|| json!([]));
    let value = json!({
        "cpu": parsed.get("cpu").cloned().unwrap_or(Value::Null),
        "physicalMemory": parsed.get("physicalMemory").cloned().unwrap_or(Value::Null),
        "baseboard": parsed.get("baseboard").cloned().unwrap_or(Value::Null),
        "controllers": controllers,
        "allocations": allocations,
        "ranges": ranges,
    });
    cache.value = Some(value.clone());
    Some(value)
}

/// Run PowerShell with a hard deadline. A wedged CIM provider must not hold the
/// renderer's boot path open indefinitely; the child is killed on timeout.
fn run_wmi_script(script: &str) -> Option<Vec<u8>> {
    let mut command = std::process::Command::new(
        "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe");
    command.args(["-NoProfile", "-NonInteractive", "-Command", script])
        .stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)] {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command.spawn().ok()?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    let reader = match std::thread::Builder::new().name("arc-power-wmi-output".into()).spawn(move || {
        let mut output = Vec::new();
        let mut bounded = stdout.take(WMI_MAX_OUTPUT_BYTES as u64 + 1);
        bounded.read_to_end(&mut output).ok().map(|_| output)
    }) {
        Ok(reader) => reader,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
    };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let output = reader.join().ok().flatten()?;
                return (status.success() && output.len() <= WMI_MAX_OUTPUT_BYTES).then_some(output);
            }
            Ok(None) if started.elapsed() < WMI_TIMEOUT => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    }
}

fn cim_reference_field(value: &str, class_name: &str, field_name: &str) -> Option<String> {
    let lower = value.to_ascii_lowercase();
    let class = class_name.to_ascii_lowercase();
    let class_start = lower.find(&class)?;
    let tail_start = class_start.checked_add(class_name.len())?;
    let tail = &value[tail_start..];
    let lower_tail = tail.to_ascii_lowercase();
    let field = field_name.to_ascii_lowercase();
    let mut search_from = 0usize;
    let field_start = loop {
        let found = lower_tail[search_from..].find(&field)? + search_from;
        let before_ok = found == 0 || !lower_tail.as_bytes()[found - 1].is_ascii_alphanumeric()
            && lower_tail.as_bytes()[found - 1] != b'_';
        let after = found.checked_add(field.len())?;
        let after_ok = after == lower_tail.len() || !lower_tail.as_bytes()[after].is_ascii_alphanumeric()
            && lower_tail.as_bytes()[after] != b'_';
        if before_ok && after_ok { break found; }
        search_from = after;
    };
    let mut rhs = &tail[field_start + field_name.len()..];
    rhs = rhs.trim_start();
    rhs = rhs.strip_prefix('=')?.trim_start();
    if let Some(quote) = rhs.chars().next().filter(|ch| *ch == '"' || *ch == '\'') {
        rhs = &rhs[quote.len_utf8()..];
        let end = rhs.find(quote)?;
        Some(rhs[..end].replace("\\\\", "\\"))
    } else {
        let end = rhs.find(|ch: char| ch == ',' || ch == ')' || ch.is_whitespace()).unwrap_or(rhs.len());
        Some(rhs[..end].replace("\\\\", "\\"))
    }
}

fn text_eq_ci(left: Option<&str>, right: &str) -> bool {
    left.is_some_and(|value| value.trim().eq_ignore_ascii_case(right.trim()))
}

fn parse_address(value: Option<&Value>) -> Option<u64> {
    let text = value?.as_str()?.trim();
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        text.parse().ok()
    }
}

/// A functioning Resizable BAR maps the card's VRAM into one PCI memory BAR.
/// A legacy (non-resizable) BAR tops out at 256 MiB, while every shipping
/// ReBAR-capable part (8/12/16 GiB) exposes a multi-GiB window, so 2 GiB
/// separates the two with a wide margin. A fixed threshold is used instead of
/// `VRAM / 2` because the VRAM Windows reports is routinely wrong (AdapterRAM
/// is 32-bit and saturates, the registry value can be missing), and a wrong
/// VRAM must never move the line under a real ReBAR window.
const REBAR_LARGE_BAR_THRESHOLD_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// The legacy (non-resizable) BAR ceiling, used as the WMI plausibility floor.
///
/// WMI's fallback joins two CIM classes by string identity. A live B580 with
/// ReBAR genuinely on reported `20971520` (20 MiB) while ConfigMgr reported
/// the real 16 GiB window, so a joined range below 256 MiB is far more likely
/// a legacy subrange or a mis-join than a real window. Such a value is treated
/// as *no observation at all*, never as a small-BAR sighting.
const REBAR_WMI_IMPLAUSIBLE_BAR_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RebarSource { ConfigManager, Wmi, D3d12, Driver }

impl RebarSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::ConfigManager => "configmgr",
            Self::Wmi => "wmi",
            Self::D3d12 => "d3d12",
            Self::Driver => "igcl",
        }
    }
}

/// Every BAR observation the caller managed to make for one exact adapter.
/// `None` means "not observed"; it never means "observed as zero". The WMI
/// value is the raw joined range; `resolve_rebar` applies the plausibility
/// floor, so callers must not pre-filter it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RebarObservations {
    config_manager_bar_bytes: Option<u64>,
    wmi_bar_bytes: Option<u64>,
    d3d12_positive: bool,
    driver_enabled: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RebarDecision {
    active: Option<bool>,
    source: Option<RebarSource>,
}

/// Resolve the three-state verdict.
///
/// "on" needs one positive observation: a trustworthy multi-GiB BAR, or the
/// D3D12 full-VRAM probe.
///
/// "off" needs strong agreement, because a false "off" on a working card is
/// the worst outcome. ConfigMgr's allocated log config *is* the OS resource
/// map, so a completed read whose largest range is small proves the large
/// window is absent. WMI is only a string join, so a plausible small WMI range
/// becomes "off" only when the driver independently reports supported=1,
/// enabled=0 and the D3D12 probe did not see full VRAM. WMI small alone, an
/// implausible WMI range, or a range the driver says is enabled, is a
/// conflict, and a conflict stays unknown.
///
/// The IGCL flag is corroboration only: a `true` is positive evidence when
/// nothing contradicts it, and a `false` is never proof of off on its own.
fn resolve_rebar(observations: RebarObservations) -> RebarDecision {
    let config_manager = observations.config_manager_bar_bytes.filter(|bytes| *bytes > 0);
    // Below the legacy BAR ceiling the joined range is not a BAR observation.
    let wmi = observations.wmi_bar_bytes
        .filter(|bytes| *bytes >= REBAR_WMI_IMPLAUSIBLE_BAR_BYTES);

    let mut largest: Option<(RebarSource, u64)> = None;
    for (source, bytes) in [
        (RebarSource::ConfigManager, config_manager),
        (RebarSource::Wmi, wmi),
    ] {
        let Some(bytes) = bytes.filter(|bytes| *bytes >= REBAR_LARGE_BAR_THRESHOLD_BYTES) else {
            continue;
        };
        if largest.map_or(true, |(_, best)| bytes > best) { largest = Some((source, bytes)); }
    }
    if let Some((source, _)) = largest {
        return RebarDecision { active: Some(true), source: Some(source) };
    }
    // DirectX's CPU-visible full VRAM is positive-only evidence: it cannot
    // explain a small assigned BAR, and it outranks the driver flag.
    if observations.d3d12_positive {
        return RebarDecision { active: Some(true), source: Some(RebarSource::D3d12) };
    }
    if config_manager.is_some_and(|bytes| bytes < REBAR_LARGE_BAR_THRESHOLD_BYTES) {
        return RebarDecision { active: Some(false), source: Some(RebarSource::ConfigManager) };
    }
    if wmi.is_some_and(|bytes| bytes < REBAR_LARGE_BAR_THRESHOLD_BYTES) {
        return if observations.driver_enabled == Some(false) {
            RebarDecision { active: Some(false), source: Some(RebarSource::Wmi) }
        } else {
            // WMI alone must never say "off", and a driver that reports
            // enabled (or cannot be read) disagrees with the weak range.
            RebarDecision { active: None, source: None }
        };
    }
    if observations.driver_enabled == Some(true) {
        return RebarDecision { active: Some(true), source: Some(RebarSource::Driver) };
    }
    RebarDecision { active: None, source: None }
}

/// An integrated GPU has no dedicated ReBAR aperture (it renders from system
/// memory), so a small assigned memory range there is not evidence of "off".
/// Keep it unknown unless something positive was observed.
fn integrated_bar_caveat(integrated: bool, decision: RebarDecision) -> RebarDecision {
    if integrated && decision.active == Some(false) {
        RebarDecision { active: None, source: None }
    } else {
        decision
    }
}

/// The largest BAR the caller should believe: implausible WMI joins are
/// excluded, exactly like the verdict. The raw WMI value still reaches the
/// diagnostic line through `AdapterBarEvidence::wmi`.
fn observed_bar_bytes(observations: RebarObservations) -> Option<u64> {
    observations.config_manager_bar_bytes.filter(|bytes| *bytes > 0)
        .into_iter()
        .chain(observations.wmi_bar_bytes.filter(|bytes| *bytes >= REBAR_WMI_IMPLAUSIBLE_BAR_BYTES))
        .max()
}

/// A duplicated or empty PNP identity cannot be attributed to one physical
/// adapter, so its BAR must stay unknown instead of borrowing a neighbour's.
fn may_read_bar_evidence(pnp: &str, duplicate_identity: bool) -> bool {
    !duplicate_identity && !pnp.trim().is_empty()
}

/// Match Electron's exact CIM association fallback: resolve an allocation to
/// one Win32_VideoController (or PnPEntity) by its full identity, then join
/// that allocation's memory-address range. The largest joined range is
/// returned; an absent, duplicated, or unjoined identity returns `None`
/// (unknown) rather than another adapter's size.
fn wmi_max_bar_bytes(snapshot: &Value, pnp_device_id: &str) -> Option<u64> {
    let controllers = snapshot.get("controllers")?.as_array()?;
    let mut matching_controllers = controllers.iter().filter(|controller| {
        text_eq_ci(controller.get("PNPDeviceID").and_then(Value::as_str), pnp_device_id)
    });
    let controller = matching_controllers.next()?;
    if matching_controllers.next().is_some() { return None; }
    let controller_id = controller.get("DeviceID").and_then(Value::as_str)?;
    let allocations = snapshot.get("allocations")?.as_array()?;
    let ranges = snapshot.get("ranges")?.as_array()?;
    let mut max_bytes = 0u64;

    for allocation in allocations {
        let Some(dependent) = allocation.get("dependent").and_then(Value::as_str) else { continue; };
        let dependent_controller = cim_reference_field(dependent, "Win32_VideoController", "DeviceID");
        let dependent_pnp = dependent_controller.is_none()
            .then(|| cim_reference_field(dependent, "Win32_PnPEntity", "DeviceID"))
            .flatten();
        let matches_controller = dependent_controller.as_deref()
            .is_some_and(|value| value.eq_ignore_ascii_case(controller_id))
            || dependent_pnp.as_deref().is_some_and(|value| value.eq_ignore_ascii_case(pnp_device_id));
        if !matches_controller { continue; }

        let Some(antecedent) = allocation.get("antecedent").and_then(Value::as_str) else { continue; };
        let Some(start_text) = cim_reference_field(antecedent, "Win32_DeviceMemoryAddress", "StartingAddress") else {
            continue;
        };
        let Some(start) = start_text.parse::<u64>().ok() else { continue; };
        let Some(range) = ranges.iter().find(|range| {
            range.get("S").and_then(Value::as_str).is_some_and(|value| value == start_text)
        }) else { continue; };
        let Some(end) = parse_address(range.get("E")) else { continue; };
        let Some(size) = end.checked_sub(start).and_then(|bytes| bytes.checked_add(1)) else { continue; };
        max_bytes = max_bytes.max(size);
    }

    (max_bytes > 0).then_some(max_bytes)
}

/// `MEM_DES` and `MEM_LARGE_DES` from cfgmgr32.h share one 32-byte header:
/// Count, Type (range record size), allocation base/end, flags, reserved.
/// ConfigMgr returns this header from `CM_Get_Res_Des_Data` for a memory
/// resource descriptor; the allocated range is already resolved there, so the
/// walker never reconstructs BAR syntax from the range list.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AllocatedMemoryHeader {
    count: u32,
    _range_size: u32,
    base: u64,
    end: u64,
    _flags: u32,
    _reserved: u32,
}
const ALLOCATED_MEMORY_HEADER_BYTES: usize = 32;
const _: () = assert!(std::mem::size_of::<AllocatedMemoryHeader>() == ALLOCATED_MEMORY_HEADER_BYTES);

impl AllocatedMemoryHeader {
    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < ALLOCATED_MEMORY_HEADER_BYTES { return None; }
        // CM_Get_Res_Des_Data fills a byte buffer; the header is not aligned
        // by contract, so read it unaligned.
        let header = unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<Self>()) };
        (header.count <= 64 && header.base > 0 && header.end >= header.base).then_some(header)
    }

    fn range_bytes(self) -> Option<u64> {
        self.end.checked_sub(self.base)?.checked_add(1)
    }
}

/// The largest allocated memory range assigned to this exact device instance.
///
/// ConfigMgr's allocated log config is the OS resource map itself, available
/// unelevated, and needs no child process. It is the primary BAR source; WMI
/// is only the fallback when the device node or its log config cannot be
/// opened.
#[cfg(windows)]
#[cfg_attr(test, allow(dead_code))] // test builds never reach a live CM probe
fn config_manager_max_bar_bytes(instance_id: &str) -> Option<u64> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Free_Log_Conf_Handle, CM_Free_Res_Des_Handle, CM_Get_First_Log_Conf,
        CM_Get_Next_Res_Des, CM_Get_Res_Des_Data, CM_Get_Res_Des_Data_Size,
        CM_Locate_DevNodeW, ALLOC_LOG_CONF, CM_LOCATE_DEVNODE_NORMAL, CR_SUCCESS,
        ResType_All, ResType_Mem, ResType_MemLarge,
    };

    const MAX_DESCRIPTORS: usize = 64;
    let instance_id: Vec<u16> = instance_id.encode_utf16().chain(std::iter::once(0)).collect();
    let mut devinst = 0u32;
    if unsafe { CM_Locate_DevNodeW(&mut devinst, instance_id.as_ptr(), CM_LOCATE_DEVNODE_NORMAL) } != CR_SUCCESS {
        return None;
    }
    let mut log_conf = 0usize;
    if unsafe { CM_Get_First_Log_Conf(&mut log_conf, devinst, ALLOC_LOG_CONF) } != CR_SUCCESS {
        return None;
    }
    let mut max_bytes = 0u64;
    let mut descriptors: Vec<usize> = Vec::new();
    let mut previous = log_conf;
    for _ in 0..MAX_DESCRIPTORS {
        let mut descriptor = 0usize;
        let mut resource_id = ResType_All;
        let status = unsafe {
            CM_Get_Next_Res_Des(&mut descriptor, previous, ResType_All, &mut resource_id, 0)
        };
        if status != CR_SUCCESS || descriptor == 0 { break; }
        descriptors.push(descriptor);
        previous = descriptor;
        if resource_id != ResType_Mem && resource_id != ResType_MemLarge { continue; }
        let mut size = 0u32;
        if unsafe { CM_Get_Res_Des_Data_Size(&mut size, descriptor, 0) } != CR_SUCCESS
            || size < ALLOCATED_MEMORY_HEADER_BYTES as u32 || size > 4096 { continue; }
        let mut buffer = vec![0u8; size as usize];
        if unsafe { CM_Get_Res_Des_Data(descriptor, buffer.as_mut_ptr().cast(), size, 0) } != CR_SUCCESS {
            continue;
        }
        if let Some(bytes) = AllocatedMemoryHeader::decode(&buffer)
            .and_then(AllocatedMemoryHeader::range_bytes)
        {
            max_bytes = max_bytes.max(bytes);
        }
    }
    for descriptor in descriptors { unsafe { CM_Free_Res_Des_Handle(descriptor); } }
    unsafe { CM_Free_Log_Conf_Handle(log_conf); }
    (max_bytes > 0).then_some(max_bytes)
}

#[cfg(not(windows))]
fn config_manager_max_bar_bytes(_instance_id: &str) -> Option<u64> { None }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AdapterBarEvidence {
    config_manager: Option<u64>,
    wmi: Option<u64>,
}

fn adapter_bar_evidence(pnp: &str, duplicate_identity: bool, wmi: Option<&Value>) -> AdapterBarEvidence {
    if !may_read_bar_evidence(pnp, duplicate_identity) {
        return AdapterBarEvidence::default();
    }
    AdapterBarEvidence {
        // Tests must never reach a live ConfigMgr/sysinfo probe; the pure
        // readers above are exercised instead.
        #[cfg(not(test))]
        config_manager: config_manager_max_bar_bytes(pnp),
        #[cfg(test)]
        config_manager: None,
        wmi: wmi.and_then(|value| wmi_max_bar_bytes(value, pnp)),
    }
}

fn parse_hex_id(value: Option<&Value>) -> Option<u16> {
    let text = value?.as_str()?.trim();
    let digits = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")).unwrap_or(text);
    if digits.is_empty() || digits.len() > 8 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(digits, 16).ok().filter(|value| *value <= u16::MAX as u32).map(|value| value as u16)
}

fn format_d3d12_bdf(domain: u64, bus: u64, device: u64, function: u64) -> Option<String> {
    if domain > 0xffff || bus > 0xff || device > 0x1f || function > 7
        || (domain, bus, device, function) == (0, 0, 0, 0)
    { return None; }
    Some(format!("{domain:04x}:{bus:02x}:{device:02x}.{function:x}"))
}

fn parse_d3d12_bdf(value: &str) -> Option<String> {
    let value = value.trim();
    let (domain_text, rest) = value.split_once(':')?;
    let (bus_text, rest) = rest.split_once(':')?;
    let (device_text, function_text) = rest.split_once('.')?;
    if domain_text.is_empty() || domain_text.len() > 4 || bus_text.is_empty() || bus_text.len() > 2
        || device_text.is_empty() || device_text.len() > 2 || function_text.len() != 1
        || function_text.contains(':') || function_text.contains('.')
    { return None; }
    let parse = |text: &str| u64::from_str_radix(text, 16).ok();
    format_d3d12_bdf(parse(domain_text)?, parse(bus_text)?, parse(device_text)?, parse(function_text)?)
}

fn d3d12_target_from_row(row: &Value) -> Option<D3d12Target> {
    if row.get("synthetic").and_then(Value::as_bool) == Some(true)
        || row.get("backendKind").and_then(Value::as_str) == Some("os")
    { return None; }
    let bdf = &row["bdf"];
    let domain = bdf.get("domain").or_else(|| bdf.get("segment")).and_then(Value::as_u64).unwrap_or(0);
    Some(D3d12Target {
        bdf: format_d3d12_bdf(
            domain,
            bdf.get("bus")?.as_u64()?,
            bdf.get("device")?.as_u64()?,
            bdf.get("function").or_else(|| bdf.get("func")).and_then(Value::as_u64).unwrap_or(0),
        )?,
        vendor_id: parse_hex_id(row.get("pciVendorId"))?,
        device_id: parse_hex_id(row.get("pciDeviceId"))?,
    })
}

fn d3d12_target_for_os_adapter(adapter: &os_gpu_inventory::OsAdapter) -> Option<D3d12Target> {
    let (bus, device, function) = adapter.bdf?;
    Some(D3d12Target {
        bdf: format_d3d12_bdf(0, bus as u64, device as u64, function as u64)?,
        vendor_id: adapter.vendor_id,
        device_id: adapter.device_id,
    })
}

fn d3d12_targets(rows: &[Value], adapters: &[os_gpu_inventory::OsAdapter]) -> Vec<D3d12Target> {
    let raw_rows: Vec<&Value> = rows.iter().filter(|row| {
        row.get("synthetic").and_then(Value::as_bool) != Some(true)
            && row.get("backendKind").and_then(Value::as_str) != Some("os")
    }).collect();
    if raw_rows.len() > D3D12_MAX_TARGETS || adapters.len() > D3D12_MAX_TARGETS {
        return Vec::new();
    }

    // Reject duplicates within either inventory and conflicts between them.
    // The same adapter observed once in each inventory is not a duplicate.
    let mut by_bdf: HashMap<String, (Option<D3d12Target>, bool, bool)> = HashMap::new();
    for (target, os_source) in raw_rows.into_iter().filter_map(d3d12_target_from_row)
        .map(|target| (target, false))
        .chain(adapters.iter().filter_map(d3d12_target_for_os_adapter).map(|target| (target, true)))
    {
        let entry = by_bdf.entry(target.bdf.clone()).or_insert_with(|| (Some(target.clone()), false, false));
        if (os_source && entry.2) || (!os_source && entry.1)
            || entry.0.as_ref().is_some_and(|existing| existing.key() != target.key())
        {
            entry.0 = None;
        }
        if os_source { entry.2 = true; } else { entry.1 = true; }
    }
    let targets: Vec<_> = by_bdf.into_values().filter_map(|(target, _, _)| target).collect();
    if targets.len() > D3D12_MAX_TARGETS { Vec::new() } else { targets }
}

fn claim_d3d12_targets(
    evidence: &mut D3d12Evidence,
    rows: &[Value],
    adapters: &[os_gpu_inventory::OsAdapter],
) -> Vec<D3d12Target> {
    if evidence.started { return Vec::new(); }
    let targets = d3d12_targets(rows, adapters);
    if !targets.is_empty() { evidence.started = true; }
    targets
}

fn d3d12_helper_path() -> Option<PathBuf> {
    if !cfg!(debug_assertions) {
        let executable = std::env::current_exe().ok()?;
        let helper = executable.parent()?.join("resources").join(D3D12_HELPER_NAME);
        return helper.is_file().then_some(helper);
    }
    let mut roots = Vec::new();
    if let Some(executable) = std::env::current_exe().ok() {
        let mut root = executable.parent().map(Path::to_path_buf)?;
        for _ in 0..4 {
            roots.push(root.clone());
            if !root.pop() { break; }
        }
    }
    let mut candidates = Vec::new();
    for root in roots {
        candidates.push(root.join("resources").join(D3D12_HELPER_NAME));
        candidates.push(root.join("resources/app.asar.unpacked/src/main/native").join(D3D12_HELPER_NAME));
    }
    if let Some(root) = Path::new(env!("CARGO_MANIFEST_DIR")).parent() {
        candidates.push(root.join("src-tauri/resources/native").join(D3D12_HELPER_NAME));
    }
    candidates.into_iter().find(|path| path.is_file())
}

fn parse_d3d12_output(output: &[u8], targets: &[D3d12Target]) -> Option<HashSet<String>> {
    if output.len() > D3D12_MAX_OUTPUT_BYTES { return None; }
    let output = std::str::from_utf8(output).ok()?;
    let lines: Vec<&str> = output.lines().map(|line| line.trim_end_matches('\r')).filter(|line| !line.is_empty()).collect();
    if lines.len() != targets.len() { return None; }
    let expected: HashSet<String> = targets.iter().map(D3d12Target::key).collect();
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut positive = HashSet::new();

    for line in lines {
        let fields: Vec<&str> = line.split(',').collect();
        if fields.len() != 4 || !matches!(fields[3], "positive" | "unknown") { return None; }
        let bdf = parse_d3d12_bdf(fields[0])?;
        let parse_field = |field: &str| {
            if field.is_empty() || field.len() > 8 || !field.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return None;
            }
            u32::from_str_radix(field, 16).ok().filter(|value| *value <= u16::MAX as u32).map(|value| value as u16)
        };
        let vendor_id = parse_field(fields[1])?;
        let device_id = parse_field(fields[2])?;
        let key = format!("{bdf}|{vendor_id}|{device_id}");
        if !expected.contains(&key) { return None; }
        if counts.insert(key.clone(), 1).is_some() { return None; }
        if fields[3] == "positive" { positive.insert(key); }
    }

    Some(targets.iter().filter_map(|target| {
        let key = target.key();
        (counts.get(&key) == Some(&1) && positive.contains(&key)).then_some(key)
    }).collect())
}

fn run_d3d12_helper(path: &Path, targets: &[D3d12Target]) -> Option<HashSet<String>> {
    if !cfg!(windows) || targets.is_empty() { return None; }
    let mut command = Command::new(path);
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command.spawn().ok()?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    let reader = match std::thread::Builder::new().name("arc-power-rebar-helper-output".into()).spawn(move || {
        let mut output = Vec::new();
        let mut bounded = stdout.take((D3D12_MAX_OUTPUT_BYTES + 1) as u64);
        bounded.read_to_end(&mut output).ok().map(|_| output)
    }) {
        Ok(reader) => reader,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
    };
    let mut input = String::new();
    for target in targets { input.push_str(&target.input_line()); }
    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        let _ = reader.join();
        return None;
    };
    if stdin.write_all(input.as_bytes()).is_err() {
        let _ = child.kill();
        let _ = child.wait();
        let _ = reader.join();
        return None;
    }
    drop(stdin);

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < D3D12_TIMEOUT => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    };
    let output = reader.join().ok().flatten()?;
    if !status.success() || output.len() > D3D12_MAX_OUTPUT_BYTES { return None; }
    parse_d3d12_output(&output, targets)
}

fn start_d3d12_evidence_with(
    evidence: &Mutex<D3d12Evidence>, rows: &[Value], adapters: &[os_gpu_inventory::OsAdapter],
    launch: impl FnOnce(Vec<D3d12Target>),
) {
    let targets = {
        let Ok(mut evidence) = evidence.lock() else { return; };
        claim_d3d12_targets(&mut evidence, rows, adapters)
    };
    if !targets.is_empty() { launch(targets); }
}

fn start_d3d12_evidence(rows: &[Value], adapters: &[os_gpu_inventory::OsAdapter]) {
    if !cfg!(windows) { return; }
    let evidence = D3D12_EVIDENCE.get_or_init(|| Mutex::new(D3d12Evidence::default()));
    start_d3d12_evidence_with(evidence, rows, adapters, |targets| {
        let Some(path) = d3d12_helper_path() else { return; };
        let evidence = D3D12_EVIDENCE.get().expect("evidence initialized");
        let _ = std::thread::Builder::new().name("arc-power-rebar-helper".into()).spawn(move || {
            if let Some(positive_keys) = run_d3d12_helper(&path, &targets) {
                if let Ok(mut evidence) = evidence.lock() {
                    evidence.positive_keys.extend(positive_keys);
                }
            }
        });
    });
}

fn d3d12_is_positive(target: &D3d12Target) -> bool {
    D3D12_EVIDENCE.get().and_then(|evidence| evidence.lock().ok()
        .map(|evidence| evidence.positive_keys.contains(&target.key()))).unwrap_or(false)
}

pub fn collect(store: Option<&NativeStore>) -> Value {
    let wmi = wmi_snapshot();
    json!({
        "cpu": cpu(wmi.as_ref()),
        "ram": ram(wmi.as_ref()),
        "baseboard": baseboard(wmi.as_ref()),
        "videoControllers": video_controllers(wmi.as_ref(), store),
    })
}

/// The CPU marketing name from `ProcessorNameString` without building the full
/// WMI snapshot. The native RTSS OSD reads this once for its chip-name label.
pub fn cpu_name() -> Option<String> {
    registry_string(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString")
}

fn cpu(wmi: Option<&Value>) -> Value {
    let wmi_cpu = wmi.and_then(|value| value.get("cpu")).filter(|value| value.is_object());
    let text = |key: &str| wmi_cpu.and_then(|value| value.get(key)).and_then(Value::as_str).map(str::to_owned);
    let number = |key: &str| wmi_cpu.and_then(|value| value.get(key)).and_then(Value::as_u64);
    json!({
        "name": text("Name").or_else(|| registry_string(
            r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString")),
        "cores": number("NumberOfCores"),
        "threads": number("NumberOfLogicalProcessors").or_else(logical_processors),
        "maxClockMhz": number("MaxClockSpeed").or_else(|| registry_dword(
            r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "~MHz")),
    })
}

fn ram(wmi: Option<&Value>) -> Value {
    let wmi_mem = wmi.and_then(|value| value.get("physicalMemory")).filter(|value| value.is_object());
    let total = memory::physical_memory().map(|value| value.total_bytes).unwrap_or(0);
    json!({
        "totalBytes": total,
        "speedMhz": wmi_mem.and_then(|value| value.get("ConfiguredClockSpeed")).and_then(Value::as_u64),
        "manufacturer": wmi_mem.and_then(|value| value.get("Manufacturer")).and_then(Value::as_str)
            .map(str::to_owned),
        "memoryType": wmi_mem.and_then(|value| value.get("SMBIOSMemoryType")).and_then(Value::as_u64),
    })
}

fn baseboard(wmi: Option<&Value>) -> Value {
    let wmi_board = wmi.and_then(|value| value.get("baseboard")).filter(|value| value.is_object());
    let text = |key: &str, registry: &str| wmi_board.and_then(|value| value.get(key)).and_then(Value::as_str)
        .map(str::to_owned).or_else(|| registry_string(r"HARDWARE\DESCRIPTION\System\BIOS", registry));
    json!({
        "manufacturer": text("Manufacturer", "BaseBoardManufacturer"),
        "product": text("Product", "BaseBoardProduct"),
    })
}

fn video_controllers(wmi: Option<&Value>, store: Option<&NativeStore>) -> Value {
    let rows = gpu_devices::list_devices_merged().as_array().cloned().unwrap_or_default();
    let adapters = os_gpu_inventory::enumerate();
    #[cfg(not(test))]
    if store.is_some() { start_d3d12_evidence(&rows, &adapters); }
    let active_names: Vec<String> = windows_display_modes::read_windows_display_modes()
        .ok()
        .map(|snapshot| snapshot.outputs.iter().map(|output| output.display_name.clone()).collect())
        .unwrap_or_default();
    // Read-only, unelevated OS devnode properties; never a driver handle.
    let pcie = os_gpu_inventory::pcie_links();
    video_controllers_from_inventory(wmi, store, &rows, adapters, &active_names, &pcie)
}

fn video_controllers_from_inventory(
    wmi: Option<&Value>, store: Option<&NativeStore>, rows: &[Value],
    adapters: Vec<os_gpu_inventory::OsAdapter>, active_names: &[String],
    pcie: &HashMap<String, os_gpu_inventory::PcieAdapterEvidence>,
) -> Value {
    // Duplicate PNP identities cannot be attributed to one physical adapter.
    let mut pnp_counts: HashMap<String, usize> = HashMap::new();
    for adapter in &adapters {
        *pnp_counts.entry(adapter.pnp.to_ascii_uppercase()).or_default() += 1;
    }
    let mut d3d12_target_counts: HashMap<String, usize> = HashMap::new();
    for target in adapters.iter().filter_map(d3d12_target_for_os_adapter) {
        *d3d12_target_counts.entry(target.key()).or_default() += 1;
    }
    // Build the complete candidate graph before selecting any identity. A
    // missing or all-zero location is not evidence that locations disagree.
    let candidates: Vec<Vec<usize>> = adapters.iter().map(|adapter| {
        rows.iter().enumerate().filter_map(|(index, row)| {
            let same_pci = parse_hex_id(row.get("pciVendorId")) == Some(adapter.vendor_id)
                && parse_hex_id(row.get("pciDeviceId")) == Some(adapter.device_id);
            let adapter_bdf = adapter.bdf.filter(|bdf| *bdf != (0, 0, 0));
            let bdf = &row["bdf"];
            let row_bdf = bdf.get("bus").and_then(Value::as_u64)
                .zip(bdf.get("device").and_then(Value::as_u64))
                .zip(bdf.get("function").and_then(Value::as_u64))
                .map(|((bus, device), function)| (bus, device, function))
                .filter(|bdf| *bdf != (0, 0, 0));
            let location_matches = match (adapter_bdf, row_bdf) {
                (Some((bus, device, function)), Some(row_bdf)) =>
                    (bus as u64, device as u64, function as u64) == row_bdf,
                _ => true,
            };
            (same_pci && location_matches).then_some(index)
        }).collect()
    }).collect();
    let mut row_counts = vec![0usize; rows.len()];
    for indexes in &candidates {
        for &index in indexes { row_counts[index] += 1; }
    }
    let mut key_counts: HashMap<&str, usize> = HashMap::new();
    for key in rows.iter().filter_map(|row| row.get("deviceKey").and_then(Value::as_str)) {
        *key_counts.entry(key).or_default() += 1;
    }
    let controllers: Vec<Value> = adapters.into_iter().enumerate().map(|(adapter_index, adapter)| {
        let indexes = &candidates[adapter_index];
        let row = if indexes.len() == 1 && row_counts[indexes[0]] == 1 {
            Some(&rows[indexes[0]])
        } else {
            None
        };
        let device_key = row.and_then(|value| value.get("deviceKey")).and_then(Value::as_str)
            .filter(|key| !key.trim().is_empty() && key_counts.get(key) == Some(&1));
        let duplicate_pnp = pnp_counts.get(&adapter.pnp.to_ascii_uppercase()).copied() != Some(1);
        // The OS-assigned BAR is the physical fact and the primary source.
        // ConfigMgr is authoritative; WMI is the hardened fallback for hosts
        // whose device node/log config cannot be opened. Neither depends on
        // the IGCL device-row join, so a missing/mismatched SetupAPI BDF can
        // no longer erase a real large-BAR assignment.
        let bar = adapter_bar_evidence(&adapter.pnp, duplicate_pnp, wmi);
        // The driver flag is corroboration only. Keep its raw response for
        // the diagnostic log; it is never allowed to produce "off" alone.
        // An ambiguous adapter identity suppresses it entirely: a duplicated
        // PNP row must not borrow this row's driver verdict either.
        let driver = if !may_read_bar_evidence(&adapter.pnp, duplicate_pnp) {
            super::graphics::RebarDriverEvidence::unavailable("ambiguous-adapter-identity")
        } else {
            match store {
                Some(native_store) => match device_key {
                    Some(key) => super::graphics::rebar_driver_evidence(native_store, Some(key)),
                    None => super::graphics::RebarDriverEvidence::unavailable("no-unique-device-row"),
                },
                None => super::graphics::RebarDriverEvidence::unavailable("driver-store-unavailable"),
            }
        };
        // Electron's bounded D3D12 helper provides positive evidence only.
        // Keep the same exact BDF/PCI identity and unique-row requirement.
        let d3d12_target = d3d12_target_for_os_adapter(&adapter);
        let d3d12_rebar = may_read_bar_evidence(&adapter.pnp, duplicate_pnp)
            && d3d12_target.as_ref().is_some_and(|target| {
                d3d12_target_counts.get(&target.key()) == Some(&1) && d3d12_is_positive(target)
            });
        let observations = RebarObservations {
            config_manager_bar_bytes: bar.config_manager,
            wmi_bar_bytes: bar.wmi,
            d3d12_positive: d3d12_rebar,
            driver_enabled: driver.verdict,
        };
        let decision = integrated_bar_caveat(adapter.integrated, resolve_rebar(observations));
        let max_bar_bytes = observed_bar_bytes(observations);
        // One line per adapter: the chosen source, the largest observed BAR,
        // and the driver's raw answer are everything a field report needs.
        #[cfg(not(test))]
        super::graphics::log_rebar_diagnostic(&format!(
            "adapter={:?} pnp={} verdict={} source={} largestBarBytes={} configManagerBarBytes={:?} wmiBarBytes={:?} driver={} d3d12={}",
            adapter.name,
            adapter.pnp,
            match decision.active { Some(true) => "on", Some(false) => "off", None => "unknown" },
            decision.source.map(RebarSource::as_str).unwrap_or("none"),
            max_bar_bytes.map_or_else(|| "none".to_owned(), |bytes| bytes.to_string()),
            bar.config_manager,
            bar.wmi,
            driver.detail,
            if d3d12_rebar { "positive" } else { "none" },
        ));
        let driver_version = row.and_then(|value| value["driverVersion"].as_str()).map(str::to_owned);
        let vram = adapter.vram_bytes
            .or_else(|| row.and_then(|value| value["vramBytes"].as_u64()));
        // One PCIe evidence row per unique PNP identity; a duplicated
        // identity is ambiguous and gets none.
        let pcie_evidence = (!duplicate_pnp)
            .then(|| pcie.get(&adapter.pnp.to_ascii_uppercase()))
            .flatten();
        let mut controller = json!({
            "name": adapter.name,
            "vramBytes": vram,
            "pnpDeviceId": adapter.pnp,
            "deviceKey": device_key,
            "driverVersion": driver_version,
            "displayActive": active_names.iter().any(|name| name == &adapter.name),
            "locationInfo": adapter.bdf.map(|(bus, device, function)| {
                format!("PCI bus {bus}, device {device}, function {function}")
            }),
            // On = a large assigned BAR (or full-VRAM D3D12 evidence);
            // Off = ConfigMgr read a small range, or a plausible small WMI
            // range plus the driver's explicit supported-but-disabled answer;
            // null = nothing usable was read, the identity was ambiguous, or
            // the observations conflict (a small WMI range alone is never
            // "off").
            "rebarActive": decision.active.map(Value::Bool).unwrap_or(Value::Null),
            // Diagnostic only: which source produced this verdict.
            "rebarSource": decision.source.map(RebarSource::as_str),
            // Diagnostic only: the largest assigned BAR and the driver's raw
            // ctlPciGetProperties answer, for a one-line field report.
            "rebarBarBytes": max_bar_bytes,
            "rebarDriver": driver.detail,
        });
        if let Some(evidence) = pcie_evidence {
            match &evidence.selection {
                // Only a confirmed selection carries link values. A fallback
                // selection with its own diagnostic reason (the uncorroborated
                // Gen1 x1 endpoint) is not a confirmed link: emit the neutral
                // reason alone, never its speed/width as the current link.
                Some(selection) if selection.reason.is_none() => controller["pcie"] = selection.json(),
                // Neutral category only: no PNP id, LUID, serial or inventory.
                // Canonical nested shape; the legacy top-level `pcieReason` is
                // never emitted by the backend.
                _ => controller["pcie"] = json!({"reason": evidence.reason}),
            }
        }
        controller
    }).collect();
    json!(controllers)
}

#[cfg(windows)]
fn registry_string(path: &str, value: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ};
    let path: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let value: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let mut key: HKEY = std::ptr::null_mut();
    if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, path.as_ptr(), 0, KEY_READ, &mut key) } != 0 {
        return None;
    }
    let mut kind = 0u32;
    let mut length = 0u32;
    let query = unsafe {
        RegQueryValueExW(key, value.as_ptr(), std::ptr::null(), &mut kind, std::ptr::null_mut(), &mut length)
    };
    if query != 0 || length == 0 {
        unsafe { RegCloseKey(key); }
        return None;
    }
    let mut buffer = vec![0u16; (length as usize / 2) + 1];
    let query = unsafe {
        RegQueryValueExW(key, value.as_ptr(), std::ptr::null(), &mut kind,
            buffer.as_mut_ptr() as *mut u8, &mut length)
    };
    unsafe { RegCloseKey(key); }
    if query != 0 { return None; }
    let text = String::from_utf16_lossy(&buffer[..(length as usize / 2)])
        .trim_end_matches('\0').trim().to_owned();
    (!text.is_empty()).then_some(text)
}

#[cfg(not(windows))]
fn registry_string(_path: &str, _value: &str) -> Option<String> { None }

#[cfg(windows)]
fn registry_dword(path: &str, value: &str) -> Option<u64> {
    use windows_sys::Win32::System::Registry::{RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD};
    let path: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let value: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let mut key: HKEY = std::ptr::null_mut();
    if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, path.as_ptr(), 0, KEY_READ, &mut key) } != 0 {
        return None;
    }
    let mut kind = 0u32;
    let mut number = 0u32;
    let mut length = std::mem::size_of::<u32>() as u32;
    let query = unsafe {
        RegQueryValueExW(key, value.as_ptr(), std::ptr::null(), &mut kind,
            &mut number as *mut u32 as *mut u8, &mut length)
    };
    unsafe { RegCloseKey(key); }
    (query == 0 && kind == REG_DWORD).then_some(number as u64)
}

#[cfg(not(windows))]
fn registry_dword(_path: &str, _value: &str) -> Option<u64> { None }

#[cfg(windows)]
fn logical_processors() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
    let mut info: SYSTEM_INFO = unsafe { std::mem::zeroed() };
    unsafe { GetSystemInfo(&mut info); }
    (info.dwNumberOfProcessors > 0).then_some(info.dwNumberOfProcessors as u64)
}

#[cfg(not(windows))]
fn logical_processors() -> Option<u64> { None }

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_adapter(bdf: Option<(u32, u32, u32)>) -> os_gpu_inventory::OsAdapter {
        os_gpu_inventory::OsAdapter {
            name: "Intel Arc B580".into(), pnp: "PCI\\VEN_8086&DEV_E20B".into(),
            vendor_id: 0x8086, device_id: 0xe20b, subsys: None,
            subsys_id: None, subsys_vendor_id: None, bdf,
            vram_bytes: None, gpu_vendor: "intel", integrated: false, mobile: false,
        }
    }

    #[test]
    fn controller_device_key_requires_one_matching_row() {
        let adapter = fixture_adapter(None);
        let row = json!({"pciVendorId":"0x8086","pciDeviceId":"0xe20b","deviceKey":"igcl:0"});
        let one = video_controllers_from_inventory(None, None, &[row.clone()], vec![adapter.clone()], &[], &HashMap::new());
        assert_eq!(one[0]["deviceKey"], "igcl:0");
        let ambiguous = video_controllers_from_inventory(None, None, &[row.clone(), row], vec![adapter], &[], &HashMap::new());
        assert_eq!(ambiguous[0]["deviceKey"], Value::Null);
    }


    #[test]
    fn pcie_link_is_attached_only_by_unique_pnp_identity() {
        let adapter = fixture_adapter(None);
        let link = os_gpu_inventory::PcieLink { current_speed: 4, current_width: 8,
            max_speed: Some(4), max_width: Some(16) };
        let mut links = HashMap::new();
        links.insert(adapter.pnp.to_ascii_uppercase(), os_gpu_inventory::PcieAdapterEvidence {
            selection: Some(os_gpu_inventory::PcieSelection {
                link, source: os_gpu_inventory::PcieNodeKind::Endpoint, reason: None,
            }),
            reason: "complete",
        });
        let row = json!({"pciVendorId":"0x8086","pciDeviceId":"0xe20b","deviceKey":"igcl:0"});
        let one = video_controllers_from_inventory(None, None, &[row.clone()], vec![adapter.clone()], &[], &links);
        assert_eq!(one[0]["pcie"], json!({"currentSpeed":4,"currentWidth":8,"maxSpeed":4,"maxWidth":16,"source":"endpoint","endpoint":true}));
        // A duplicated PNP identity is ambiguous: neither row borrows the link.
        let mut second = fixture_adapter(None);
        second.pnp = adapter.pnp.clone();
        let duplicate = video_controllers_from_inventory(None, None, &[row.clone(), row],
            vec![adapter.clone(), second], &[], &links);
        assert!(duplicate[0].get("pcie").is_none());
        assert!(duplicate[1].get("pcie").is_none());
        // A missing OS read leaves the field absent for other adapters too.
        let no_link = video_controllers_from_inventory(None, None,
            &[json!({"pciVendorId":"0x8086","pciDeviceId":"0xe20b"})],
            vec![fixture_adapter(None)], &[], &HashMap::new());
        assert!(no_link[0].get("pcie").is_none());
    }

    #[test]
    fn pcie_payload_matches_the_shared_canonical_shape_fixture() {
        let fixture: Value = serde_json::from_str(include_str!(
            "fixtures/pcie-controller-shapes.json")).expect("PCIe controller shape fixture");
        let cases = fixture["cases"].as_array().expect("fixture cases");
        let legacy = cases.iter().find(|case| case["legacy"] == json!(true))
            .expect("the fixture keeps the legacy top-level reader fallback case");
        assert!(legacy["controller"].get("pcie").is_none(),
            "the legacy fixture is the deprecated top-level shape, not a nested pcie");
        assert!(legacy["controller"]["pcieReason"].is_string(),
            "the legacy fixture keeps the top-level pcieReason reader fallback");
        for case in cases {
            if case["legacy"] == json!(true) { continue; }
            let name = case["name"].as_str().unwrap_or("case");
            let controller = &case["controller"];
            let pnp = controller["pnpDeviceId"].as_str().expect("fixture PNP id");
            let evidence = &case["evidence"];
            let reason_text = evidence["reason"].as_str().expect("fixture reason");
            let reason = match reason_text {
                "uncorroborated-gen1x1" => "uncorroborated-gen1x1",
                "invalid-type-or-size" => "invalid-type-or-size",
                "max-only" => "max-only",
                "no-pci-link" => "no-pci-link",
                "complete" => "complete",
                "traversal-limit" => "traversal-limit",
                other => panic!("{name}: unexpected fixture reason {other}"),
            };
            let selection = evidence["selection"].as_object().map(|selection| {
                let number = |key: &str| selection[key].as_u64().expect("fixture link number") as u8;
                let endpoint = selection["endpoint"].as_bool().expect("fixture endpoint flag");
                // A fallback selection carries its own diagnostic reason
                // (uncorroborated Gen1 x1); it is never a confirmed link.
                let selection_reason = match selection.get("reason").and_then(Value::as_str) {
                    None => None,
                    Some("uncorroborated-gen1x1") => Some("uncorroborated-gen1x1"),
                    Some(other) => panic!("{name}: unexpected fixture selection reason {other}"),
                };
                os_gpu_inventory::PcieSelection {
                    link: os_gpu_inventory::PcieLink {
                        current_speed: number("currentSpeed"),
                        current_width: number("currentWidth"),
                        max_speed: Some(number("maxSpeed")),
                        max_width: Some(number("maxWidth")),
                    },
                    source: if endpoint { os_gpu_inventory::PcieNodeKind::Endpoint }
                        else { os_gpu_inventory::PcieNodeKind::Parent },
                    reason: selection_reason,
                }
            });
            let mut links = HashMap::new();
            links.insert(pnp.to_ascii_uppercase(), os_gpu_inventory::PcieAdapterEvidence {
                selection, reason,
            });
            let mut adapter = fixture_adapter(None);
            adapter.pnp = pnp.to_owned();
            let row = json!({"pciVendorId":"0x8086","pciDeviceId":"0xe20b","deviceKey":"igcl:0"});
            let rows = video_controllers_from_inventory(None, None, &[row],
                vec![adapter], &[], &links);
            assert_eq!(rows[0]["pcie"], controller["pcie"], "{name}: canonical nested payload");
            assert!(rows[0].get("pcieReason").is_none(),
                "{name}: legacy top-level pcieReason must never be emitted");
            assert!(rows[0].get("pcie").is_some(), "{name}: pcie key is present");
        }
    }

    #[test]
    fn zeroed_igcl_bdf_requires_a_one_to_one_controller_mapping() {
        let row = json!({"pciVendorId":"0x8086","pciDeviceId":"0xe20b","deviceKey":"igcl:0",
            "bdf":{"bus":0,"device":0,"function":0}});
        let first = fixture_adapter(Some((3, 0, 0)));
        let mut second = fixture_adapter(Some((4, 0, 0)));
        second.pnp.push_str("2");
        let one = video_controllers_from_inventory(None, None, &[row.clone()], vec![first.clone()], &[], &HashMap::new());
        assert_eq!(one[0]["deviceKey"], "igcl:0");
        let two = video_controllers_from_inventory(None, None, &[row.clone()], vec![first, second], &[], &HashMap::new());
        assert_eq!(two[0]["deviceKey"], Value::Null);
        assert_eq!(two[1]["deviceKey"], Value::Null);
        let one_to_two = video_controllers_from_inventory(None, None, &[row.clone(), row],
            vec![fixture_adapter(Some((3, 0, 0)))], &[], &HashMap::new());
        assert_eq!(one_to_two[0]["deviceKey"], Value::Null);
    }

    #[test]
    fn shared_or_duplicate_device_keys_are_not_emitted() {
        let first = fixture_adapter(None);
        let mut second = fixture_adapter(None);
        second.pnp.push_str("2");
        let row = json!({"pciVendorId":"0x8086","pciDeviceId":"0xe20b","deviceKey":"igcl:0"});
        let two = video_controllers_from_inventory(None, None, &[row], vec![first, second], &[], &HashMap::new());
        assert_eq!(two[0]["deviceKey"], Value::Null);
        assert_eq!(two[1]["deviceKey"], Value::Null);

        let rows = [
            json!({"pciVendorId":"0x8086","pciDeviceId":"0xe20b","deviceKey":"same",
                "bdf":{"bus":3,"device":0,"function":0}}),
            json!({"pciVendorId":"0x8086","pciDeviceId":"0xe20b","deviceKey":"same",
                "bdf":{"bus":4,"device":0,"function":0}}),
        ];
        let two = video_controllers_from_inventory(None, None, &rows,
            vec![fixture_adapter(Some((3,0,0))), fixture_adapter(Some((4,0,0)))], &[], &HashMap::new());
        assert_eq!(two[0]["deviceKey"], Value::Null);
        assert_eq!(two[1]["deviceKey"], Value::Null);
    }

    #[test]
    fn d3d12_empty_inventory_can_retry_and_setupapi_supplies_bdf() {
        let evidence = Mutex::new(D3d12Evidence::default());
        let zero = json!({"pciVendorId":"0x8086","pciDeviceId":"0xe20b",
            "bdf":{"bus":0,"device":0,"function":0}});
        let launched = std::cell::RefCell::new(Vec::new());
        start_d3d12_evidence_with(&evidence, &[zero.clone()], &[], |_| panic!("empty inventory launched helper"));
        assert!(!evidence.lock().unwrap().started);
        assert!(launched.borrow().is_empty());
        start_d3d12_evidence_with(&evidence, &[zero], &[fixture_adapter(Some((3, 0, 0)))],
            |targets| { *launched.borrow_mut() = targets; });
        assert_eq!(launched.borrow().len(), 1);
        assert_eq!(launched.borrow()[0].bdf, "0000:03:00.0");
        assert!(evidence.lock().unwrap().started);
        start_d3d12_evidence_with(&evidence, &[], &[fixture_adapter(Some((3, 0, 0)))],
            |_| panic!("already started"));
    }

    #[test]
    fn d3d12_combines_matching_sources_but_rejects_ambiguous_bdfs() {
        let adapter = fixture_adapter(Some((3, 0, 0)));
        let row = json!({"pciVendorId":"0x8086","pciDeviceId":"0xe20b",
            "bdf":{"bus":3,"device":0,"function":0}});
        assert_eq!(d3d12_targets(&[row.clone()], &[adapter.clone()]).len(), 1);
        assert!(d3d12_targets(&[row.clone(), row], &[adapter.clone()]).is_empty());
        assert!(d3d12_targets(&[], &[adapter.clone(), adapter]).is_empty());
    }

    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;

    #[test]
    #[ignore = "enumerates live GPU inventory; run only with explicit approval"]
    fn native_sysinfo_always_has_the_full_envelope() {
        let value = collect(None);
        for key in ["cpu", "ram", "baseboard", "videoControllers"] {
            assert!(value.get(key).is_some(), "{key} must be present");
        }
        assert!(value["ram"]["totalBytes"].is_number());
        assert!(value["videoControllers"].is_array());
    }

    fn decision(config_manager: Option<u64>, wmi: Option<u64>, d3d12: bool, driver: Option<bool>) -> RebarDecision {
        resolve_rebar(RebarObservations {
            config_manager_bar_bytes: config_manager,
            wmi_bar_bytes: wmi,
            d3d12_positive: d3d12,
            driver_enabled: driver,
        })
    }

    #[test]
    fn a_large_assigned_bar_outranks_a_disabled_driver_flag() {
        // The false-negative field bug: driver Some(false) used to short-circuit
        // the fallbacks even though the OS had assigned the large window.
        assert_eq!(
            decision(Some(16 * GIB), None, false, Some(false)),
            RebarDecision { active: Some(true), source: Some(RebarSource::ConfigManager) },
        );
        assert_eq!(
            decision(None, Some(8 * GIB), false, Some(false)),
            RebarDecision { active: Some(true), source: Some(RebarSource::Wmi) },
        );
    }

    #[test]
    fn a_small_config_manager_bar_is_off_even_when_the_driver_claims_on() {
        // ConfigMgr's allocated log config is the OS resource map itself, so
        // its small read is the physical fact; the driver flag can be a stale
        // capability/state claim and is unpopulated on many drivers.
        assert_eq!(
            decision(Some(256 * MIB), None, false, Some(true)),
            RebarDecision { active: Some(false), source: Some(RebarSource::ConfigManager) },
        );
    }

    #[test]
    fn a_small_wmi_bar_needs_the_driver_to_report_supported_but_disabled() {
        // WMI is a string join, so a plausible small range is corroboration,
        // not proof on its own.
        assert_eq!(
            decision(None, Some(256 * MIB), false, Some(false)),
            RebarDecision { active: Some(false), source: Some(RebarSource::Wmi) },
        );
        // A driver that says enabled contradicts the weak range.
        assert_eq!(decision(None, Some(256 * MIB), false, Some(true)),
            RebarDecision { active: None, source: None });
        // So does a driver we could not read.
        assert_eq!(decision(None, Some(256 * MIB), false, None),
            RebarDecision { active: None, source: None });
        // And the D3D12 full-VRAM probe outranks the weak range.
        assert_eq!(
            decision(None, Some(256 * MIB), true, Some(false)),
            RebarDecision { active: Some(true), source: Some(RebarSource::D3d12) },
        );
    }

    #[test]
    fn the_off_rule_truth_table() {
        // 1. Live B580 shape: WMI 20 MiB, driver supported=1/enabled=1, and
        //    the D3D12 probe positive -> on (never off).
        assert_eq!(
            decision(None, Some(20 * MIB), true, Some(true)),
            RebarDecision { active: Some(true), source: Some(RebarSource::D3d12) },
        );
        // 2. Same implausible WMI join, driver unreadable, no D3D12 proof ->
        //    unknown, not off.
        assert_eq!(decision(None, Some(20 * MIB), false, None),
            RebarDecision { active: None, source: None });
        // 3. ConfigMgr read a small range and the driver reports disabled ->
        //    off (the authoritative resource map agrees).
        assert_eq!(
            decision(Some(256 * MIB), None, false, Some(false)),
            RebarDecision { active: Some(false), source: Some(RebarSource::ConfigManager) },
        );
        // 4. A large ConfigMgr BAR with every other signal negative -> on.
        assert_eq!(
            decision(Some(16 * GIB), None, false, None),
            RebarDecision { active: Some(true), source: Some(RebarSource::ConfigManager) },
        );
    }

    #[test]
    fn an_implausible_wmi_range_is_no_evidence_at_all() {
        // Live B580 with ReBAR on: ConfigMgr 16 GiB, WMI 20 MiB.
        assert_eq!(
            decision(None, Some(20 * MIB), false, Some(true)),
            RebarDecision { active: Some(true), source: Some(RebarSource::Driver) },
        );
        // The same join failure must not turn into "off" when the driver is
        // unreadable either.
        assert_eq!(decision(None, Some(20 * MIB), false, None),
            RebarDecision { active: None, source: None });
        assert_eq!(decision(None, Some(20 * MIB), false, Some(false)),
            RebarDecision { active: None, source: None });
        // Even a sub-256 MiB value below the threshold is dropped, while a
        // plausible 256 MiB range is still joined evidence.
        assert_eq!(observed_bar_bytes(RebarObservations {
            wmi_bar_bytes: Some(20 * MIB), ..RebarObservations::default()
        }), None);
        assert_eq!(observed_bar_bytes(RebarObservations {
            wmi_bar_bytes: Some(256 * MIB), ..RebarObservations::default()
        }), Some(256 * MIB));
    }

    #[test]
    fn an_unreadable_bar_stays_unknown_and_never_off() {
        assert_eq!(decision(None, None, false, None), RebarDecision { active: None, source: None });
        assert_eq!(decision(None, None, false, Some(false)), RebarDecision { active: None, source: None });
    }

    #[test]
    fn an_unpopulated_driver_flag_still_uses_authoritative_bar_evidence() {
        assert_eq!(
            decision(Some(16 * GIB), None, false, None),
            RebarDecision { active: Some(true), source: Some(RebarSource::ConfigManager) },
        );
        assert_eq!(
            decision(Some(256 * MIB), None, false, None),
            RebarDecision { active: Some(false), source: Some(RebarSource::ConfigManager) },
        );
        // WMI alone is not enough for "off".
        assert_eq!(decision(None, Some(256 * MIB), false, None),
            RebarDecision { active: None, source: None });
    }

    #[test]
    fn a_positive_driver_flag_is_used_only_when_no_bar_was_observed() {
        assert_eq!(
            decision(None, None, false, Some(true)),
            RebarDecision { active: Some(true), source: Some(RebarSource::Driver) },
        );
        assert_eq!(
            decision(Some(256 * MIB), None, false, Some(true)),
            RebarDecision { active: Some(false), source: Some(RebarSource::ConfigManager) },
        );
    }

    #[test]
    fn an_integrated_gpu_small_aperture_is_unknown_not_off() {
        let off = RebarDecision { active: Some(false), source: Some(RebarSource::ConfigManager) };
        assert_eq!(integrated_bar_caveat(true, off), RebarDecision { active: None, source: None });
        assert_eq!(integrated_bar_caveat(false, off), off);
        let on = RebarDecision { active: Some(true), source: Some(RebarSource::ConfigManager) };
        assert_eq!(integrated_bar_caveat(true, on), on);
    }

    #[test]
    fn full_vram_evidence_is_positive_and_outranks_a_small_bar() {
        assert_eq!(
            decision(Some(256 * MIB), None, true, Some(false)),
            RebarDecision { active: Some(true), source: Some(RebarSource::D3d12) },
        );
    }

    #[test]
    fn the_large_bar_threshold_is_two_gib_across_rebar_card_sizes() {
        assert_eq!(REBAR_LARGE_BAR_THRESHOLD_BYTES, 2 * GIB);
        for (bytes, expected) in [
            (256 * MIB, false),
            (REBAR_LARGE_BAR_THRESHOLD_BYTES - 1, false),
            (REBAR_LARGE_BAR_THRESHOLD_BYTES, true),
            (16 * GIB, true),
        ] {
            assert_eq!(
                decision(Some(bytes), None, false, None),
                RebarDecision { active: Some(expected), source: Some(RebarSource::ConfigManager) },
                "largest BAR {bytes} bytes",
            );
        }
        // The fixed threshold must decide an 8 GB and a 12 GB part, whose
        // full-VRAM windows are 8 and 12 GiB.
        for part_gib in [8_u64, 12_u64] {
            assert_eq!(
                decision(Some(REBAR_LARGE_BAR_THRESHOLD_BYTES - 1), None, false, None),
                RebarDecision { active: Some(false), source: Some(RebarSource::ConfigManager) },
                "{part_gib} GB part just under",
            );
            assert_eq!(
                decision(Some(REBAR_LARGE_BAR_THRESHOLD_BYTES), None, false, None),
                RebarDecision { active: Some(true), source: Some(RebarSource::ConfigManager) },
                "{part_gib} GB part at threshold",
            );
            assert_eq!(
                decision(Some(part_gib * GIB), None, false, None),
                RebarDecision { active: Some(true), source: Some(RebarSource::ConfigManager) },
                "{part_gib} GB part full window",
            );
        }
    }

    #[test]
    fn ambiguous_or_missing_adapter_identity_is_never_read() {
        assert!(!may_read_bar_evidence("PCI\\VEN_8086&DEV_56A0", true));
        assert!(!may_read_bar_evidence("   ", false));
        assert!(may_read_bar_evidence("PCI\\VEN_8086&DEV_56A0", false));
        // The largest of the two OS sources is what the diagnostic reports.
        let observations = RebarObservations {
            config_manager_bar_bytes: Some(8 * GIB),
            wmi_bar_bytes: Some(12 * GIB),
            ..RebarObservations::default()
        };
        assert_eq!(observed_bar_bytes(observations), Some(12 * GIB));
    }

    fn wmi_snapshot(pnp: &str, allocations: &[(String, u64)], ranges: &[(u64, u64)]) -> Value {
        json!({
            "controllers": [{ "DeviceID": "VideoController1", "PNPDeviceID": pnp }],
            "allocations": allocations.iter().map(|(dependent, start)| json!({
                "dependent": dependent,
                "antecedent": format!("Win32_DeviceMemoryAddress (StartingAddress = {start})"),
            })).collect::<Vec<_>>(),
            "ranges": ranges.iter().map(|(start, end)| json!({
                "S": start.to_string(),
                "E": end.to_string(),
            })).collect::<Vec<_>>(),
        })
    }

    #[test]
    fn wmi_returns_the_largest_joined_range_for_the_exact_identity() {
        let pnp = "PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000";
        let snapshot = wmi_snapshot(
            pnp,
            &[
                ("Win32_VideoController (DeviceID = \"VideoController1\")".to_owned(), 1048576),
                (format!("Win32_PnPEntity (DeviceID = \"{pnp}\")"), 4294967296),
            ],
            &[(1048576, 1048576 + 256 * MIB - 1), (4294967296, 4294967296 + 8 * GIB - 1)],
        );
        assert_eq!(wmi_max_bar_bytes(&snapshot, pnp), Some(8 * GIB));
    }

    #[test]
    fn wmi_duplicate_or_unjoined_identity_stays_unknown() {
        let pnp = "PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000";
        let mut duplicate = wmi_snapshot(pnp, &[], &[]);
        duplicate["controllers"].as_array_mut().unwrap().push(json!({
            "DeviceID": "VideoController2", "PNPDeviceID": pnp,
        }));
        assert_eq!(wmi_max_bar_bytes(&duplicate, pnp), None);

        let unjoined = wmi_snapshot(
            pnp,
            &[("Win32_VideoController (DeviceID = \"VideoController2\")".to_owned(), 1048576)],
            &[(1048576, 268435455)],
        );
        assert_eq!(wmi_max_bar_bytes(&unjoined, pnp), None);

        let empty = wmi_snapshot(pnp, &[], &[]);
        assert_eq!(wmi_max_bar_bytes(&empty, pnp), None);
    }

    fn header(base: u64, end: u64) -> Vec<u8> {
        let mut bytes = vec![0u8; 32];
        bytes[0..4].copy_from_slice(&1u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&40u32.to_le_bytes());
        bytes[8..16].copy_from_slice(&base.to_le_bytes());
        bytes[16..24].copy_from_slice(&end.to_le_bytes());
        bytes
    }

    #[test]
    fn config_manager_memory_header_decodes_the_allocated_range() {
        let decoded = AllocatedMemoryHeader::decode(&header(0x1_0000_0000, 0x4_FFFF_FFFF))
            .and_then(AllocatedMemoryHeader::range_bytes);
        assert_eq!(decoded, Some(16 * GIB));
        // A reversed or truncated header is a read failure, not a BAR.
        assert_eq!(AllocatedMemoryHeader::decode(&header(0x2000, 0x1000)), None);
        assert_eq!(AllocatedMemoryHeader::decode(&header(0, 0)), None);
        assert_eq!(AllocatedMemoryHeader::decode(&[0u8; 8]), None);
    }
}
