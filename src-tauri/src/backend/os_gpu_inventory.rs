//! Read-only Windows display-class inventory for OS-only GPU rows. Uses
//! SetupAPI for the hardware/PNP identity and the display class registry for
//! VRAM. No driver API is loaded or written.
use std::sync::OnceLock;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OsAdapter {
    pub name: String,
    pub pnp: String,
    pub vendor_id: u16,
    pub device_id: u16,
    pub subsys: Option<String>,
    /// The device-specific high half of `SUBSYS_<device><vendor>`.
    pub subsys_id: Option<u16>,
    /// The subsystem-vendor low half of `SUBSYS_<device><vendor>`.
    pub subsys_vendor_id: Option<u16>,
    pub bdf: Option<(u32, u32, u32)>,
    pub vram_bytes: Option<u64>,
    pub gpu_vendor: &'static str,
    pub integrated: bool,
    pub mobile: bool,
}

#[cfg(windows)]
pub fn enumerate() -> Vec<OsAdapter> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
    use std::ptr;
    let handle = unsafe { SetupDiGetClassDevsW(&GUID_DEVCLASS_DISPLAY, ptr::null(), ptr::null_mut(), DIGCF_PRESENT) };
    if handle == -1 { return Vec::new(); }
    let mut result = Vec::new();
    let mut index = 0u32;
    loop {
        let mut info: SP_DEVINFO_DATA = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
        if unsafe { SetupDiEnumDeviceInfo(handle, index, &mut info) } == 0 { break; }
        index += 1;
        let Some(pnp) = instance_id(handle, &info) else { continue; };
        let Some(name) = registry_string(handle, &info, SPDRP_DEVICEDESC) else { continue; };
        if !real_controller(&name, &pnp) { continue; }
        let Some(hardware) = registry_string(handle, &info, SPDRP_HARDWAREID) else { continue; };
        let Some((vendor_id, device_id, subsys)) = parse_hardware_id(&hardware) else { continue; };
        let bdf = device_bdf(handle, &info);
        let vram_bytes = registry_memory(vendor_id, device_id, subsys.as_deref());
        let gpu_vendor = vendor_name(vendor_id);
        // Vendor-aware so an AMD APU row reports integrated (the Intel-only
        // name rule is kept inside the helper).
        let integrated = super::gpu_devices::is_integrated_for_vendor(&name, vendor_id);
        let mobile = super::gpu_devices::is_mobile(&name);
        let (subsys_id, subsys_vendor_id) = split_subsys(subsys.as_deref());
        result.push(OsAdapter {
            name, pnp: normalize_pnp(&pnp), vendor_id, device_id, subsys, subsys_id, subsys_vendor_id,
            bdf, vram_bytes, gpu_vendor, integrated, mobile,
        });
    }
    unsafe { SetupDiDestroyDeviceInfoList(handle); }
    result
}

#[cfg(not(windows))]
pub fn enumerate() -> Vec<OsAdapter> { Vec::new() }

/// Enumerate a complete SetupAPI display-class snapshot for private physical
/// alias validation. Unlike `enumerate()`, this fails the whole snapshot when
/// SetupAPI cannot prove that every present real controller has a PNP id,
/// PCI ids, and a usable PCI location. Callers must not infer uniqueness from
/// the best-effort inventory above.
#[cfg(windows)]
pub(crate) fn enumerate_for_alias_validation() -> Result<Vec<OsAdapter>, String> {
    use std::ptr;
    use windows_sys::Win32::{
        Devices::DeviceAndDriverInstallation::*,
        Foundation::{GetLastError, ERROR_NO_MORE_ITEMS},
    };

    let handle = unsafe {
        SetupDiGetClassDevsW(&GUID_DEVCLASS_DISPLAY, ptr::null(), ptr::null_mut(), DIGCF_PRESENT)
    };
    if handle == -1 {
        return Err(format!("SetupAPI display enumeration failed ({})", unsafe { GetLastError() }));
    }

    let result = (|| {
        let mut adapters = Vec::new();
        let mut index = 0u32;
        loop {
            let mut info: SP_DEVINFO_DATA = unsafe { std::mem::zeroed() };
            info.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
            if unsafe { SetupDiEnumDeviceInfo(handle, index, &mut info) } == 0 {
                let error = unsafe { GetLastError() };
                if error == ERROR_NO_MORE_ITEMS { break; }
                return Err(format!("SetupAPI display row enumeration failed ({error})"));
            }
            index = index.checked_add(1).ok_or("SetupAPI display row count overflow")?;

            let pnp = checked_instance_id(handle, &info)?;
            let name = checked_registry_string(handle, &info, SPDRP_DEVICEDESC)?;
            // The best-effort shared inventory filters generic names such as
            // "Microsoft Basic Display Adapter". A PNP PCI row can still be
            // the physical GPU under a fallback driver, so include every PCI
            // display row regardless of name. Brand-named non-PCI rows are
            // also treated as candidates and will fail closed without BDF.
            if !alias_identity_candidate(&name, &pnp) { continue; }

            let hardware = checked_registry_string(handle, &info, SPDRP_HARDWAREID)?;
            let (vendor_id, device_id, subsys) = parse_hardware_id(&hardware)
                .ok_or_else(|| format!("SetupAPI returned an incomplete hardware identity for {pnp}"))?;
            if !pnp_matches_pci(&pnp, vendor_id, device_id) {
                return Err(format!("SetupAPI PNP and PCI identities disagree for {pnp}"));
            }
            let bdf = device_bdf(handle, &info)
                .ok_or_else(|| format!("SetupAPI returned an incomplete PCI location for {pnp}"))?;
            let gpu_vendor = vendor_name(vendor_id);
            let (subsys_id, subsys_vendor_id) = split_subsys(subsys.as_deref());
            adapters.push(OsAdapter {
                name: name.clone(),
                pnp: normalize_pnp(&pnp),
                vendor_id,
                device_id,
                subsys,
                subsys_id,
                subsys_vendor_id,
                bdf: Some(bdf),
                vram_bytes: None,
                gpu_vendor,
                integrated: super::gpu_devices::is_integrated_for_vendor(&name, vendor_id),
                mobile: super::gpu_devices::is_mobile(&name),
            });
        }
        Ok(adapters)
    })();
    unsafe { SetupDiDestroyDeviceInfoList(handle); }
    result
}

#[cfg(not(windows))]
pub(crate) fn enumerate_for_alias_validation() -> Result<Vec<OsAdapter>, String> {
    Err("complete SetupAPI display enumeration is only available on Windows".into())
}

