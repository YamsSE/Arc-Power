//! Minimal Level Zero Sysman binding (ze_loader.dll): BDF-matched device
//! selection, sustained/burst limits, and the legacy frequency-domain
//! voltage-target sequence used by Alchemist undervolt.
use super::sysman_power::{PowerLimits, SysmanPower};
use super::sysman_voltage::{SysmanVoltage, VoltageCapabilities, VoltageReading};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr;

type Handle = *mut c_void;
type ZeResult = u32;
type InitFn = unsafe extern "system" fn(u32) -> ZeResult;
type DriverGetFn = unsafe extern "system" fn(*mut u32, *mut Handle) -> ZeResult;
type DeviceGetFn = unsafe extern "system" fn(Handle, *mut u32, *mut Handle) -> ZeResult;
type PciGetFn = unsafe extern "system" fn(Handle, *mut PciProperties) -> ZeResult;
type EnumPowerFn = unsafe extern "system" fn(Handle, *mut u32, *mut Handle) -> ZeResult;
type PowerGetFn = unsafe extern "system" fn(Handle, *mut PowerSustained, *mut PowerBurst, *mut PowerPeak) -> ZeResult;
type PowerSetFn = unsafe extern "system" fn(Handle, *mut PowerSustained, *mut PowerBurst, *mut PowerPeak) -> ZeResult;
type EnumFreqFn = unsafe extern "system" fn(Handle, *mut u32, *mut Handle) -> ZeResult;
type FreqPropsFn = unsafe extern "system" fn(Handle, *mut FrequencyProperties) -> ZeResult;
type FreqStateFn = unsafe extern "system" fn(Handle, *mut FrequencyState) -> ZeResult;
type FreqCapsFn = unsafe extern "system" fn(Handle, *mut FrequencyCaps) -> ZeResult;
type FreqOcGetVoltageFn = unsafe extern "system" fn(Handle, *mut f64, *mut f64) -> ZeResult;
type FreqOcSetVoltageFn = unsafe extern "system" fn(Handle, f64, f64) -> ZeResult;
type FreqOcSetModeFn = unsafe extern "system" fn(Handle, u32) -> ZeResult;
type FreqOcSetFreqFn = unsafe extern "system" fn(Handle, f64) -> ZeResult;
type DeviceWaiverFn = unsafe extern "system" fn(Handle) -> ZeResult;
type DeviceStateFn = unsafe extern "system" fn(Handle, *mut DeviceStateRaw) -> ZeResult;
type EnumMemoryFn = unsafe extern "system" fn(Handle, *mut u32, *mut Handle) -> ZeResult;
type MemoryGetFn = unsafe extern "system" fn(Handle, *mut MemoryStateRaw) -> ZeResult;
type PciStateFn = unsafe extern "C" fn(Handle, *mut PciStateRaw) -> ZeResult;

const SUCCESS: ZeResult = 0;
const ERROR_NOT_AVAILABLE: ZeResult = 0x7800_0009;
const ERROR_DEVICE_LOST: ZeResult = 0x7000_0001;
const ERROR_DEVICE_REQUIRES_RESET: ZeResult = 0x7000_0006;
const ERROR_UNSUPPORTED_VERSION: ZeResult = 0x7800_0002;
const ERROR_UNSUPPORTED_FEATURE: ZeResult = 0x7800_0003;
const ERROR_UNSUPPORTED_SIZE: ZeResult = 0x7800_0009;
const ERROR_INVALID_ENUMERATION: ZeResult = 0x7800_000c;
const ERROR_UNSUPPORTED_ENUMERATION: ZeResult = 0x7800_000d;
const ERROR_SYSMAN_NOT_AVAILABLE: ZeResult = 0x7001_0001;

/// Canonical Level Zero results used by the new PCI-state read. These are
/// deliberately fresh names: the legacy constants above include a mislabeled
/// 0x78000009 and must not be reused for this surface.
const ZE_ERROR_UNSUPPORTED_VERSION: ZeResult = 0x7800_0002;
const ZE_ERROR_UNSUPPORTED_FEATURE: ZeResult = 0x7800_0003;
const ZE_ERROR_UNSUPPORTED_SIZE: ZeResult = 0x7800_0009;
const ZE_ERROR_UNSUPPORTED_ENUMERATION: ZeResult = 0x7800_000d;
const ZE_ERROR_NOT_AVAILABLE: ZeResult = 0x7001_0001;
const ZE_ERROR_INSUFFICIENT_PERMISSIONS: ZeResult = 0x7001_0000;
const ZE_ERROR_DEVICE_IN_LOW_POWER_STATE: ZeResult = 0x7000_0007;
const ZE_ERROR_DEPENDENCY_UNAVAILABLE: ZeResult = 0x7002_0000;
const ZE_ERROR_DEVICE_LOST: ZeResult = 0x7000_0001;
const ZE_ERROR_DEVICE_REQUIRES_RESET: ZeResult = 0x7000_0006;

/// `ZES_STRUCTURE_TYPE_PCI_STATE` from the official Level Zero `zes_api.h`.
const ZES_STRUCTURE_TYPE_PCI_STATE: u32 = 0x17;

/// Why a read-only Sysman health read did not produce a value. Only
/// `UnsupportedInterface` degrades the lane without invalidating the run: the
/// driver does not implement the queried interface. A `DeviceFault` is real
/// hardware evidence, and a `ReadFailure` is a real inability to verify.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SysmanErrorClass { UnsupportedInterface, DeviceFault, ReadFailure }
impl SysmanErrorClass {
    pub fn as_str(self) -> &'static str {
        match self { Self::UnsupportedInterface => "unsupported", Self::DeviceFault => "fault", Self::ReadFailure => "error" }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SysmanReadError { pub class: SysmanErrorClass, pub status: Option<u32>, pub detail: String }
impl SysmanReadError {
    fn unsupported(detail: impl Into<String>) -> Self {
        Self { class: SysmanErrorClass::UnsupportedInterface, status: None, detail: detail.into() }
    }
    fn read(detail: impl Into<String>) -> Self {
        Self { class: SysmanErrorClass::ReadFailure, status: None, detail: detail.into() }
    }
    fn from_status(operation: &str, status: u32) -> Self {
        Self { class: classify_sysman_status(status), status: Some(status),
            detail: format!("{operation} failed (0x{status:08x})") }
    }
}
impl std::fmt::Display for SysmanReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "{}", self.detail) }
}

/// Classify a Level Zero result. 0x78000003 is the value the live 32.0.101.9261
/// driver returned for `zesDeviceGetState`; current headers name it
/// ZE_RESULT_ERROR_UNSUPPORTED_FEATURE, while older headers called it
/// UNSUPPORTED_VERSION. Both are the same "this driver does not implement the
/// interface" class, along with unsupported size/enumeration and Sysman not
/// available. Device-lost/reset results stay genuine faults.
pub fn classify_sysman_status(status: u32) -> SysmanErrorClass {
    match status {
        ERROR_UNSUPPORTED_VERSION | ERROR_UNSUPPORTED_FEATURE | ERROR_UNSUPPORTED_SIZE
        | ERROR_INVALID_ENUMERATION | ERROR_UNSUPPORTED_ENUMERATION | ERROR_SYSMAN_NOT_AVAILABLE =>
            SysmanErrorClass::UnsupportedInterface,
        ERROR_DEVICE_LOST | ERROR_DEVICE_REQUIRES_RESET => SysmanErrorClass::DeviceFault,
        _ => SysmanErrorClass::ReadFailure,
    }
}

