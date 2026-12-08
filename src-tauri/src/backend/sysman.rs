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
    pci_get: PciGetFn, enum_power: EnumPowerFn, power_get: PowerGetFn, power_set: PowerSetFn,
    enum_freq: Option<EnumFreqFn>, freq_props: Option<FreqPropsFn>, freq_state: Option<FreqStateFn>,
    freq_caps: Option<FreqCapsFn>, oc_get_voltage: Option<FreqOcGetVoltageFn>,
    oc_set_voltage: Option<FreqOcSetVoltageFn>, oc_set_mode: Option<FreqOcSetModeFn>,
    oc_set_freq: Option<FreqOcSetFreqFn>, device_waiver: Option<DeviceWaiverFn>,
    device_state: Option<DeviceStateFn>, enum_memory: Option<EnumMemoryFn>, memory_get: Option<MemoryGetFn>,
}
struct Device {
    handle: Handle,
    bdf: Option<Bdf>,
    power: Option<Handle>,
    freq: Option<Handle>,
    freq_max: f64,
}

pub struct SysmanSession {
    _library: Library,
    functions: Functions,
    devices: Vec<Device>,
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

    /// Raw loader for an explicit DLL path. Prefer [`load`], which applies the
    /// process-wide vendor gate before anything here runs.
    ///
    /// Private on purpose: this is the only path to `zesInit` that bypasses
    /// the vendor gate, so nothing outside this module (including the
    /// injectable `load_with` tests) may call or name it.
    fn load_from(path: &Path) -> Result<Self, String> {
        let library = Library::load(path)?;
        let functions = unsafe { Functions {
            init: library.symbol("zesInit").ok_or("missing zesInit")?,
            driver_get: library.symbol("zesDriverGet").ok_or("missing zesDriverGet")?,
            device_get: library.symbol("zesDeviceGet").ok_or("missing zesDeviceGet")?,
            pci_get: library.symbol("zesDevicePciGetProperties").ok_or("missing zesDevicePciGetProperties")?,
            enum_power: library.symbol("zesDeviceEnumPowerDomains").ok_or("missing zesDeviceEnumPowerDomains")?,
            power_get: library.symbol("zesPowerGetLimits").ok_or("missing zesPowerGetLimits")?,
            power_set: library.symbol("zesPowerSetLimits").ok_or("missing zesPowerSetLimits")?,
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
        } };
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
        for driver in drivers.into_iter().take(driver_count as usize) {
            let mut count = 0u32;
            if unsafe { (functions.device_get)(driver, &mut count, ptr::null_mut()) } != SUCCESS || count == 0 { continue; }
            let mut handles = vec![ptr::null_mut(); count as usize];
            if unsafe { (functions.device_get)(driver, &mut count, handles.as_mut_ptr()) } != SUCCESS { continue; }
            for handle in handles.into_iter().take(count as usize) {
                if handle.is_null() { continue; }
                let mut properties = PciProperties::default();
                properties.stype = 2; // ZES_STRUCTURE_TYPE_PCI_PROPERTIES
                let bdf = if unsafe { (functions.pci_get)(handle, &mut properties) } == SUCCESS {
                    Some(Bdf { domain: properties.address.domain, bus: properties.address.bus,
                        device: properties.address.device, function: properties.address.function })
                } else { None };
                let power = usable_power_domain(&functions, handle);
                let (freq, freq_max) = gpu_frequency_domain(&functions, handle);
                if power.is_some() || freq.is_some() {
                    devices.push(Device { handle, bdf, power, freq, freq_max });
                }
            }
        }
        if devices.is_empty() { return Err("no usable Sysman power or frequency domain".into()); }
        Ok(Self { _library: library, functions, devices })
    }

    pub fn device(&mut self, bdf: Bdf) -> Option<SysmanDevice<'_>> {
        let index = unique_device_index(&self.devices, bdf)?;
        Some(SysmanDevice { session: self, index })
    }
}

fn usable_power_domain(functions: &Functions, handle: Handle) -> Option<Handle> {
    let mut power_count = 0u32;
    if unsafe { (functions.enum_power)(handle, &mut power_count, ptr::null_mut()) } != SUCCESS || power_count == 0 {
        return None;
    }
    let mut handles = vec![ptr::null_mut(); power_count as usize];
    if unsafe { (functions.enum_power)(handle, &mut power_count, handles.as_mut_ptr()) } != SUCCESS {
        return None;
    }
    for candidate in handles.into_iter().take(power_count as usize) {
        let (mut s, mut b, mut p) = (PowerSustained::default(), PowerBurst::default(), PowerPeak::default());
        if unsafe { (functions.power_get)(candidate, &mut s, &mut b, &mut p) } == SUCCESS {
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

impl SysmanDevice<'_> {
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
        let (mut sustained, mut burst, mut peak) = (PowerSustained::default(), PowerBurst::default(), PowerPeak::default());
        let status = unsafe { (self.session.functions.power_get)(power, &mut sustained, &mut burst, &mut peak) };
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
        let mut sustained = PowerSustained { enabled: 1, power: (sustained_w * 1000.0).round() as i32, interval: interval_ms };
        let mut burst = PowerBurst { enabled: 1, power: (burst_w * 1000.0).round() as i32 };
        unsafe { (self.session.functions.power_set)(power, &mut sustained, &mut burst, ptr::null_mut()) }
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
        Device { handle: std::ptr::null_mut(), bdf, power: None, freq: None, freq_max: 0.0 }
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