#[cfg(windows)]
fn checked_instance_id(
    handle: isize,
    info: &windows_sys::Win32::Devices::DeviceAndDriverInstallation::SP_DEVINFO_DATA,
) -> Result<String, String> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::SetupDiGetDeviceInstanceIdW;
    let mut buffer = [0u16; 4096];
    let mut required = 0u32;
    if unsafe { SetupDiGetDeviceInstanceIdW(handle, info, buffer.as_mut_ptr(), buffer.len() as u32, &mut required) } == 0 {
        return Err(format!("SetupAPI PNP identity read failed ({})", unsafe {
            windows_sys::Win32::Foundation::GetLastError()
        }));
    }
    if required == 0 || required as usize > buffer.len() {
        return Err("SetupAPI returned an invalid PNP identity length".into());
    }
    let end = buffer[..required as usize].iter().position(|unit| *unit == 0).unwrap_or(required as usize);
    let value = String::from_utf16(&buffer[..end]).map_err(|_| "SetupAPI returned malformed PNP identity")?;
    if normalize_pnp(&value).is_empty() { return Err("SetupAPI returned an empty PNP identity".into()); }
    Ok(value)
}

#[cfg(windows)]
fn checked_registry_string(
    handle: isize,
    info: &windows_sys::Win32::Devices::DeviceAndDriverInstallation::SP_DEVINFO_DATA,
    property: u32,
) -> Result<String, String> {
    use std::ptr;
    use windows_sys::Win32::{
        Devices::DeviceAndDriverInstallation::SetupDiGetDeviceRegistryPropertyW,
        Foundation::{GetLastError, ERROR_INSUFFICIENT_BUFFER},
    };
    let mut kind = 0u32;
    let mut required = 0u32;
    let first = unsafe {
        SetupDiGetDeviceRegistryPropertyW(handle, info, property, &mut kind, ptr::null_mut(), 0, &mut required)
    };
    if first != 0 || unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER {
        return Err(format!("SetupAPI display property {property} is unavailable"));
    }
    if required < 2 || required as usize > 8192 || required % 2 != 0 {
        return Err(format!("SetupAPI display property {property} has an invalid size"));
    }
    let mut bytes = vec![0u8; required as usize];
    let mut actual = 0u32;
    if unsafe {
        SetupDiGetDeviceRegistryPropertyW(handle, info, property, &mut kind, bytes.as_mut_ptr(), required, &mut actual)
    } == 0 {
        return Err(format!("SetupAPI display property {property} read failed ({})", unsafe { GetLastError() }));
    }
    if actual < 2 || actual as usize > bytes.len() || actual % 2 != 0 {
        return Err(format!("SetupAPI display property {property} returned an invalid length"));
    }
    let units: Vec<u16> = bytes[..actual as usize].chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]])).collect();
    let end = units.iter().position(|unit| *unit == 0).unwrap_or(units.len());
    if end == 0 { return Err(format!("SetupAPI display property {property} is empty")); }
    String::from_utf16(&units[..end]).map_err(|_| format!("SetupAPI display property {property} is malformed"))
}

#[cfg(windows)]
fn instance_id(handle: isize, info: &windows_sys::Win32::Devices::DeviceAndDriverInstallation::SP_DEVINFO_DATA) -> Option<String> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::SetupDiGetDeviceInstanceIdW;
    let mut buffer = [0u16; 4096];
    let mut required = 0u32;
    if unsafe { SetupDiGetDeviceInstanceIdW(handle, info, buffer.as_mut_ptr(), buffer.len() as u32, &mut required) } == 0 {
        return None;
    }
    if required == 0 || required as usize > buffer.len() { return None; }
    Some(String::from_utf16_lossy(&buffer[..required as usize]))
}

#[cfg(windows)]
fn registry_string(handle: isize, info: &windows_sys::Win32::Devices::DeviceAndDriverInstallation::SP_DEVINFO_DATA,
    property: u32) -> Option<String> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::SetupDiGetDeviceRegistryPropertyW;
    let mut kind = 0u32;
    let mut required = 0u32;
    unsafe { SetupDiGetDeviceRegistryPropertyW(handle, info, property, &mut kind, std::ptr::null_mut(), 0, &mut required) };
    if required < 2 || required as usize > 8192 { return None; }
    let mut buffer = vec![0u8; required as usize];
    let mut actual = 0u32;
    if unsafe { SetupDiGetDeviceRegistryPropertyW(handle, info, property, &mut kind, buffer.as_mut_ptr(), buffer.len() as u32, &mut actual) } == 0 {
        return None;
    }
    if actual < 2 || actual as usize > buffer.len() { return None; }
    let units: Vec<u16> = buffer[..actual as usize].chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]])).collect();
    let end = units.iter().position(|unit| *unit == 0).unwrap_or(units.len());
    (end > 0).then(|| String::from_utf16_lossy(&units[..end]))
}

#[cfg(windows)]
fn device_bdf(handle: isize, info: &windows_sys::Win32::Devices::DeviceAndDriverInstallation::SP_DEVINFO_DATA) -> Option<(u32, u32, u32)> {
    use windows_sys::Win32::{Devices::{DeviceAndDriverInstallation::*, Properties::*}, Foundation::DEVPROPKEY};
    fn property(handle: isize, info: &SP_DEVINFO_DATA, key: &DEVPROPKEY, expected: u32) -> Option<Vec<u8>> {
        let mut kind = 0;
        let mut required = 0;
        unsafe { SetupDiGetDevicePropertyW(handle, info, key, &mut kind, std::ptr::null_mut(), 0, &mut required, 0); }
        if required == 0 || required > 8192 { return None; }
        let mut bytes = vec![0; required as usize];
        let mut actual = 0;
        if unsafe { SetupDiGetDevicePropertyW(handle, info, key, &mut kind, bytes.as_mut_ptr(), required, &mut actual, 0) } == 0
            || kind != expected || actual == 0 || actual > required { return None; }
        bytes.truncate(actual as usize);
        Some(bytes)
    }
    let bus = property(handle, info, &DEVPKEY_Device_BusNumber, DEVPROP_TYPE_UINT32)
        .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok()).map(u32::from_le_bytes);
    let paths = property(handle, info, &DEVPKEY_Device_LocationPaths, DEVPROP_TYPE_STRING_LIST)
        .and_then(|bytes| {
            if bytes.len() < 4 || bytes.len() % 2 != 0 { return None; }
            let units: Vec<u16> = bytes.chunks_exact(2).map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
            if !units.ends_with(&[0, 0]) { return None; }
            units[..units.len() - 2].split(|u| *u == 0).map(String::from_utf16).collect::<Result<Vec<_>, _>>().ok()
        }).unwrap_or_default();
    let mut address = [0u8; 4];
    let mut kind = 0;
    let mut actual = 0;
    let address = if unsafe { SetupDiGetDeviceRegistryPropertyW(handle, info, SPDRP_ADDRESS, &mut kind, address.as_mut_ptr(), 4, &mut actual) } != 0
        && kind == 4 && actual == 4 { Some(u32::from_le_bytes(address)) } else { None };
    let text = registry_string(handle, info, SPDRP_LOCATION_INFORMATION);
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    select_bdf(&paths, bus, address, text.as_deref())
}