/// Fresh error classification for the read-only PCI-state surface. It does not
/// reuse the legacy `ERROR_*` constants above (one of which is mislabeled).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PciStateErrorKind {
    MissingSymbol, Unsupported, NotAvailable, Permission, LowPower,
    Dependency, DeviceFault, DriverError, InvalidState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PciStateError {
    pub kind: PciStateErrorKind,
    pub status: Option<u32>,
    pub detail: String,
}

impl PciStateError {
    fn invalid(detail: impl Into<String>) -> Self {
        Self { kind: PciStateErrorKind::InvalidState, status: None, detail: detail.into() }
    }
    pub(crate) fn missing_symbol() -> Self {
        Self { kind: PciStateErrorKind::MissingSymbol, status: None,
            detail: "zesDevicePciGetState is unavailable".into() }
    }
    fn from_status(status: ZeResult) -> Self {
        let kind = match status {
            ZE_ERROR_UNSUPPORTED_VERSION | ZE_ERROR_UNSUPPORTED_FEATURE
            | ZE_ERROR_UNSUPPORTED_SIZE | ZE_ERROR_UNSUPPORTED_ENUMERATION => PciStateErrorKind::Unsupported,
            ZE_ERROR_NOT_AVAILABLE => PciStateErrorKind::NotAvailable,
            ZE_ERROR_INSUFFICIENT_PERMISSIONS => PciStateErrorKind::Permission,
            ZE_ERROR_DEVICE_IN_LOW_POWER_STATE => PciStateErrorKind::LowPower,
            ZE_ERROR_DEPENDENCY_UNAVAILABLE => PciStateErrorKind::Dependency,
            ZE_ERROR_DEVICE_LOST | ZE_ERROR_DEVICE_REQUIRES_RESET => PciStateErrorKind::DeviceFault,
            _ => PciStateErrorKind::DriverError,
        };
        Self { kind, status: Some(status), detail: format!("zesDevicePciGetState failed (0x{status:08x})") }
    }
}

/// The validated output of one `zesDevicePciGetState` call. `maxBandwidth` is
/// deliberately not represented: it is never used as generation or width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PciStateReading {
    pub status: u32,
    pub quality_issues: u32,
    pub stability_issues: u32,
    pub gen: i32,
    pub width: i32,
}

/// Validate one echoed PCI-state struct. Structural errors (foreign stype,
/// unknown status/flags, or a speed value below -1) never become a reading.
/// The flags' consistency with status is interpreted by the caller so a
/// successful contradictory-flag answer can be reported as unknown/not shown.
fn validated_pci_state(raw: &PciStateRaw) -> Result<PciStateReading, PciStateError> {
    if raw.stype != ZES_STRUCTURE_TYPE_PCI_STATE {
        return Err(PciStateError::invalid(format!(
            "zesDevicePciGetState did not echo the PCI-state structure (stype=0x{:08x})", raw.stype)));
    }
    if !(0..=4).contains(&raw.status) {
        return Err(PciStateError::invalid(format!(
            "zesDevicePciGetState returned an unknown PCI link status ({})", raw.status)));
    }
    if raw.quality_issues & !0b11 != 0 {
        return Err(PciStateError::invalid(format!(
            "zesDevicePciGetState returned unknown quality-issue flags (0x{:08x})", raw.quality_issues)));
    }
    if raw.stability_issues & !0b1 != 0 {
        return Err(PciStateError::invalid(format!(
            "zesDevicePciGetState returned unknown stability-issue flags (0x{:08x})", raw.stability_issues)));
    }
    if raw.speed.gen < -1 || raw.speed.width < -1 {
        return Err(PciStateError::invalid(
            "zesDevicePciGetState returned a negative speed value below -1"));
    }
    Ok(PciStateReading {
        status: raw.status as u32,
        quality_issues: raw.quality_issues,
        stability_issues: raw.stability_issues,
        gen: raw.speed.gen,
        width: raw.speed.width,
    })
}

/// Header semantics: issue flags are only meaningful for their matching status
/// and are zero otherwise. A mismatch is reported as inconsistent, never as a
/// link value and never as a successful `good` link.
pub(crate) fn pci_status_flags_consistent(status: u32, quality: u32, stability: u32) -> bool {
    match status {
        0 | 1 | 4 => quality == 0 && stability == 0,
        2 => stability == 0,
        3 => quality == 0,
        _ => false,
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PowerSustained { enabled: u8, power: i32, interval: i32 }
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PowerBurst { enabled: u8, power: i32 }
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PowerPeak { power_ac: i32, power_dc: i32 }
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PciAddress { domain: u32, bus: u32, device: u32, function: u32 }
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PciSpeed { gen: i32, width: i32, max_bandwidth: i64 }
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PciProperties {
    stype: u32, next: *mut c_void, address: PciAddress, max_speed: PciSpeed,
    have_bandwidth_counters: u8, have_packet_counters: u8, have_replay_counters: u8,
}
/// `zes_pci_state_t` per the official Level Zero `zes_api.h`. On Windows
/// x64: sizeof 48, align 8; stype@0, pNext@8, status@16, qualityIssues@20,
/// stabilityIssues@24, speed@32 (gen@32, width@36, maxBandwidth@40).
/// The field order was taken from the official header, not inferred.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PciStateRaw {
    stype: u32,
    next: *mut c_void,
    status: i32,
    quality_issues: u32,
    stability_issues: u32,
    speed: PciSpeed,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DeviceStateRaw {
    stype: u32, next: *mut c_void, reset: u32, repaired: u8,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MemoryStateRaw {
    stype: u32, next: *mut c_void, health: u32, free: usize, size: usize,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FrequencyProperties {
    stype: u32, next: *mut c_void, r#type: u32, on_subdevice: u8, subdevice_id: u32,
    can_control: u8, is_throttle_event_supported: u8, min: f64, max: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FrequencyCaps {
    stype: u32, next: *mut c_void, is_oc_supported: u8,
    max_factory_default_frequency: f64, max_factory_default_voltage: f64,
    max_oc_frequency: f64, min_oc_voltage_offset: f64, max_oc_voltage_offset: f64,
    max_oc_voltage: f64, is_tj_max_supported: u8, is_icc_max_supported: u8,
    is_high_volt_mode_capable: u8, is_high_volt_mode_enabled: u8,
    is_extended_mode_supported: u8, is_fixed_mode_supported: u8,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FrequencyState {
    stype: u32, next: *mut c_void, current_voltage: f64, request: f64,
    tdp: f64, efficient: f64, actual: f64, throttle_reasons: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bdf { pub domain: u32, pub bus: u32, pub device: u32, pub function: u32 }

struct Library(usize);
impl Library {
    fn load(path: &Path) -> Result<Self, String> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        wide.push(0);
        let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
        if handle.is_null() { return Err(format!("could not load {}", path.display())); }
        Ok(Self(handle as usize))
    }
    unsafe fn symbol<T: Copy>(&self, name: &str) -> Option<T> {
        use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
        let address = unsafe { GetProcAddress(self.0 as _, format!("{name}\0").as_ptr()) }?;
        Some(unsafe { std::mem::transmute_copy::<usize, T>(&(address as usize)) })
    }
}
impl Drop for Library {
    fn drop(&mut self) { unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0 as _); } }
}

struct Functions {
    init: InitFn, driver_get: DriverGetFn, device_get: DeviceGetFn,
    pci_get: PciGetFn, enum_power: Option<EnumPowerFn>, power_get: Option<PowerGetFn>,
    power_set: Option<PowerSetFn>,
    enum_freq: Option<EnumFreqFn>, freq_props: Option<FreqPropsFn>, freq_state: Option<FreqStateFn>,
    freq_caps: Option<FreqCapsFn>, oc_get_voltage: Option<FreqOcGetVoltageFn>,
    oc_set_voltage: Option<FreqOcSetVoltageFn>, oc_set_mode: Option<FreqOcSetModeFn>,
    oc_set_freq: Option<FreqOcSetFreqFn>, device_waiver: Option<DeviceWaiverFn>,
    device_state: Option<DeviceStateFn>, enum_memory: Option<EnumMemoryFn>, memory_get: Option<MemoryGetFn>,
    pci_state: Option<PciStateFn>,
}
struct Device {
    handle: Handle,
    bdf: Option<Bdf>,
    power: Option<Handle>,
    freq: Option<Handle>,
    freq_max: f64,
    pci_max: Option<PciSpeed>,
}

pub struct SysmanSession {
    _library: Library,
    functions: Functions,
    devices: Vec<Device>,
    unreadable_bdf: usize,
}

fn unique_device_index(devices: &[Device], bdf: Bdf) -> Option<usize> {
    let mut matches = devices.iter().enumerate().filter(|(_, device)| device.bdf == Some(bdf));
    let (index, _) = matches.next()?;
    if matches.next().is_some() { return None; }
    Some(index)
}

impl SysmanSession {
    /// Load Level Zero Sysman.
    ///
    /// Gated inside the module (never at the call site): when the SetupAPI
    /// display inventory is non-empty and proves there is no Intel adapter,
    /// `zesInit` can never succeed here, so nothing may be located or loaded.
    /// `Allowed` and `PerAdapter` (including a hybrid Intel+AMD box) keep the
    /// historical behaviour, so the Intel stability lane is untouched.
    pub fn load() -> Result<Self, String> {
        Self::load_with(super::gpu_devices::os_display_vendors().as_deref(), locate_loader, Self::load_from)
    }

    /// Injectable form of [`load`] so the vendor gate is pinned without a
    /// loader DLL on disk: the tests count `locate` and `load`.
    pub(crate) fn load_with(
        vendors: Option<&[u16]>,
        locate: impl FnOnce() -> Option<PathBuf>,
        load: impl FnOnce(&Path) -> Result<Self, String>,
    ) -> Result<Self, String> {
        if super::gpu_devices::read_gate(vendors) == super::gpu_devices::IgclReadGate::NoIntelAdapter {
            return Err("Level Zero Sysman is not initialised on a display inventory with no Intel adapter".into());
        }
        let path = locate().ok_or("ze_loader.dll was not found")?;
        load(&path)
    }

    /// Load the PCI-only Sysman view. The same vendor gate applies; unlike
    /// `load`, no power or frequency domain is enumerated or required.
    pub fn load_pci() -> Result<Self, String> {
        Self::load_pci_with(super::gpu_devices::os_display_vendors().as_deref(),
            locate_loader, Self::load_pci_from)
    }

    pub(crate) fn load_pci_with(
        vendors: Option<&[u16]>,
        locate: impl FnOnce() -> Option<PathBuf>,
        load: impl FnOnce(&Path) -> Result<Self, String>,
    ) -> Result<Self, String> {
        if super::gpu_devices::read_gate(vendors) == super::gpu_devices::IgclReadGate::NoIntelAdapter {
            return Err("Level Zero Sysman is not initialised on a display inventory with no Intel adapter".into());
        }
        let path = locate().ok_or("ze_loader.dll was not found")?;
        load(&path)
    }

    /// Raw loader for an explicit DLL path. Prefer [`load`], which applies the
    /// process-wide vendor gate before anything here runs.
    ///
    /// Private on purpose: this is the only path to `zesInit` that bypasses
    /// the vendor gate, so nothing outside this module (including the
    /// injectable `load_with` tests) may call or name it.
    fn load_from(path: &Path) -> Result<Self, String> {
        Self::load_from_mode(path, false)
    }

    /// PCI-only loader: it performs the same init/driver/device enumeration
    /// and only `zesDevicePciGetProperties` per handle. It never calls power
    /// or frequency enumeration, so a device without those domains still
    /// counts for the uniqueness check.
    fn load_pci_from(path: &Path) -> Result<Self, String> {
        Self::load_from_mode(path, true)
    }

    fn load_from_mode(path: &Path, pci_only: bool) -> Result<Self, String> {
        let library = Library::load(path)?;
        let functions = unsafe { Functions {
            init: library.symbol("zesInit").ok_or("missing zesInit")?,
            driver_get: library.symbol("zesDriverGet").ok_or("missing zesDriverGet")?,
            device_get: library.symbol("zesDeviceGet").ok_or("missing zesDeviceGet")?,
            pci_get: library.symbol("zesDevicePciGetProperties").ok_or("missing zesDevicePciGetProperties")?,
            enum_power: library.symbol("zesDeviceEnumPowerDomains"),
            power_get: library.symbol("zesPowerGetLimits"),
            power_set: library.symbol("zesPowerSetLimits"),
            enum_freq: library.symbol("zesDeviceEnumFrequencyDomains"),
            freq_props: library.symbol("zesFrequencyGetProperties"),
            freq_state: library.symbol("zesFrequencyGetState"),
            freq_caps: library.symbol("zesFrequencyOcGetCapabilities"),
            oc_get_voltage: library.symbol("zesFrequencyOcGetVoltageTarget"),
            oc_set_voltage: library.symbol("zesFrequencyOcSetVoltageTarget"),
            oc_set_mode: library.symbol("zesFrequencyOcSetMode"),
            oc_set_freq: library.symbol("zesFrequencyOcSetFrequencyTarget"),
            device_waiver: library.symbol("zesDeviceSetOverclockWaiver"),
            device_state: library.symbol("zesDeviceGetState"),
            enum_memory: library.symbol("zesDeviceEnumMemoryModules"),
            memory_get: library.symbol("zesMemoryGetState"),
            pci_state: library.symbol("zesDevicePciGetState"),
        } };
        if !pci_only {
            if functions.enum_power.is_none() { return Err("missing zesDeviceEnumPowerDomains".into()); }
            if functions.power_get.is_none() { return Err("missing zesPowerGetLimits".into()); }
            if functions.power_set.is_none() { return Err("missing zesPowerSetLimits".into()); }
        }
        if unsafe { (functions.init)(0) } != SUCCESS { return Err("zesInit failed".into()); }
        let mut driver_count = 0u32;
        if unsafe { (functions.driver_get)(&mut driver_count, ptr::null_mut()) } != SUCCESS || driver_count == 0 {
            return Err("no Level Zero Sysman drivers".into());
        }
        let mut drivers = vec![ptr::null_mut(); driver_count as usize];
        if unsafe { (functions.driver_get)(&mut driver_count, drivers.as_mut_ptr()) } != SUCCESS {
            return Err("zesDriverGet failed".into());
        }
        let mut devices = Vec::new();
        let mut unreadable_bdf = 0usize;
        for driver in drivers.into_iter().take(driver_count as usize) {
            let mut count = 0u32;
            if unsafe { (functions.device_get)(driver, &mut count, ptr::null_mut()) } != SUCCESS || count == 0 { continue; }
            let mut handles = vec![ptr::null_mut(); count as usize];
            if unsafe { (functions.device_get)(driver, &mut count, handles.as_mut_ptr()) } != SUCCESS { continue; }
            for handle in handles.into_iter().take(count as usize) {
                if handle.is_null() { continue; }
                let mut properties = PciProperties::default();
                properties.stype = 2; // ZES_STRUCTURE_TYPE_PCI_PROPERTIES
                let (bdf, pci_max) = if unsafe { (functions.pci_get)(handle, &mut properties) } == SUCCESS {
                    (Some(Bdf { domain: properties.address.domain, bus: properties.address.bus,
                        device: properties.address.device, function: properties.address.function }),
                     Some(properties.max_speed))
                } else { (None, None) };
                if pci_only {
                    if bdf.is_none() { unreadable_bdf += 1; continue; }
                    devices.push(Device { handle, bdf, power: None, freq: None, freq_max: 0.0, pci_max });
                    continue;
                }
                let power = usable_power_domain(&functions, handle);
                let (freq, freq_max) = gpu_frequency_domain(&functions, handle);
                if power.is_some() || freq.is_some() {
                    devices.push(Device { handle, bdf, power, freq, freq_max, pci_max });
                }
            }
        }
        if devices.is_empty() {
            return Err(if pci_only { "no usable Sysman PCI device".into() }
                else { "no usable Sysman power or frequency domain".into() });
        }
        Ok(Self { _library: library, functions, devices, unreadable_bdf })
    }

    pub fn device(&mut self, bdf: Bdf) -> Option<SysmanDevice<'_>> {
        let index = unique_device_index(&self.devices, bdf)?;
        Some(SysmanDevice { session: self, index })
    }

    /// Resolve one Sysman device by physical BDF. A trusted explicit domain
    /// requires the full address; when the OS BDF has no domain (the normal
    /// Windows case) exactly one match across all domains is required and its
    /// reported domain is used. Zero matches, duplicates, an all-zero address
    /// or any unreadable BDF fail closed.
    pub(crate) fn resolve_pci_device_index(
        &self, domain: Option<u32>, bus: u32, device: u32, function: u32,
    ) -> Result<usize, &'static str> {
        unique_pci_device_index(&self.devices, self.unreadable_bdf, domain, bus, device, function)
    }

    pub(crate) fn device_bdf(&self, index: usize) -> Option<Bdf> {
        self.devices.get(index).and_then(|device| device.bdf)
    }

    pub(crate) fn device_at(&mut self, index: usize) -> Option<SysmanDevice<'_>> {
        if index < self.devices.len() {
            Some(SysmanDevice { session: self, index })
        } else { None }
    }
}


/// Unique physical BDF lookup used by the one-shot query. It never assumes
/// domain 0: without a trusted domain, the bus/device/function must match
/// exactly one enumerated Sysman device across every domain. Any duplicate,
/// zero address or unreadable BDF fails closed.
fn unique_pci_device_index(
    devices: &[Device], unreadable_bdf: usize,
    domain: Option<u32>, bus: u32, device: u32, function: u32,
) -> Result<usize, &'static str> {
    if unreadable_bdf > 0 { return Err("device-not-unique"); }
    // A missing or all-zero row cannot be identified, so uniqueness across
    // the whole enumeration is unproven even when another row matches.
    if devices.iter().any(|entry| match entry.bdf {
        None => true,
        Some(bdf) => bdf.bus == 0 && bdf.device == 0 && bdf.function == 0,
    }) { return Err("device-not-unique"); }
    if bus == 0 && device == 0 && function == 0 { return Err("device-not-unique"); }
    let mut matches = devices.iter().enumerate().filter(|(_, entry)| {
        let Some(bdf) = entry.bdf else { return false; };
        match domain {
            Some(value) => bdf.domain == value && bdf.bus == bus
                && bdf.device == device && bdf.function == function,
            None => bdf.bus == bus && bdf.device == device && bdf.function == function,
        }
    });
    let (index, _) = matches.next().ok_or("device-not-unique")?;
    if matches.next().is_some() { return Err("device-not-unique"); }
    Ok(index)
}