fn real_controller(name: &str, pnp: &str) -> bool {
    let lowered = name.to_ascii_lowercase();
    if ["basic", "microsoft", "virtual", "remote", "displaylink", "indirect", "mirror"]
        .iter().any(|token| lowered.contains(token)) { return false; }
    pnp.to_ascii_uppercase().contains("VEN_8086") || pnp.to_ascii_uppercase().contains("VEN_1002")
        || pnp.to_ascii_uppercase().contains("VEN_10DE") || lowered.contains("intel")
        || lowered.contains("nvidia") || lowered.contains("radeon") || lowered.contains("geforce")
        || lowered.contains("arc") || lowered.contains("ati")
}

fn parse_hardware_id(value: &str) -> Option<(u16, u16, Option<String>)> {
    static HARDWARE: OnceLock<regex::Regex> = OnceLock::new();
    let regex = HARDWARE.get_or_init(|| regex::Regex::new(r"(?i)VEN_([0-9a-f]{4}).*DEV_([0-9a-f]{4})(?:.*SUBSYS_([0-9a-f]{8}))?").unwrap());
    let captures = regex.captures(value)?;
    let vendor = u16::from_str_radix(&captures[1], 16).ok()?;
    let device = u16::from_str_radix(&captures[2], 16).ok()?;
    let subsys = captures.get(3).map(|capture| capture.as_str().to_ascii_uppercase());
    Some((vendor, device, subsys))
}

/// Split `SUBSYS_<device><vendor>` into `(subsys_id, subsys_vendor_id)`.
/// The whole token is absent, malformed, or zeroed -> both ids are None.
pub(crate) fn split_subsys(value: Option<&str>) -> (Option<u16>, Option<u16>) {
    let Some(value) = value.map(str::trim) else { return (None, None); };
    // Require ASCII hex before slicing so a malformed multi-byte string can
    // never panic on a char boundary.
    if value.len() != 8 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return (None, None);
    }
    let (Some(id), Some(vendor)) = (
        u16::from_str_radix(&value[..4], 16).ok(),
        u16::from_str_radix(&value[4..], 16).ok(),
    ) else {
        return (None, None);
    };
    if id == 0 || vendor == 0 { return (None, None); }
    (Some(id), Some(vendor))
}

fn parse_location(value: &str) -> Option<(u32, u32, u32)> {
    static LOCATION: OnceLock<regex::Regex> = OnceLock::new();
    let regex = LOCATION.get_or_init(|| regex::Regex::new(r"(?i)bus\s*(\d+)\s*,?\s*device\s*(\d+)\s*,?\s*function\s*(\d+)").unwrap());
    let captures = regex.captures(value)?;
    Some((captures[1].parse().ok()?, captures[2].parse().ok()?, captures[3].parse().ok()?))
}

fn valid_bdf(bdf: (u32, u32, u32)) -> Option<(u32, u32, u32)> {
    (bdf.0 <= 255 && bdf.1 <= 31 && bdf.2 <= 7 && bdf != (0, 0, 0)).then_some(bdf)
}

fn select_bdf(paths: &[&str], bus: Option<u32>, address: Option<u32>, text: Option<&str>) -> Option<(u32, u32, u32)> {
    // PCI(XXYY) is device/function relative to its parent, never a bus number.
    // SPDRP_ADDRESS encodes device in the high word and function in the low word.
    static PCI_SEGMENT: OnceLock<regex::Regex> = OnceLock::new();
    let segment = PCI_SEGMENT.get_or_init(|| regex::Regex::new(r"(?i)^PCI\(([0-9a-f]{2})([0-9a-f]{2})\)$").unwrap());
    if let Some(bus) = bus {
        let mut found = None;
        for path in paths {
            let Some(captures) = path.rsplit('#').next().and_then(|part| segment.captures(part)) else { continue; };
            let Some(bdf) = u32::from_str_radix(&captures[1], 16).ok()
                .zip(u32::from_str_radix(&captures[2], 16).ok())
                .and_then(|(device, function)| valid_bdf((bus, device, function))) else { continue; };
            if found.is_some_and(|previous| previous != bdf) { return None; }
            found = Some(bdf);
        }
        if found.is_some() { return found; }
        if let Some(bdf) = address.and_then(|value| valid_bdf((bus, value >> 16, value & 0xffff))) {
            return Some(bdf);
        }
    }
    text.and_then(parse_location).and_then(valid_bdf)
}

fn pnp_matches_pci(pnp: &str, vendor_id: u16, device_id: u16) -> bool {
    fn component(pnp: &str, marker: &str) -> Option<u16> {
        let normalized = pnp.to_ascii_uppercase();
        let start = normalized.find(marker)? + marker.len();
        let hex = normalized.get(start..start + 4)?;
        if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) { return None; }
        u16::from_str_radix(hex, 16).ok()
    }
    component(pnp, "VEN_") == Some(vendor_id) && component(pnp, "DEV_") == Some(device_id)
}

fn alias_identity_candidate(name: &str, pnp: &str) -> bool {
    if pnp.trim_start().to_ascii_uppercase().starts_with("PCI\\") { return true; }
    let lowered = name.to_ascii_lowercase();
    ["intel", "nvidia", "radeon", "geforce", "arc", "ati"]
        .iter().any(|token| lowered.contains(token))
}

pub fn vendor_name(vendor_id: u16) -> &'static str {
    match vendor_id { 0x8086 => "intel", 0x1002 => "amd", 0x10de => "nvidia", _ => "unknown" }
}

fn normalize_pnp(value: &str) -> String {
    value.chars().filter(|character| !character.is_whitespace() && *character != '\0').collect::<String>().to_ascii_uppercase()
}