fn usable_power_domain(functions: &Functions, handle: Handle) -> Option<Handle> {
    let (Some(enum_power), Some(power_get)) = (functions.enum_power, functions.power_get) else {
        return None;
    };
    let mut power_count = 0u32;
    if unsafe { enum_power(handle, &mut power_count, ptr::null_mut()) } != SUCCESS || power_count == 0 {
        return None;
    }
    let mut handles = vec![ptr::null_mut(); power_count as usize];
    if unsafe { enum_power(handle, &mut power_count, handles.as_mut_ptr()) } != SUCCESS {
        return None;
    }
    for candidate in handles.into_iter().take(power_count as usize) {
        let (mut s, mut b, mut p) = (PowerSustained::default(), PowerBurst::default(), PowerPeak::default());
        if unsafe { power_get(candidate, &mut s, &mut b, &mut p) } == SUCCESS {
            return Some(candidate);
        }
    }
    None
}

fn gpu_frequency_domain(functions: &Functions, handle: Handle) -> (Option<Handle>, f64) {
    let (Some(enum_freq), Some(freq_props)) = (functions.enum_freq, functions.freq_props) else {
        return (None, 0.0);
    };
    let mut count = 0u32;
    if unsafe { enum_freq(handle, &mut count, ptr::null_mut()) } != SUCCESS || count == 0 {
        return (None, 0.0);
    }
    let mut handles = vec![ptr::null_mut(); count as usize];
    if unsafe { enum_freq(handle, &mut count, handles.as_mut_ptr()) } != SUCCESS {
        return (None, 0.0);
    }
    for candidate in handles.into_iter().take(count as usize) {
        let mut properties = FrequencyProperties::default();
        properties.stype = 9; // ZES_STRUCTURE_TYPE_FREQUENCY_PROPERTIES
        if unsafe { freq_props(candidate, &mut properties) } != SUCCESS { continue; }
        // Type 0 is the GPU render/compute domain used by Alchemist.
        if properties.r#type == 0 {
            let max = if properties.max.is_finite() && properties.max > 0.0 { properties.max } else { 0.0 };
            return (Some(candidate), max);
        }
    }
    (None, 0.0)
}

/// `zes_device_state_t`: the driver's own "this device needs a reset" report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceHealth {
    /// ZES_RESET_REQUIRED_* bitmask: bit 0 cold, bit 1 warm ("repair").
    pub reset: u32,
    pub repaired: bool,
}

impl DeviceHealth {
    /// A wedged device (bit 0) or a device the driver had to repair (bit 1) has
    /// already invalidated every measurement taken after it.
    pub fn requires_reset(&self) -> bool { self.reset & 0b11 != 0 }
}

/// The `zes_structure_type_t` values this module relies on.
pub const ZES_STRUCTURE_TYPE_DEVICE_STATE: u32 = 5;
pub const ZES_STRUCTURE_TYPE_MEM_STATE: u32 = 0x18;

/// Reject a struct the driver did not fill. A lenient driver returning SUCCESS
/// with a zeroed or foreign struct must never read as a clean device.
pub fn validated_device_state(stype: u32, reset: u32, repaired: u8) -> Result<DeviceHealth, String> {
    if stype != ZES_STRUCTURE_TYPE_DEVICE_STATE {
        return Err(format!("zesDeviceGetState did not echo the device-state structure (stype=0x{stype:08x})"));
    }
    if reset & !0b11 != 0 {
        return Err(format!("zesDeviceGetState returned unknown reset bits (0x{reset:08x})"));
    }
    if repaired > 1 {
        return Err(format!("zesDeviceGetState returned an invalid repaired flag ({repaired})"));
    }
    Ok(DeviceHealth { reset, repaired: repaired != 0 })
}

/// The memory equivalent of `validated_device_state`.
pub fn validated_memory_state(stype: u32, health: u32, free: usize, size: usize) -> Result<MemoryHealth, String> {
    if stype != ZES_STRUCTURE_TYPE_MEM_STATE {
        return Err(format!("zesMemoryGetState did not echo the memory-state structure (stype=0x{stype:08x})"));
    }
    if health > 3 {
        return Err(format!("zesMemoryGetState returned an unknown health value ({health})"));
    }
    if size != 0 && free as u128 > size as u128 {
        return Err("zesMemoryGetState returned free bytes above the module size".into());
    }
    Ok(MemoryHealth { health, free_bytes: free as u64, size_bytes: size as u64 })
}

/// `zes_mem_state_t`, informational on this SKU.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryHealth {
    /// ZES_MEM_HEALTH_*: 0 unknown, 1 ok, 2 degraded, 3 critical.
    pub health: u32,
    pub free_bytes: u64,
    pub size_bytes: u64,
}

impl MemoryHealth {
    pub fn label(&self) -> &'static str {
        match self.health { 1 => "ok", 2 => "degraded", 3 => "critical", _ => "unknown" }
    }
}

pub struct SysmanDevice<'a> { session: &'a mut SysmanSession, index: usize }

fn read_pci_state_raw(function: Option<PciStateFn>, handle: Handle) -> Result<PciStateReading, PciStateError> {
    let function = function.ok_or_else(PciStateError::missing_symbol)?;
    let mut raw = PciStateRaw { stype: ZES_STRUCTURE_TYPE_PCI_STATE, ..Default::default() };
    let status = unsafe { function(handle, &mut raw) };
    if status != SUCCESS { return Err(PciStateError::from_status(status)); }
    validated_pci_state(&raw)
}

impl SysmanDevice<'_> {
    /// Read-only `zesDevicePciGetState`. It is the only PCI-state call and
    /// never calls a setter, reset or power/frequency API.
    pub(crate) fn pci_state(&mut self) -> Result<PciStateReading, PciStateError> {
        let device = &self.session.devices[self.index];
        read_pci_state_raw(self.session.functions.pci_state, device.handle)
    }

    /// Maximum link captured from `zesDevicePciGetProperties.maxSpeed` during
    /// enumeration. The value is validated by the caller; `maxBandwidth` is
    /// never used.
    pub(crate) fn pci_max_speed(&self) -> Option<(i32, i32)> {
        let max = self.session.devices[self.index].pci_max?;
        Some((max.gen, max.width))
    }

    /// Read-only `zesDeviceGetState`. This module never calls a reset API.
    pub fn health(&mut self) -> Result<DeviceHealth, SysmanReadError> {
        let device = &self.session.devices[self.index];
        let function = self.session.functions.device_state
            .ok_or_else(|| SysmanReadError::unsupported("zesDeviceGetState is unavailable"))?;
        let mut raw = DeviceStateRaw { stype: ZES_STRUCTURE_TYPE_DEVICE_STATE, ..Default::default() };
        let status = unsafe { function(device.handle, &mut raw) };
        if status != SUCCESS { return Err(SysmanReadError::from_status("zesDeviceGetState", status)); }
        validated_device_state(raw.stype, raw.reset, raw.repaired).map_err(SysmanReadError::read)
    }

    /// Read-only `zesMemoryGetState` on the first memory module. `Ok(None)`
    /// when the SKU exposes none; an error is reported, never zeroed.
    pub fn memory_health(&mut self) -> Result<Option<MemoryHealth>, SysmanReadError> {
        let device = &self.session.devices[self.index];
        let (Some(enumerate), Some(read)) = (self.session.functions.enum_memory, self.session.functions.memory_get) else {
            return Err(SysmanReadError::unsupported("zesDeviceEnumMemoryModules/zesMemoryGetState are unavailable"));
        };
        let mut count = 0u32;
        let status = unsafe { enumerate(device.handle, &mut count, ptr::null_mut()) };
        if status != SUCCESS { return Err(SysmanReadError::from_status("zesDeviceEnumMemoryModules", status)); }
        if count == 0 { return Ok(None); }
        let mut handles = vec![ptr::null_mut(); count as usize];
        let status = unsafe { enumerate(device.handle, &mut count, handles.as_mut_ptr()) };
        if status != SUCCESS { return Err(SysmanReadError::from_status("zesDeviceEnumMemoryModules", status)); }
        let Some(handle) = handles.into_iter().find(|handle| !handle.is_null()) else { return Ok(None) };
        let mut raw = MemoryStateRaw { stype: ZES_STRUCTURE_TYPE_MEM_STATE, ..Default::default() };
        let status = unsafe { read(handle, &mut raw) };
        if status != SUCCESS { return Err(SysmanReadError::from_status("zesMemoryGetState", status)); }
        validated_memory_state(raw.stype, raw.health, raw.free, raw.size).map(Some).map_err(SysmanReadError::read)
    }

    fn read_frequency_state(&self) -> Option<FrequencyState> {
        let device = &self.session.devices[self.index];
        let function = self.session.functions.freq_state?;
        let mut state = FrequencyState::default();
        state.stype = 0x1b; // ZES_STRUCTURE_TYPE_FREQUENCY_STATE
        (unsafe { function(device.freq?, &mut state) } == SUCCESS).then_some(state)
    }
    fn live_frequency_mhz(&self) -> Option<f64> {
        let state = self.read_frequency_state()?;
        [state.tdp, state.actual, state.request, state.efficient]
            .into_iter().find(|value| value.is_finite() && *value > 0.0)
    }
}

impl SysmanPower for SysmanDevice<'_> {
    fn read_limits(&mut self) -> Result<PowerLimits, u32> {
        let device = &self.session.devices[self.index];
        let power = device.power.ok_or(ERROR_NOT_AVAILABLE)?;
        let power_get = self.session.functions.power_get.ok_or(ERROR_NOT_AVAILABLE)?;
        let (mut sustained, mut burst, mut peak) = (PowerSustained::default(), PowerBurst::default(), PowerPeak::default());
        let status = unsafe { power_get(power, &mut sustained, &mut burst, &mut peak) };
        if status != SUCCESS { return Err(status); }
        Ok(PowerLimits {
            sustained_enabled: sustained.enabled,
            sustained_w: f64::from(sustained.power) / 1000.0,
            burst_enabled: burst.enabled,
            burst_w: f64::from(burst.power) / 1000.0,
            peak_w: f64::from(peak.power_ac) / 1000.0,
            interval_ms: sustained.interval,
        })
    }
    fn set_limits(&mut self, sustained_w: f64, burst_w: f64, interval_ms: i32) -> u32 {
        let device = &self.session.devices[self.index];
        let Some(power) = device.power else { return ERROR_NOT_AVAILABLE; };
        let Some(power_set) = self.session.functions.power_set else { return ERROR_NOT_AVAILABLE; };
        let mut sustained = PowerSustained { enabled: 1, power: (sustained_w * 1000.0).round() as i32, interval: interval_ms };
        let mut burst = PowerBurst { enabled: 1, power: (burst_w * 1000.0).round() as i32 };
        unsafe { power_set(power, &mut sustained, &mut burst, ptr::null_mut()) }
    }
}