#[cfg(windows)]
pub fn registry_memory(vendor_id: u16, device_id: u16, subsys: Option<&str>) -> Option<u64> {
    use std::ffi::c_void;
    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(key: *mut c_void, subkey: *const u16, value: *const u16, flags: u32,
            value_type: *mut u32, data: *mut c_void, byte_count: *mut u32) -> i32;
    }
    const HKEY_LOCAL_MACHINE: isize = -2147483646;
    const RRF_RT_REG_SZ: u32 = 0x00000002;
    const RRF_RT_REG_QWORD: u32 = 0x00000040;
    let class = "SYSTEM\\CurrentControlSet\\Control\\Class\\{4d36e968-e325-11ce-bfc1-08002be10318}";
    for index in 0..64 {
        let subkey: Vec<u16> = format!("{class}\\{index:04}").encode_utf16().chain(std::iter::once(0)).collect();
        let value: Vec<u16> = "MatchingDeviceId\0".encode_utf16().collect();
        let mut matching = [0u16; 512];
        let mut bytes = std::mem::size_of_val(&matching) as u32;
        let mut kind = 0u32;
        if unsafe { RegGetValueW(HKEY_LOCAL_MACHINE as *mut c_void, subkey.as_ptr(), value.as_ptr(),
            RRF_RT_REG_SZ, &mut kind, matching.as_mut_ptr().cast(), &mut bytes) } != 0 { continue; }
        let end = matching.iter().position(|unit| *unit == 0).unwrap_or(matching.len());
        let text = String::from_utf16_lossy(&matching[..end]).to_ascii_uppercase();
        if !text.contains(&format!("DEV_{device_id:04X}")) { continue; }
        if !text.contains(&format!("VEN_{vendor_id:04X}")) { continue; }
        if let Some(subsys) = subsys { if !text.contains(&format!("SUBSYS_{subsys}")) { continue; } }
        let value: Vec<u16> = "HardwareInformation.qwMemorySize\0".encode_utf16().collect();
        let mut memory = 0u64;
        let mut bytes = std::mem::size_of::<u64>() as u32;
        let mut kind = 0u32;
        if unsafe { RegGetValueW(HKEY_LOCAL_MACHINE as *mut c_void, subkey.as_ptr(), value.as_ptr(),
            RRF_RT_REG_QWORD, &mut kind, (&mut memory as *mut u64).cast(), &mut bytes) } == 0 && memory > 0 {
            return Some(memory);
        }
    }
    None
}

#[cfg(not(windows))]
pub fn registry_memory(_vendor_id: u16, _device_id: u16, _subsys: Option<&str>) -> Option<u64> { None }

/// Negotiated PCIe link of one display devnode, read from OS device
/// properties only. Current and maximum are structurally separate fields so
/// no caller can present the maximum as the negotiated link.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PcieLink {
    pub current_speed: u8,
    pub current_width: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_speed: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_width: Option<u8>,
}

const PCIE_LINK_WIDTHS: [u32; 7] = [1, 2, 4, 8, 12, 16, 32];

/// Where a reported link was observed. Only the endpoint is the GPU's own
/// negotiated link; an ancestor is a labelled fallback, never proof of the
/// GPU-to-slot link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PcieNodeKind { Endpoint, Parent }

impl PcieNodeKind {
    pub(crate) fn source(self) -> &'static str {
        match self {
            Self::Endpoint => "endpoint",
            // Ancestors are not classified as bridge/root: the walk only proves
            // same-device ancestry, so the label stays the neutral "parent".
            Self::Parent => "parent",
        }
    }
}

/// One bounded node of the same-device ancestry, nearest first. A node never
/// carries data from another device: the walk starts at the endpoint devnode
/// and follows CM_Get_Parent only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PcieNodeEvidence {
    pub(crate) depth: u8,
    pub(crate) kind: PcieNodeKind,
    pub(crate) current_speed: Option<u32>,
    pub(crate) current_width: Option<u32>,
    pub(crate) max_speed: Option<u32>,
    pub(crate) max_width: Option<u32>,
    pub(crate) malformed: bool,
}

/// The selected link plus an honest attribution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PcieSelection {
    pub(crate) link: PcieLink,
    pub(crate) source: PcieNodeKind,
    pub(crate) reason: Option<&'static str>,
}

impl PcieSelection {
    pub(crate) fn json(&self) -> serde_json::Value {
        let mut value = serde_json::to_value(self.link).unwrap_or_default();
        value["source"] = serde_json::json!(self.source.source());
        value["endpoint"] = serde_json::json!(self.source == PcieNodeKind::Endpoint);
        value
    }
}

/// Select the most trustworthy negotiated link from the bounded ancestry.
///
/// The endpoint wins whenever it reports a plausible, non-Gen1x1 link. An
/// unconfirmed Gen1 x1 endpoint never takes precedence over a wider ancestor
/// (Arc endpoints can report a bogus Gen1x1). An ancestor is reported with its
/// own source label because it is NOT necessarily the GPU-to-slot link. A
/// maximum alone is never presented as current.
///
/// Returns the selection and the node-level reason explaining why no
/// confirmed link was kept. `None` means no node carried a reason of its own
/// and the caller should use the ancestry walk's category instead.
fn select_pcie_link_with_reason(nodes: &[PcieNodeEvidence]) -> (Option<PcieSelection>, Option<&'static str>) {
    let mut fallback: Option<PcieSelection> = None;
    let mut reason: Option<&'static str> = None;
    for node in nodes {
        if node.malformed {
            reason = Some("invalid-type-or-size");
            continue;
        }
        let (Some(speed), Some(width)) = (node.current_speed, node.current_width) else {
            if node.max_speed.is_some() && node.max_width.is_some() { reason = Some("max-only"); }
            continue;
        };
        let Some(link) = valid_pcie_link(speed, width,
            node.max_speed.unwrap_or(0), node.max_width.unwrap_or(0)) else {
            // The raw Gen1 x1 block is never a confirmed link, but it is an
            // uncorroborated reading - not a missing current link or a walk
            // boundary. Other unusable current values stay max-only only
            // when a maximum was actually reported.
            if (speed, width) == (1, 1) {
                reason = Some("uncorroborated-gen1x1");
            } else if node.max_speed.is_some() && node.max_width.is_some() {
                reason = Some("max-only");
            }
            continue;
        };
        let wide = link.current_speed > 1 || link.current_width > 1;
        let selection = PcieSelection { link, source: node.kind, reason: None };
        if node.kind == PcieNodeKind::Endpoint {
            if wide { return (Some(selection), None); }
            // Uncorroborated 1x1: keep only if no ancestor can do better.
            reason = Some("uncorroborated-gen1x1");
            fallback = Some(PcieSelection { reason: Some("uncorroborated-gen1x1"), ..selection });
            continue;
        }
        if wide && fallback.as_ref().is_none_or(|kept| kept.source == PcieNodeKind::Endpoint) {
            return (Some(selection), None);
        }
    }
    (fallback, reason)
}