impl SysmanVoltage for SysmanDevice<'_> {
    fn read_voltage(&mut self) -> Result<VoltageReading, u32> {
        let device = &self.session.devices[self.index];
        let freq = device.freq.ok_or(ERROR_NOT_AVAILABLE)?;
        let function = self.session.functions.oc_get_voltage.ok_or(ERROR_NOT_AVAILABLE)?;
        let (mut target, mut offset) = (0.0_f64, 0.0_f64);
        let status = unsafe { function(freq, &mut target, &mut offset) };
        if status != SUCCESS { return Err(status); }
        let state = self.read_frequency_state();
        Ok(VoltageReading {
            target_native: target,
            offset_native: offset,
            frequency_target_mhz: self.live_frequency_mhz().filter(|value| *value > 0.0),
            state_voltage_native: state.map(|state| state.current_voltage),
        })
    }
    fn max_frequency_mhz(&self) -> f64 { self.session.devices[self.index].freq_max }
    fn read_capabilities(&mut self) -> Option<VoltageCapabilities> {
        let device = &self.session.devices[self.index];
        let function = self.session.functions.freq_caps?;
        let mut caps = FrequencyCaps::default();
        caps.stype = 0x1c; // ZES_STRUCTURE_TYPE_FREQUENCY_OC_CAPABILITIES
        (unsafe { function(device.freq?, &mut caps) } == SUCCESS).then_some(VoltageCapabilities {
            max_factory_default_voltage: caps.max_factory_default_voltage,
            min_oc_voltage_offset: caps.min_oc_voltage_offset,
            max_oc_voltage_offset: caps.max_oc_voltage_offset,
            max_oc_voltage: caps.max_oc_voltage,
        })
    }
    fn set_mode(&mut self, mode: u32) -> u32 {
        let device = &self.session.devices[self.index];
        let Some(freq) = device.freq else { return ERROR_NOT_AVAILABLE; };
        match self.session.functions.oc_set_mode {
            Some(function) => unsafe { function(freq, mode) },
            None => ERROR_NOT_AVAILABLE,
        }
    }
    fn set_frequency_target(&mut self, mhz: f64) -> u32 {
        let device = &self.session.devices[self.index];
        let Some(freq) = device.freq else { return ERROR_NOT_AVAILABLE; };
        match self.session.functions.oc_set_freq {
            Some(function) => unsafe { function(freq, mhz) },
            None => ERROR_NOT_AVAILABLE,
        }
    }
    fn set_voltage_target(&mut self, target_native: f64, offset_native: f64) -> u32 {
        let device = &self.session.devices[self.index];
        let Some(freq) = device.freq else { return ERROR_NOT_AVAILABLE; };
        match self.session.functions.oc_set_voltage {
            Some(function) => unsafe { function(freq, target_native, offset_native) },
            None => ERROR_NOT_AVAILABLE,
        }
    }
    fn apply_waiver(&mut self) -> Option<u32> {
        let device = &self.session.devices[self.index];
        self.session.functions.device_waiver.map(|function| unsafe { function(device.handle) })
    }
}