/// Build one adapter's evidence from its bounded walk. A node-level reason
/// (raw uncorroborated Gen1 x1, max-only, invalid type/size) is more specific
/// than where the ancestor walk stopped, so it wins over the walk category
/// when no confirmed link was selected. A confirmed selection keeps the walk
/// category for diagnostics; the payload is the selection itself.
fn pcie_adapter_evidence(nodes: &[PcieNodeEvidence], walk_reason: &'static str) -> PcieAdapterEvidence {
    let (selection, node_reason) = select_pcie_link_with_reason(nodes);
    let reason = match &selection {
        Some(selection) => selection.reason.unwrap_or(walk_reason),
        None => node_reason.unwrap_or(walk_reason),
    };
    PcieAdapterEvidence { selection, reason }
}


fn valid_pcie_speed(speed: u32) -> bool { (1..=6).contains(&speed) }
fn valid_pcie_width(width: u32) -> bool { PCIE_LINK_WIDTHS.contains(&width) }

/// Validate the four OS property values. Current speed/width are required;
/// the maximum is optional and is dropped - never substituted - when it is
/// invalid or inconsistent with the current link.
pub(crate) fn valid_pcie_link(current_speed: u32, current_width: u32, max_speed: u32, max_width: u32) -> Option<PcieLink> {
    if !valid_pcie_speed(current_speed) || !valid_pcie_width(current_width) { return None; }
    let max = (valid_pcie_speed(max_speed) && valid_pcie_width(max_width)
        && (max_speed > current_speed || (max_speed == current_speed && max_width >= current_width)))
        .then_some((max_speed as u8, max_width as u8));
    // A raw 1.0 x1 current link is also the unpopulated property block. Keep
    // it only when a validated higher maximum corroborates a real link.
    if (current_speed, current_width) == (1, 1)
        && !max.is_some_and(|(speed, width)| speed > 1 || width > 1) {
        return None;
    }
    Some(PcieLink {
        current_speed: current_speed as u8,
        current_width: current_width as u8,
        max_speed: max.map(|(speed, _)| speed),
        max_width: max.map(|(_, width)| width),
    })
}

/// Decode one DEVPROP_TYPE_UINT32 property reply. Exactly four bytes of the
/// declared type are required; anything else is a failed read.
fn decode_uint32_property(expected_type: u32, kind: u32, required: u32, actual: u32, bytes: [u8; 4]) -> Option<u32> {
    (kind == expected_type && required == 4 && actual == 4).then(|| u32::from_le_bytes(bytes))
}

/// One adapter's PCIe evidence: a selected link (never max-as-current) or a
/// neutral category explaining why none was usable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PcieAdapterEvidence {
    pub(crate) selection: Option<PcieSelection>,
    pub(crate) reason: &'static str,
}

/// Bounded same-device ancestry walk with the ConfigMgr calls injected, so the
/// topology rules are unit-tested without a real devnode provider. The walk
/// starts at the endpoint devnode, follows parents only, stops at a non-PCI
/// boundary or a loop, and never reads a global device list.
pub(crate) fn collect_pcie_nodes_with(
    endpoint: u32,
    mut read: impl FnMut(u32, u32) -> Result<Option<u32>, ()>,
    mut parent_of: impl FnMut(u32) -> Option<u32>,
) -> (Vec<PcieNodeEvidence>, &'static str) {
    let mut nodes = Vec::new();
    let mut seen = std::collections::HashSet::new();
    seen.insert(endpoint);
    let mut dev_inst = endpoint;
    for depth in 0..=8u8 {
        let value = |read: Result<Option<u32>, ()>| read.ok().flatten();
        let speed = read(dev_inst, 9);
        let width = read(dev_inst, 10);
        let max_speed = read(dev_inst, 11);
        let max_width = read(dev_inst, 12);
        let malformed = [speed, width, max_speed, max_width].iter().any(|value| value == &Err(()));
        let node = PcieNodeEvidence {
            depth,
            kind: if depth == 0 { PcieNodeKind::Endpoint } else { PcieNodeKind::Parent },
            current_speed: value(speed),
            current_width: value(width),
            max_speed: value(max_speed),
            max_width: value(max_width),
            malformed,
        };
        let has_surface = node.current_speed.is_some() || node.max_speed.is_some() || node.malformed;
        if depth > 0 && !has_surface { return (nodes, "non-pci-boundary"); }
        nodes.push(node);
        if depth == 8 { return (nodes, "traversal-limit"); }
        match parent_of(dev_inst) {
            None => return (nodes, "complete"),
            Some(parent) if !seen.insert(parent) => return (nodes, "loop-detected"),
            Some(parent) => dev_inst = parent,
        }
    }
    (nodes, "traversal-limit")
}

/// Read the PCIe link properties of every present real display devnode.
/// Read-only, unelevated ConfigMgr/SetupAPI: no driver handle, IOCTL or setter
/// is used. A PNP identity seen more than once gets no entry; every other
/// adapter keeps its own evidence.
#[cfg(windows)]
pub(crate) fn pcie_links() -> std::collections::HashMap<String, PcieAdapterEvidence> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
    use std::ptr;
    let mut links = std::collections::HashMap::new();
    let handle = unsafe { SetupDiGetClassDevsW(&GUID_DEVCLASS_DISPLAY, ptr::null(), ptr::null_mut(), DIGCF_PRESENT) };
    if handle == -1 { return links; }
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut rows: Vec<(String, PcieAdapterEvidence)> = Vec::new();
    let mut index = 0u32;
    loop {
        let mut info: SP_DEVINFO_DATA = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
        if unsafe { SetupDiEnumDeviceInfo(handle, index, &mut info) } == 0 { break; }
        index += 1;
        let Some(pnp) = instance_id(handle, &info) else { continue; };
        let Some(name) = registry_string(handle, &info, SPDRP_DEVICEDESC) else { continue; };
        if !real_controller(&name, &pnp) { continue; }
        let key = normalize_pnp(&pnp).to_ascii_uppercase();
        *counts.entry(key.clone()).or_default() += 1;
        let (nodes, walk_reason) = collect_pcie_nodes_with(
            info.DevInst,
            read_config_manager_pci_u32,
            |dev_inst| {
                let mut parent = 0u32;
                (unsafe { CM_Get_Parent(&mut parent, dev_inst, 0) } == 0 && parent != 0)
                    .then_some(parent)
            },
        );
        rows.push((key, pcie_adapter_evidence(&nodes, walk_reason)));
    }
    unsafe { SetupDiDestroyDeviceInfoList(handle); }
    for (key, evidence) in rows {
        if counts.get(&key) == Some(&1) {
            links.insert(key, evidence);
        }
    }
    links
}

#[cfg(not(windows))]
pub(crate) fn pcie_links() -> std::collections::HashMap<String, PcieAdapterEvidence> {
    std::collections::HashMap::new()
}

/// One uint32 PCI device property of a devnode. A missing property is None; a
/// present property of the wrong type or size is malformed.
#[cfg(windows)]
fn read_config_manager_pci_u32(dev_inst: u32, pid: u32) -> Result<Option<u32>, ()> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::CM_Get_DevNode_PropertyW;
    let mut property_type = 0u32;
    let mut size = 4u32;
    let mut buffer = [0u8; 4];
    let status = unsafe {
        CM_Get_DevNode_PropertyW(dev_inst, &PCI_DEVICE_PROPERTY(pid), &mut property_type,
            buffer.as_mut_ptr(), &mut size, 0)
    };
    if status != 0 { return Ok(None); }
    if property_type != DEVPROP_TYPE_UINT32 || size != 4 { return Err(()); }
    Ok(Some(u32::from_le_bytes(buffer)))
}

#[cfg(windows)]
const DEVPROP_TYPE_UINT32: u32 = 0x0000_0007;

#[cfg(windows)]
const fn PCI_DEVICE_PROPERTY(pid: u32) -> windows_sys::Win32::Foundation::DEVPROPKEY {
    windows_sys::Win32::Foundation::DEVPROPKEY {
        fmtid: windows_sys::core::GUID {
            data1: 0x3ab22e31, data2: 0x8264, data3: 0x4b4e,
            data4: [0x9a, 0xf5, 0xa8, 0xd2, 0xd8, 0xe3, 0x3e, 0x62],
        },
        pid,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bdf_sources_are_locale_independent_and_fail_closed() {
        let localized = Some("PCI-Bus 3, Gerät 0, Funktion 0");
        assert_eq!(select_bdf(&["PCIROOT(0)#PCI(0300)"], Some(0), None, localized), Some((0, 3, 0)));
        assert_eq!(select_bdf(&["PCIROOT(0)#PCI(0300)#PCI(0000)"], Some(3), None, localized), Some((3, 0, 0)));
        assert_eq!(select_bdf(&["PCIROOT(0)#PCI(0300)#PCI(0201)"], Some(5), Some(0x001e0000), Some("bus 9 device 1 function 0")), Some((5, 2, 1)));
        assert_eq!(select_bdf(&["PCIROOT(0)#PCI(0300)", "PCIROOT(0)#PCI(0400)"], Some(1), Some(0x001e0000), None), None);
        // Behind a bridge, the last segment is 0:0, not the bridge's 3:0.
        assert_eq!(select_bdf(&["PCIROOT(0)#PCI(0300)#PCI(0000)"], Some(0), None, localized), None);
        assert_eq!(select_bdf(&["PCIROOT(0)#PCI(0300)"], None, None, localized), None);
        assert_eq!(select_bdf(&[], Some(3), Some(0x001e0000), localized), Some((3, 30, 0)));
        assert_eq!(select_bdf(&[], Some(3), Some(0x00001e00), localized), None);
        assert_eq!(select_bdf(&[], None, None, Some("PCI bus 1, device 0, function 0")), Some((1, 0, 0)));
        assert_eq!(select_bdf(&[], None, None, Some("bus 0 device 0 function 0")), None);
        assert_eq!(select_bdf(&[], None, None, Some("bus 256 device 0 function 0")), None);
        assert_eq!(select_bdf(&["PCIROOT(0)#PCI(2000)"], Some(1), None, localized), None);
        assert_eq!(select_bdf(&[], Some(1), Some(0x00010008), localized), None);
    }
    #[test]
    fn hardware_and_location_parsing_is_case_insensitive() {
        assert_eq!(parse_hardware_id("PCI\\VEN_10DE&DEV_2684&SUBSYS_146219da&REV_A1"),
            Some((0x10de, 0x2684, Some("146219DA".into()))));
        assert_eq!(parse_location("PCI bus 1, device 0, function 0"), Some((1, 0, 0)));
        assert_eq!(parse_location("bus 3 device 2 function 1"), Some((3, 2, 1)));
        assert!(parse_hardware_id("not a pci id").is_none());
    }
    #[test]
    fn subsystem_tokens_split_into_device_and_vendor_ids() {
        assert_eq!(split_subsys(Some("60011849")), (Some(0x6001), Some(0x1849)));
        assert_eq!(split_subsys(Some("0E3A1DA2")), (Some(0x0E3A), Some(0x1DA2)));
        assert_eq!(split_subsys(Some("88111EAE")), (Some(0x8811), Some(0x1EAE)));
        assert_eq!(split_subsys(Some("88111eae")), (Some(0x8811), Some(0x1EAE)));
        assert_eq!(split_subsys(Some("00000000")), (None, None));
        assert_eq!(split_subsys(None), (None, None));
        assert_eq!(split_subsys(Some("1234")), (None, None));
        assert_eq!(split_subsys(Some("zzzzzzzz")), (None, None));
        assert_eq!(split_subsys(Some("éééé")), (None, None));
    }
    #[test]
    fn vendor_and_filter_helpers_match_the_sysinfo_rules() {
        assert_eq!(vendor_name(0x10de), "nvidia");
        assert_eq!(vendor_name(0x1002), "amd");
        assert!(!real_controller("Microsoft Basic Display Adapter", "PCI\\VEN_8086&DEV_1234"));
        assert!(real_controller("NVIDIA GeForce RTX 4070", "PCI\\VEN_10DE&DEV_2684"));
    }
    #[test]
    fn alias_snapshot_keeps_pci_rows_even_when_the_display_name_looks_generic() {
        assert!(alias_identity_candidate(
            "Microsoft Basic Display Adapter", "PCI\\VEN_8086&DEV_E20B",
        ));
        assert!(alias_identity_candidate("Intel Arc B580", "ROOT\\DISPLAY\\0000"));
        assert!(!alias_identity_candidate("Microsoft Remote Display Adapter", "ROOT\\RDP\\0000"));
        assert!(pnp_matches_pci("PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000", 0x8086, 0xe20b));
        assert!(!pnp_matches_pci("PCI\\VEN_1002&DEV_E20B", 0x8086, 0xe20b));
    }
    fn select_pcie_link(nodes: &[PcieNodeEvidence]) -> Option<PcieSelection> {
        select_pcie_link_with_reason(nodes).0
    }

    fn node(depth: u8, kind: PcieNodeKind, current: Option<(u32, u32)>, max: Option<(u32, u32)>, malformed: bool) -> PcieNodeEvidence {
        PcieNodeEvidence { depth, kind,
            current_speed: current.map(|value| value.0), current_width: current.map(|value| value.1),
            max_speed: max.map(|value| value.0), max_width: max.map(|value| value.1), malformed }
    }

    #[test]
    fn a_gen1x1_endpoint_yields_to_a_wider_attributable_ancestor() {
        let nodes = [
            node(0, PcieNodeKind::Endpoint, Some((1, 1)), Some((1, 1)), false),
            node(1, PcieNodeKind::Parent, Some((4, 8)), Some((4, 16)), false),
        ];
        let selection = select_pcie_link(&nodes).unwrap();
        assert_eq!((selection.link.current_speed, selection.link.current_width), (4, 8));
        assert_eq!(selection.source, PcieNodeKind::Parent);
        assert_eq!(selection.source.source(), "parent");
        assert_eq!((selection.link.max_speed, selection.link.max_width), (Some(4), Some(16)));
        // A plausible endpoint is never replaced by an ancestor.
        let endpoint_wins = select_pcie_link(&[
            node(0, PcieNodeKind::Endpoint, Some((3, 16)), Some((4, 16)), false),
            node(1, PcieNodeKind::Parent, Some((5, 16)), Some((5, 16)), false),
        ]).unwrap();
        assert_eq!((endpoint_wins.link.current_speed, endpoint_wins.source), (3, PcieNodeKind::Endpoint));
        // Absent endpoint, valid ancestor: labelled fallback.
        let ancestor_only = select_pcie_link(&[
            node(0, PcieNodeKind::Endpoint, None, None, false),
            node(1, PcieNodeKind::Parent, Some((4, 16)), Some((4, 16)), false),
        ]).unwrap();
        assert_eq!((ancestor_only.link.current_speed, ancestor_only.source), (4, PcieNodeKind::Parent));
    }

    #[test]
    fn a_maximum_alone_is_never_reported_as_current() {
        assert_eq!(select_pcie_link(&[node(0, PcieNodeKind::Endpoint, None, Some((4, 16)), false)]), None);
        assert_eq!(select_pcie_link(&[node(0, PcieNodeKind::Endpoint, Some((1, 1)), Some((4, 16)), false)])
            .unwrap().reason, Some("uncorroborated-gen1x1"));
        assert_eq!(select_pcie_link(&[node(0, PcieNodeKind::Endpoint, None, None, true)]), None);
        // The raw all-default 1x1 block is not a link either; its reason is
        // the uncorroborated Gen1 x1 reading, never max-only or a walk stop.
        let raw = node(0, PcieNodeKind::Endpoint, Some((1, 1)), Some((1, 1)), false);
        assert_eq!(select_pcie_link(&[raw]), None);
        assert_eq!(select_pcie_link_with_reason(&[raw]), (None, Some("uncorroborated-gen1x1")));
        let raw_without_max = node(0, PcieNodeKind::Endpoint, Some((1, 1)), None, false);
        assert_eq!(select_pcie_link_with_reason(&[raw_without_max]), (None, Some("uncorroborated-gen1x1")));
    }

    #[test]
    fn the_ancestry_walk_is_bounded_same_device_and_stops_at_boundaries() {
        let mut reads = std::collections::HashMap::new();
        reads.insert((2u32, 9u32), Ok(Some(4u32)));
        reads.insert((2u32, 10u32), Ok(Some(8u32)));
        reads.insert((3u32, 9u32), Ok(Some(4u32)));
        reads.insert((3u32, 10u32), Ok(Some(8u32)));
        let read = |dev: u32, pid: u32| reads.get(&(dev, pid)).cloned().unwrap_or(Ok(None));
        let (nodes, reason) = collect_pcie_nodes_with(2, read, |dev| Some(dev + 1));
        assert_eq!(reason, "non-pci-boundary", "an ancestor with no PCI surface ends the walk");
        assert_eq!(nodes.len(), 2, "endpoint plus the one usable parent");
        assert_eq!(nodes[0].kind, PcieNodeKind::Endpoint);
        let (nodes, reason) = collect_pcie_nodes_with(2, read, |_| None);
        assert_eq!((nodes.len(), reason), (1, "complete"));
        let (_, reason) = collect_pcie_nodes_with(2, |_, _| Ok(Some(4)), |dev| Some(if dev == 2 { 3 } else { 2 }));
        assert_eq!(reason, "loop-detected", "a parent cycle is never followed forever");
        let (nodes, reason) = collect_pcie_nodes_with(2, |_, _| Ok(Some(4)), |dev| Some(dev + 1));
        assert_eq!((nodes.len(), reason), (9, "traversal-limit"), "the chain is capped at 8 ancestors");
    }

    #[test]
    fn a_raw_gen1x1_endpoint_with_an_empty_parent_reports_uncorroborated_gen1x1() {
        // The live B580 shape: the present endpoint reports the raw 1x1
        // block (current and maximum) and the immediate parent switch port
        // reports no PCI link properties, ending the walk at a boundary.
        let mut reads = std::collections::HashMap::new();
        for pid in 9..=12u32 { reads.insert((1u32, pid), Ok(Some(1u32))); }
        let read = |dev: u32, pid: u32| reads.get(&(dev, pid)).cloned().unwrap_or(Ok(None));
        let (nodes, walk_reason) = collect_pcie_nodes_with(1, read, |dev| (dev == 1).then_some(2));
        assert_eq!(walk_reason, "non-pci-boundary", "the empty parent ends the walk");
        assert_eq!(nodes.len(), 1, "the empty parent is not part of the evidence");
        assert_eq!(select_pcie_link(&nodes), None, "a raw 1x1 block is never a confirmed link");
        let evidence = pcie_adapter_evidence(&nodes, walk_reason);
        assert_eq!(evidence.selection, None);
        assert_eq!(evidence.reason, "uncorroborated-gen1x1");
        assert_ne!(evidence.reason, "non-pci-boundary");
    }

    #[test]
    fn an_endpoint_link_is_used_even_when_the_parent_reports_no_pci_link() {
        let mut reads = std::collections::HashMap::new();
        for (pid, value) in [(9u32, 4u32), (10, 8), (11, 4), (12, 16)] {
            reads.insert((1u32, pid), Ok(Some(value)));
        }
        let read = |dev: u32, pid: u32| reads.get(&(dev, pid)).cloned().unwrap_or(Ok(None));
        let (nodes, walk_reason) = collect_pcie_nodes_with(1, read, |dev| (dev == 1).then_some(2));
        assert_eq!(walk_reason, "non-pci-boundary");
        let evidence = pcie_adapter_evidence(&nodes, walk_reason);
        let selection = evidence.selection.expect("the endpoint link is selected");
        assert_eq!(selection.reason, None);
        assert_eq!(selection.source, PcieNodeKind::Endpoint);
        assert_eq!(selection.source.source(), "endpoint");
        assert_eq!((selection.link.current_speed, selection.link.current_width), (4, 8));
        assert_eq!((selection.link.max_speed, selection.link.max_width), (Some(4), Some(16)));
    }

    #[test]
    fn a_node_level_reason_wins_over_the_walk_boundary_when_no_link_is_selected() {
        // max-only endpoint + empty parent: current is never borrowed from max.
        let mut reads = std::collections::HashMap::new();
        reads.insert((1u32, 11u32), Ok(Some(4u32)));
        reads.insert((1u32, 12u32), Ok(Some(16u32)));
        let read = |dev: u32, pid: u32| reads.get(&(dev, pid)).cloned().unwrap_or(Ok(None));
        let (nodes, walk_reason) = collect_pcie_nodes_with(1, read, |dev| (dev == 1).then_some(2));
        assert_eq!(walk_reason, "non-pci-boundary");
        let evidence = pcie_adapter_evidence(&nodes, walk_reason);
        assert_eq!(evidence.selection, None, "a maximum is never presented as current");
        assert_eq!(evidence.reason, "max-only");
        // A malformed endpoint property + empty parent stays invalid, not a boundary.
        let (nodes, walk_reason) = collect_pcie_nodes_with(1, |dev, pid| {
            if dev == 1 && pid == 9 { Err(()) } else { Ok(None) }
        }, |dev| (dev == 1).then_some(2));
        assert_eq!(walk_reason, "non-pci-boundary");
        let evidence = pcie_adapter_evidence(&nodes, walk_reason);
        assert_eq!(evidence.selection, None);
        assert_eq!(evidence.reason, "invalid-type-or-size");
    }

    #[test]
    fn pcie_link_validates_speed_generation_and_width_boundaries() {
        for speed in 1..=6u32 {
            let link = valid_pcie_link(speed, 16, speed, 16).expect("generation is valid");
            assert_eq!((link.current_speed as u32, link.current_width as u32), (speed, 16));
        }
        for width in [1u32, 2, 4, 8, 12, 16, 32] {
            assert_eq!(valid_pcie_link(4, width, 4, width).map(|link| link.current_width as u32), Some(width));
        }
        for (speed, width) in [(0u32, 16u32), (7, 16), (4, 0), (4, 3), (4, 5), (4, 64)] {
            assert_eq!(valid_pcie_link(speed, width, 6, 32), None, "{speed}/{width}");
        }
    }

    #[test]
    fn pcie_link_keeps_current_and_max_separate_and_drops_inconsistent_max() {
        let separate = valid_pcie_link(4, 8, 4, 16).unwrap();
        assert_eq!((separate.current_speed, separate.current_width), (4, 8));
        assert_eq!((separate.max_speed, separate.max_width), (Some(4), Some(16)));
        let upgraded = valid_pcie_link(3, 8, 4, 16).unwrap();
        assert_eq!((upgraded.current_speed, upgraded.current_width), (3, 8), "max is never the current link");
        assert_eq!(valid_pcie_link(1, 1, 1, 1), None, "the unpopulated all-default block is not a link");
        assert_eq!(valid_pcie_link(1, 1, 0, 0), None, "1.0 x1 without a corroborating maximum is unknown");
        let corroborated = valid_pcie_link(1, 1, 4, 16).unwrap();
        assert_eq!((corroborated.current_speed, corroborated.current_width, corroborated.max_speed), (1, 1, Some(4)),
            "a plausible 1.0 x1 link is kept only when a higher validated maximum corroborates it");
        let invalid_max = valid_pcie_link(4, 8, 0, 0).unwrap();
        assert_eq!((invalid_max.max_speed, invalid_max.max_width), (None, None));
        let lower_max = valid_pcie_link(5, 16, 4, 16).unwrap();
        assert_eq!(lower_max.max_speed, None, "an inconsistent maximum is dropped, not shown");
        let narrower_max = valid_pcie_link(4, 16, 4, 8).unwrap();
        assert_eq!(narrower_max.max_width, None);
        assert_eq!(valid_pcie_link(4, 8, 4, 8).unwrap().max_width, Some(8));
    }

    #[test]
    fn pcie_uint32_property_requires_the_declared_type_and_exact_four_bytes() {
        const UINT32: u32 = 0x0000_0007;
        assert_eq!(decode_uint32_property(UINT32, UINT32, 4, 4, 0x0008_0410u32.to_le_bytes()), Some(0x0008_0410));
        assert_eq!(decode_uint32_property(UINT32, 0x0000_0012, 4, 4, [1, 0, 0, 0]), None);
        assert_eq!(decode_uint32_property(UINT32, UINT32, 8, 8, [1, 0, 0, 0]), None);
        assert_eq!(decode_uint32_property(UINT32, UINT32, 4, 2, [1, 0, 0, 0]), None);
    }

    #[test]
    #[ignore = "live read-only SetupAPI/ConfigMgr PCIe link enumeration"]
    fn live_pcie_links_when_requested() {
        for (key, evidence) in pcie_links() {
            eprintln!("{key}: selection={:?} reason={}", evidence.selection, evidence.reason);
        }
    }

    #[test]
    #[ignore = "live read-only SetupAPI/registry display enumeration"]
    fn live_enumeration_when_requested() {
        for adapter in enumerate() {
            eprintln!("{}", serde_json::to_string(&adapter).unwrap());
        }
    }
}