pub fn locate_loader() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(path) = std::env::var_os("LZ_LOADER_PATH") { candidates.push(PathBuf::from(path)); }
    candidates.push(PathBuf::from(r"C:\Windows\System32\ze_loader.dll"));
    candidates.into_iter().find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// The AMD/IGCL review finding: `host_profile_apply` called
    /// `SysmanSession::load()` unconditionally, so `zesInit` still ran on a
    /// machine whose display inventory proves there is no Intel adapter.
    #[test]
    fn a_proven_non_intel_inventory_never_initialises_sysman() {
        for vendor in [0x1002u16, 0x10de] {
            let locates = Cell::new(0);
            let loads = Cell::new(0);
            let error = SysmanSession::load_with(
                Some(&[vendor]),
                || { locates.set(locates.get() + 1); Some(PathBuf::from("fixture-ze-loader.dll")) },
                |_| { loads.set(loads.get() + 1); Err("zesInit must not be reached".to_owned()) },
            ).err().expect("a non-Intel inventory must refuse Sysman");
            assert!(error.contains("no Intel adapter"), "unexpected refusal: {error}");
            assert_eq!(locates.get(), 0, "ze_loader.dll must not even be located on vendor 0x{vendor:04x}");
            assert_eq!(loads.get(), 0, "zesInit must never run on vendor 0x{vendor:04x}");
        }
    }

    /// `Allowed` and `PerAdapter` keep the historical behaviour: the Intel
    /// stability lane still loads Sysman on a hybrid box.
    #[test]
    fn an_intel_or_unproven_inventory_still_reaches_the_loader_exactly_once() {
        for vendors in [Some(&[0x8086u16][..]), Some(&[0x8086u16, 0x1002][..]), None] {
            let locates = Cell::new(0);
            let loads = Cell::new(0);
            let error = SysmanSession::load_with(
                vendors,
                || { locates.set(locates.get() + 1); Some(PathBuf::from("fixture-ze-loader.dll")) },
                |path| {
                    loads.set(loads.get() + 1);
                    assert_eq!(path.to_string_lossy(), "fixture-ze-loader.dll");
                    Err("fixture loader".to_owned())
                },
            ).err().expect("the fixture loader always fails");
            assert_eq!(error, "fixture loader");
            assert_eq!(locates.get(), 1);
            assert_eq!(loads.get(), 1);
        }
    }

    fn device(bdf: Option<Bdf>) -> Device {
        Device { handle: std::ptr::null_mut(), bdf, power: None, freq: None, freq_max: 0.0, pci_max: None }
    }

    #[test]
    fn a_zeroed_or_foreign_device_state_stype_is_rejected_not_clean() {
        // A lenient driver returning SUCCESS without filling the struct is the
        // dangerous case: stype 0 must never read as "no reset required".
        assert!(validated_device_state(0, 0, 0).is_err());
        assert!(validated_device_state(6, 0, 0).is_err(), "foreign struct type");
        assert_eq!(validated_device_state(ZES_STRUCTURE_TYPE_DEVICE_STATE, 0, 0),
            Ok(DeviceHealth { reset: 0, repaired: false }));
        assert!(validated_device_state(ZES_STRUCTURE_TYPE_DEVICE_STATE, 4, 0).is_err(),
            "unknown reset bits are not a clean zero");
        assert!(validated_device_state(ZES_STRUCTURE_TYPE_DEVICE_STATE, 0, 2).is_err(),
            "a repaired flag must be 0 or 1");
        assert_eq!(validated_device_state(ZES_STRUCTURE_TYPE_DEVICE_STATE, 1, 0),
            Ok(DeviceHealth { reset: 1, repaired: false }));
    }

    #[test]
    fn a_zeroed_or_foreign_memory_state_stype_is_rejected_not_clean() {
        assert!(validated_memory_state(0, 0, 0, 0).is_err());
        assert!(validated_memory_state(ZES_STRUCTURE_TYPE_MEM_STATE, 4, 0, 0).is_err(),
            "unknown memory health");
        assert_eq!(validated_memory_state(ZES_STRUCTURE_TYPE_MEM_STATE, 1, 10, 100).unwrap().label(), "ok");
        assert!(validated_memory_state(ZES_STRUCTURE_TYPE_MEM_STATE, 1, 200, 100).is_err(),
            "free above size is not a reading");
    }

    #[test]
    fn sysman_bdf_resolution_rejects_duplicate_physical_matches() {
        let target = Bdf { domain: 0, bus: 3, device: 0, function: 0 };
        assert_eq!(unique_device_index(&[device(Some(target))], target), Some(0));
        assert_eq!(unique_device_index(&[device(Some(target)), device(Some(target))], target), None);
        assert_eq!(unique_device_index(&[device(Some(Bdf { bus: 4, ..target }))], target), None);
    }

    #[test]
    fn unsupported_interface_results_are_a_lane_class_not_a_device_fault() {
        for status in [ERROR_UNSUPPORTED_VERSION, ERROR_UNSUPPORTED_FEATURE, ERROR_UNSUPPORTED_SIZE,
            ERROR_INVALID_ENUMERATION, ERROR_UNSUPPORTED_ENUMERATION, ERROR_SYSMAN_NOT_AVAILABLE] {
            assert_eq!(classify_sysman_status(status), SysmanErrorClass::UnsupportedInterface,
                "0x{status:08x} must degrade the lane only");
        }
        // The live B580 driver returned 0x78000003; older headers called it
        // UNSUPPORTED_VERSION and current headers call it UNSUPPORTED_FEATURE.
        assert_eq!(classify_sysman_status(0x7800_0003), SysmanErrorClass::UnsupportedInterface);
        for status in [ERROR_DEVICE_LOST, ERROR_DEVICE_REQUIRES_RESET] {
            assert_eq!(classify_sysman_status(status), SysmanErrorClass::DeviceFault);
        }
        assert_eq!(classify_sysman_status(0x7800_0001), SysmanErrorClass::ReadFailure,
            "an uninitialized loader is a load failure, not an unsupported interface");
        let error = SysmanReadError::from_status("zesDeviceGetState", 0x7800_0003);
        assert_eq!(error.class.as_str(), "unsupported");
        assert_eq!(error.status, Some(0x7800_0003));
    }


    use std::sync::atomic::{AtomicUsize, Ordering};

    static PCI_STATE_CALLS: AtomicUsize = AtomicUsize::new(0);
    static PCI_STATE_SAW_REQUEST: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn good_pci_state(_handle: Handle, raw: *mut PciStateRaw) -> ZeResult {
        PCI_STATE_CALLS.fetch_add(1, Ordering::SeqCst);
        unsafe {
            if (*raw).stype == ZES_STRUCTURE_TYPE_PCI_STATE && (*raw).next.is_null() {
                PCI_STATE_SAW_REQUEST.fetch_add(1, Ordering::SeqCst);
            }
            (*raw).status = 1;
            (*raw).quality_issues = 0;
            (*raw).stability_issues = 0;
            (*raw).speed = PciSpeed { gen: 4, width: 8, max_bandwidth: -1 };
        }
        SUCCESS
    }
    unsafe extern "C" fn not_available_pci_state(_handle: Handle, _raw: *mut PciStateRaw) -> ZeResult {
        ZE_ERROR_NOT_AVAILABLE
    }
    unsafe extern "C" fn unsupported_pci_state(_handle: Handle, _raw: *mut PciStateRaw) -> ZeResult {
        ZE_ERROR_UNSUPPORTED_FEATURE
    }
    unsafe extern "C" fn zeroed_pci_state(_handle: Handle, raw: *mut PciStateRaw) -> ZeResult {
        unsafe { *raw = PciStateRaw::default(); }
        SUCCESS
    }

    #[test]
    fn pci_state_abi_matches_the_official_level_zero_header() {
        assert_eq!(std::mem::size_of::<PciStateRaw>(), 48);
        assert_eq!(std::mem::align_of::<PciStateRaw>(), 8);
        assert_eq!(std::mem::size_of::<PciSpeed>(), 16);
        assert_eq!(std::mem::offset_of!(PciStateRaw, stype), 0);
        assert_eq!(std::mem::offset_of!(PciStateRaw, next), 8);
        assert_eq!(std::mem::offset_of!(PciStateRaw, status), 16);
        assert_eq!(std::mem::offset_of!(PciStateRaw, quality_issues), 20);
        assert_eq!(std::mem::offset_of!(PciStateRaw, stability_issues), 24);
        assert_eq!(std::mem::offset_of!(PciStateRaw, speed), 32);
        assert_eq!(std::mem::offset_of!(PciSpeed, gen), 0);
        assert_eq!(std::mem::offset_of!(PciSpeed, width), 4);
        assert_eq!(std::mem::offset_of!(PciSpeed, max_bandwidth), 8);
        assert_eq!(ZES_STRUCTURE_TYPE_PCI_STATE, 0x17);
    }

    #[test]
    fn validated_pci_state_rejects_foreign_stype_bad_status_flags_and_negative_speeds() {
        let mut raw = PciStateRaw {
            stype: ZES_STRUCTURE_TYPE_PCI_STATE, next: std::ptr::null_mut(),
            status: 1, quality_issues: 0, stability_issues: 0,
            speed: PciSpeed { gen: 4, width: 8, max_bandwidth: i64::MIN },
        };
        let reading = validated_pci_state(&raw).expect("valid reading");
        assert_eq!((reading.status, reading.gen, reading.width), (1, 4, 8));
        // maxBandwidth is never read as gen/width and may be any value.
        raw.speed.max_bandwidth = 123456789;
        assert_eq!(validated_pci_state(&raw).unwrap().width, 8);
        // -1 is the documented unknown value for gen and width.
        raw.speed = PciSpeed { gen: -1, width: -1, max_bandwidth: 0 };
        assert_eq!(validated_pci_state(&raw).unwrap().gen, -1);
        raw.speed = PciSpeed { gen: 4, width: 8, max_bandwidth: 0 };
        for stype in [0u32, 2, 0x15, 0x18] {
            raw.stype = stype;
            assert_eq!(validated_pci_state(&raw).unwrap_err().kind, PciStateErrorKind::InvalidState,
                "stype 0x{stype:08x}");
        }
        raw.stype = ZES_STRUCTURE_TYPE_PCI_STATE;
        for status in [-1i32, 5, 0x7fff_ffff] {
            raw.status = status;
            assert_eq!(validated_pci_state(&raw).unwrap_err().kind, PciStateErrorKind::InvalidState,
                "status {status}");
        }
        raw.status = 1;
        raw.quality_issues = 0b100;
        assert_eq!(validated_pci_state(&raw).unwrap_err().kind, PciStateErrorKind::InvalidState);
        raw.quality_issues = 0b11;
        raw.stability_issues = 0b10;
        assert_eq!(validated_pci_state(&raw).unwrap_err().kind, PciStateErrorKind::InvalidState);
        raw.stability_issues = 0b1;
        assert!(validated_pci_state(&raw).is_ok());
        raw.quality_issues = 0;
        raw.stability_issues = 0;
        raw.speed.gen = -2;
        assert_eq!(validated_pci_state(&raw).unwrap_err().kind, PciStateErrorKind::InvalidState);
        raw.speed.gen = 4;
        raw.speed.width = -2;
        assert_eq!(validated_pci_state(&raw).unwrap_err().kind, PciStateErrorKind::InvalidState);
    }

    #[test]
    fn pci_status_flags_are_consistent_only_with_their_matching_status() {
        assert!(pci_status_flags_consistent(0, 0, 0));
        assert!(pci_status_flags_consistent(1, 0, 0));
        assert!(pci_status_flags_consistent(4, 0, 0));
        assert!(pci_status_flags_consistent(2, 0b11, 0));
        assert!(pci_status_flags_consistent(3, 0, 0b1));
        for (status, quality, stability) in [
            (0u32, 1u32, 0u32), (1, 0, 1), (1, 1, 0), (2, 0, 1), (3, 1, 0),
            (4, 0, 1), (9, 0, 0),
        ] {
            assert!(!pci_status_flags_consistent(status, quality, stability),
                "status={status} quality={quality} stability={stability}");
        }
    }

    #[test]
    fn pci_state_read_calls_the_export_once_and_maps_errors_without_claiming_a_link() {
        PCI_STATE_CALLS.store(0, Ordering::SeqCst);
        PCI_STATE_SAW_REQUEST.store(0, Ordering::SeqCst);
        let missing = read_pci_state_raw(None, std::ptr::null_mut()).unwrap_err();
        assert_eq!(missing.kind, PciStateErrorKind::MissingSymbol);
        let reading = read_pci_state_raw(Some(good_pci_state), std::ptr::null_mut()).expect("fake read");
        assert_eq!((reading.status, reading.gen, reading.width), (1, 4, 8));
        assert_eq!(PCI_STATE_CALLS.load(Ordering::SeqCst), 1, "exactly one call");
        assert_eq!(PCI_STATE_SAW_REQUEST.load(Ordering::SeqCst), 1,
            "the struct carried stype 0x17 and a null pNext before the call");
        let unavailable = read_pci_state_raw(Some(not_available_pci_state), std::ptr::null_mut()).unwrap_err();
        assert_eq!(unavailable.kind, PciStateErrorKind::NotAvailable);
        assert_eq!(unavailable.status, Some(0x7001_0001));
        let unsupported = read_pci_state_raw(Some(unsupported_pci_state), std::ptr::null_mut()).unwrap_err();
        assert_eq!(unsupported.kind, PciStateErrorKind::Unsupported);
        let invalid = read_pci_state_raw(Some(zeroed_pci_state), std::ptr::null_mut()).unwrap_err();
        assert_eq!(invalid.kind, PciStateErrorKind::InvalidState);
    }

    #[test]
    fn pci_only_loader_keeps_the_vendor_gate_and_never_loads_without_an_intel_adapter() {
        for vendor in [0x1002u16, 0x10de] {
            let locates = Cell::new(0);
            let loads = Cell::new(0);
            let error = SysmanSession::load_pci_with(
                Some(&[vendor]),
                || { locates.set(locates.get() + 1); Some(PathBuf::from("fixture-ze-loader.dll")) },
                |_| { loads.set(loads.get() + 1); Err("fixture loader".to_owned()) },
            ).err().expect("non-Intel must refuse");
            assert!(error.contains("no Intel adapter"));
            assert_eq!(locates.get(), 0);
            assert_eq!(loads.get(), 0);
        }
        for vendors in [Some(&[0x8086u16][..]), Some(&[0x8086u16, 0x1002][..]), None] {
            let locates = Cell::new(0);
            let loads = Cell::new(0);
            let error = SysmanSession::load_pci_with(
                vendors,
                || { locates.set(locates.get() + 1); Some(PathBuf::from("fixture-ze-loader.dll")) },
                |_| { loads.set(loads.get() + 1); Err("fixture loader".to_owned()) },
            ).err().expect("fixture loader fails");
            assert_eq!(error, "fixture loader");
            assert_eq!(locates.get(), 1);
            assert_eq!(loads.get(), 1);
        }
    }


    #[test]
    fn pci_device_resolution_never_assumes_domain_zero_and_fails_closed_on_duplicates() {
        let bdf = |domain, bus, device, function| Bdf { domain, bus, device, function };
        let target = bdf(0, 3, 0, 0);
        let other_domain = bdf(1, 3, 0, 0);
        assert_eq!(unique_pci_device_index(&[device(Some(target))], 0, None, 3, 0, 0), Ok(0));
        // Same bus/device/function in two domains is ambiguous without a trusted domain.
        assert_eq!(unique_pci_device_index(
            &[device(Some(target)), device(Some(other_domain))], 0, None, 3, 0, 0), Err("device-not-unique"));
        // A trusted domain selects only that exact full address.
        assert_eq!(unique_pci_device_index(
            &[device(Some(target)), device(Some(other_domain))], 0, Some(1), 3, 0, 0), Ok(1));
        assert_eq!(unique_pci_device_index(&[device(Some(target))], 0, Some(1), 3, 0, 0), Err("device-not-unique"));
        // Duplicate same-domain rows, zero address, missing address, unreadable BDF and no match fail closed.
        assert_eq!(unique_pci_device_index(
            &[device(Some(target)), device(Some(target))], 0, None, 3, 0, 0), Err("device-not-unique"));
        assert_eq!(unique_pci_device_index(
            &[device(Some(bdf(0, 0, 0, 0)))], 0, None, 0, 0, 0), Err("device-not-unique"));
        // A zero device row beside the target still leaves the set unproven.
        assert_eq!(unique_pci_device_index(
            &[device(Some(target)), device(Some(bdf(0, 0, 0, 0)))], 0, None, 3, 0, 0),
            Err("device-not-unique"));
        assert_eq!(unique_pci_device_index(
            &[device(Some(target)), device(Some(bdf(0, 0, 0, 0)))], 0, Some(0), 3, 0, 0),
            Err("device-not-unique"));
        assert_eq!(unique_pci_device_index(&[device(None)], 0, None, 3, 0, 0), Err("device-not-unique"));
        assert_eq!(unique_pci_device_index(&[device(Some(target))], 1, None, 3, 0, 0), Err("device-not-unique"));
        assert_eq!(unique_pci_device_index(&[device(Some(target))], 0, None, 4, 0, 0), Err("device-not-unique"));
    }

    #[test]
    fn layouts_match_the_level_zero_msvc_x64_contract() {
        assert_eq!(std::mem::size_of::<PowerSustained>(), 12);
        assert_eq!(std::mem::size_of::<PowerBurst>(), 8);
        assert_eq!(std::mem::size_of::<PowerPeak>(), 8);
        assert_eq!(std::mem::size_of::<PciProperties>(), 56);
        assert_eq!(std::mem::size_of::<FrequencyProperties>(), 48);
        assert_eq!(std::mem::size_of::<FrequencyCaps>(), 80);
        assert_eq!(std::mem::size_of::<FrequencyState>(), 64);
    }
}
