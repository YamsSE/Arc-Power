//! Native non-Intel vendor telemetry: NVIDIA NVML and AMD ADL. Ports
//! src/main/vendor-telemetry/{nvml,adl}.js. Every provider call is optional;
//! an absent DLL, symbol or failed read omits only that field.
use serde_json::{json, Map, Value};
use std::cell::Cell;
use std::ffi::c_void;
use std::ptr;

struct Module(usize);
impl Module {
    fn load(name: &str) -> Option<Self> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
        let wide: Vec<u16> = std::ffi::OsStr::new(name).encode_wide().chain(std::iter::once(0)).collect();
        let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
        (!handle.is_null()).then_some(Self(handle as usize))
    }
    unsafe fn symbol<T: Copy>(&self, name: &str) -> Option<T> {
        use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
        let address = unsafe { GetProcAddress(self.0 as _, format!("{name}\0").as_ptr()) }?;
        Some(unsafe { std::mem::transmute_copy::<usize, T>(&(address as usize)) })
    }
}
impl Drop for Module {
    fn drop(&mut self) { unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0 as _); } }
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NvmlUtilization { gpu: u32, memory: u32 }
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NvmlMemory { total: u64, free: u64, used: u64 }
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NvmlFieldValue { field_id: u32, unused: u32, value: i64, return_status: i32, _padding: i32, data: u64 }

type NvmlInit = unsafe extern "system" fn() -> i32;
type NvmlShutdown = unsafe extern "system" fn() -> i32;
type NvmlHandleByIndex = unsafe extern "system" fn(u32, *mut *mut c_void) -> i32;
type NvmlClock = unsafe extern "system" fn(*mut c_void, u32, *mut u32) -> i32;
type NvmlTemperature = unsafe extern "system" fn(*mut c_void, u32, *mut u32) -> i32;
type NvmlUtilizationFn = unsafe extern "system" fn(*mut c_void, *mut NvmlUtilization) -> i32;
type NvmlMemoryFn = unsafe extern "system" fn(*mut c_void, *mut NvmlMemory) -> i32;
type NvmlU32Fn = unsafe extern "system" fn(*mut c_void, *mut u32) -> i32;
type NvmlFieldValues = unsafe extern "system" fn(*mut c_void, i32, *mut NvmlFieldValue) -> i32;
type NvmlCount = unsafe extern "system" fn(*mut u32) -> i32;
type NvmlPciInfo = unsafe extern "system" fn(*mut c_void, *mut u8) -> i32;

struct NvmlFunctions {
    init: NvmlInit, shutdown: NvmlShutdown, handle_by_index: NvmlHandleByIndex,
    clock: Option<NvmlClock>, temperature: Option<NvmlTemperature>,
    utilization: Option<NvmlUtilizationFn>, memory: Option<NvmlMemoryFn>,
    power: Option<NvmlU32Fn>, fan: Option<NvmlU32Fn>, cores: Option<NvmlU32Fn>,
    field_values: Option<NvmlFieldValues>, count: Option<NvmlCount>, pci_info: Option<NvmlPciInfo>,
}
struct Nvml { _module: Module, functions: NvmlFunctions, handle: *mut c_void, initialized: bool }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VendorBdf { pub bus: u32, pub device: u32, pub function: u32 }

fn target_bdf(target: Option<&Value>) -> Option<VendorBdf> {
    let value = target?.get("bdf")?;
    if let Some(object) = value.as_object() {
        return Some(VendorBdf {
            bus: object.get("bus")?.as_u64()? as u32,
            device: object.get("device")?.as_u64()? as u32,
            function: object.get("function").and_then(Value::as_u64).unwrap_or(0) as u32,
        });
    }
    let text = value.as_str()?.trim();
    parse_bdf_text(text)
}

impl Nvml {
    fn new_with(bdf: Option<VendorBdf>, allow_single: bool) -> Option<Self> {
        let module = Module::load("nvml.dll")?;
        let functions = unsafe { NvmlFunctions {
            init: module.symbol("nvmlInit_v2")?, shutdown: module.symbol("nvmlShutdown")?,
            handle_by_index: module.symbol("nvmlDeviceGetHandleByIndex_v2")?,
            clock: module.symbol("nvmlDeviceGetClockInfo"),
            temperature: module.symbol("nvmlDeviceGetTemperature"),
            utilization: module.symbol("nvmlDeviceGetUtilizationRates"),
            memory: module.symbol("nvmlDeviceGetMemoryInfo"),
            power: module.symbol("nvmlDeviceGetPowerUsage"),
            fan: module.symbol("nvmlDeviceGetFanSpeed"),
            cores: module.symbol("nvmlDeviceGetNumGpuCores"),
            field_values: module.symbol("nvmlDeviceGetFieldValues"),
            count: module.symbol("nvmlDeviceGetCount_v2"),
            pci_info: module.symbol("nvmlDeviceGetPciInfo_v3").or_else(|| module.symbol("nvmlDeviceGetPciInfo_v2")),
        } };
        if unsafe { (functions.init)() } != 0 { return None; }
        let count = functions.count.map(|count| {
            let mut value = 0u32;
            if unsafe { count(&mut value) } == 0 { value } else { 1 }
        }).unwrap_or(1);
        let mut selected = None;
        if let Some(wanted) = bdf {
            for index in 0..count {
                let Some(handle) = nvml_handle(&functions, index) else { continue; };
                if nvml_bdf(&functions, handle) == Some(wanted) { selected = Some(handle); break; }
            }
        }
        let handle = selected.or_else(|| allow_single.then(|| nvml_handle(&functions, 0)).flatten());
        let Some(handle) = handle else {
            unsafe { (functions.shutdown)(); }
            return None;
        };
        Some(Self { _module: module, functions, handle, initialized: true })
    }
    fn u32_arg(&self, function: Option<NvmlClock>, arg: u32) -> Option<u32> {
        let function = function?;
        let mut value = 0u32;
        (unsafe { function(self.handle, arg, &mut value) } == 0).then_some(value)
    }
    fn u32_no_arg(&self, function: Option<NvmlU32Fn>) -> Option<u32> {
        let function = function?;
        let mut value = 0u32;
        (unsafe { function(self.handle, &mut value) } == 0).then_some(value)
    }
    fn sample(&self) -> Map<String, Value> {
        let mut out = Map::new();
        if let Some(value) = self.u32_arg(self.functions.clock, 1) { out.insert("gpuClockMhz".into(), json!(value)); }
        if let Some(value) = self.u32_arg(self.functions.clock, 2) { out.insert("memClockMhz".into(), json!(value)); }
        if let Some(value) = self.u32_arg(self.functions.temperature, 0) { out.insert("tempC".into(), json!(value)); }
        if let Some(function) = self.functions.utilization {
            let mut utilization = NvmlUtilization::default();
            if unsafe { function(self.handle, &mut utilization) } == 0 { out.insert("utilPct".into(), json!(utilization.gpu)); }
        }
        if let Some(function) = self.functions.memory {
            let mut memory = NvmlMemory::default();
            if unsafe { function(self.handle, &mut memory) } == 0 { out.insert("gpuMemUsedBytes".into(), json!(memory.used)); }
        }
        if let Some(value) = self.u32_no_arg(self.functions.power) { out.insert("powerW".into(), json!(f64::from(value) / 1000.0)); }
        if let Some(value) = self.u32_no_arg(self.functions.fan) { out.insert("fanRpm".into(), json!([value])); }
        if let Some(value) = self.u32_no_arg(self.functions.cores) { out.insert("numCores".into(), json!(value)); }
        if let Some(function) = self.functions.field_values {
            let mut field = NvmlFieldValue { field_id: 82, ..NvmlFieldValue::default() };
            if unsafe { function(self.handle, 1, &mut field) } == 0 && field.return_status == 0 {
                let value = field.data as u32;
                out.insert("vramTempC".into(), json!(value));
            }
        }
        out
    }
    fn close(&mut self) {
        if self.initialized { unsafe { (self.functions.shutdown)(); } self.initialized = false; }
    }
    fn device_info(&self) -> VendorDeviceInfo {
        let mut vram_bytes = None;
        if let Some(function) = self.functions.memory {
            let mut memory = NvmlMemory::default();
            if unsafe { function(self.handle, &mut memory) } == 0 && memory.total > 0 { vram_bytes = Some(memory.total); }
        }
        VendorDeviceInfo { vram_bytes, compute_cores: self.u32_no_arg(self.functions.cores) }
    }
}
fn nvml_handle(functions: &NvmlFunctions, index: u32) -> Option<*mut c_void> {
    let mut handle = ptr::null_mut();
    (unsafe { (functions.handle_by_index)(index, &mut handle) } == 0 && !handle.is_null()).then_some(handle)
}

fn parse_bdf_text(text: &str) -> Option<VendorBdf> {
    let text = text.trim();
    let parts: Vec<&str> = text.split(':').collect();
    let (bus, rest) = match parts.as_slice() {
        [bus, rest] => (*bus, *rest),
        [_domain, bus, rest] => (*bus, *rest),
        _ => return None,
    };
    let (device, function) = rest.split_once('.')?;
    Some(VendorBdf {
        bus: u32::from_str_radix(bus, 16).ok()?,
        device: u32::from_str_radix(device, 16).ok()?,
        function: function.parse().ok()?,
    })
}

fn nvml_bdf(functions: &NvmlFunctions, handle: *mut c_void) -> Option<VendorBdf> {
    let pci_info = functions.pci_info?;
    let mut buffer = [0u8; 64];
    if unsafe { pci_info(handle, buffer.as_mut_ptr()) } != 0 { return None; }
    let end = buffer[..32].iter().position(|byte| *byte == 0).unwrap_or(32);
    if let Some(bdf) = parse_bdf_text(&String::from_utf8_lossy(&buffer[..end])) { return Some(bdf); }
    let read = |offset: usize| u32::from_le_bytes(buffer[offset..offset + 4].try_into().unwrap());
    Some(VendorBdf { bus: read(36), device: read(40), function: read(44) })
}

impl Drop for Nvml { fn drop(&mut self) { self.close(); } }

// AMD ADL Overdrive5 read surface. ABI pinned to adl_structures.h (MSVC x64).
// `ADLPMActivity` is 10 x int32 = 40 bytes with `iSize` FIRST; the historical
// 11-int layout without `iSize` shifted every field (engine clock read
// `iSize`, "utilization" read `iVddc`). OD5 exposes NO power field.
const ADL_OK: i32 = 0;
const ADL_ERR_NOT_SUPPORTED: i32 = -8;
/// `ADL_DL_FANCTRL_SPEED_TYPE_RPM` (adl_defines.h).
const ADL_DL_FANCTRL_SPEED_TYPE_RPM: i32 = 2;
/// The discrete GPU's primary thermal controller.
const ADL_THERMAL_CONTROLLER: i32 = 0;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct AdlPmActivity {
    size: i32,                      // @0  must be 40 before the call
    engine_clock: i32,              // @4  10 kHz units
    memory_clock: i32,              // @8  10 kHz units
    vddc: i32,                      // @12 mV
    activity_percent: i32,          // @16 GPU utilization %
    current_performance_level: i32, // @20
    current_bus_speed: i32,         // @24
    current_bus_lanes: i32,         // @28
    maximum_bus_lanes: i32,         // @32
    reserved: i32,                  // @36
}
const ADL_PM_ACTIVITY_SIZE: i32 = 40;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct AdlTemperature { size: i32, temperature: i32 } // @0 / @4, millidegrees C
const ADL_TEMPERATURE_SIZE: i32 = 8;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct AdlFanSpeedValue { size: i32, speed_type: i32, fan_speed: i32, flags: i32 }
const ADL_FAN_SPEED_VALUE_SIZE: i32 = 16;

/// ADL clocks are 10 kHz units; only a plausible MHz value is accepted.
fn adl_clock_mhz(raw: i32) -> Option<f64> {
    let mhz = f64::from(raw) / 100.0;
    (mhz > 0.0 && mhz <= 100_000.0).then_some(mhz)
}
/// ADL temperatures are millidegrees C; only 0 < C <= 150 is accepted.
fn adl_temp_c(raw: i32) -> Option<f64> {
    let celsius = f64::from(raw) / 1000.0;
    (celsius > 0.0 && celsius <= 150.0).then_some(celsius)
}
fn plausible_util(percent: i32) -> bool { (0..=100).contains(&percent) }
fn plausible_fan_rpm(rpm: i32) -> bool { rpm > 0 && rpm <= 10_000 }

type AdlMalloc = unsafe extern "system" fn(i32) -> *mut c_void;

/// ADL's documented user allocation callback. The ADL API offers no free
/// callback, so these blocks live for the life of the control block; 16-byte
/// alignment is x64 `max_align_t`.
unsafe extern "system" fn adl_malloc(size: i32) -> *mut c_void {
    let bytes = size.max(1) as usize;
    match std::alloc::Layout::from_size_align(bytes, 16) {
        Ok(layout) => unsafe { std::alloc::alloc(layout) as *mut c_void },
        Err(_) => ptr::null_mut(),
    }
}

/// The narrow OD5 read seam. The real backend calls atiadlxx.dll; tests
/// inject a fake so no test ever loads a vendor library or touches a GPU.
trait AdlBackend {
    /// A control block created without `ADL_Main_Control_Destroy` could never
    /// be released, so `create` must not run when the symbol is absent.
    fn has_destroy(&self) -> bool { true }
    fn create(&self, malloc: AdlMalloc) -> i32;
    fn destroy(&self);
    fn adapter_count(&self) -> Result<i32, i32>;
    fn adapter_active(&self, adapter: i32) -> Result<i32, i32>;
    fn adapter_info(&self, buffer: &mut [u8]) -> Result<(), i32>;
    fn activity(&self, adapter: i32) -> Result<AdlPmActivity, i32>;
    fn temperature(&self, adapter: i32, controller: i32) -> Result<AdlTemperature, i32>;
    fn fan_speed(&self, adapter: i32, controller: i32) -> Result<AdlFanSpeedValue, i32>;
}

type AdlCreate = unsafe extern "system" fn(*mut c_void, i32) -> i32;
type AdlNoArg = unsafe extern "system" fn() -> i32;
type AdlCount = unsafe extern "system" fn(*mut i32) -> i32;
type AdlActive = unsafe extern "system" fn(i32, *mut i32) -> i32;
type AdlActivityFn = unsafe extern "system" fn(i32, *mut AdlPmActivity) -> i32;
type AdlTemperatureFn = unsafe extern "system" fn(i32, i32, *mut AdlTemperature) -> i32;
type AdlFanSpeedFn = unsafe extern "system" fn(i32, i32, *mut AdlFanSpeedValue) -> i32;
type AdlAdapterInfoFn = unsafe extern "system" fn(*mut u8, i32) -> i32;

struct RealAdl {
    _module: Module,
    create: AdlCreate,
    destroy: Option<AdlNoArg>,
    count: AdlCount,
    active: Option<AdlActive>,
    activity: Option<AdlActivityFn>,
    temperature: Option<AdlTemperatureFn>,
    fan_speed: Option<AdlFanSpeedFn>,
    adapter_info: Option<AdlAdapterInfoFn>,
}

impl RealAdl {
    /// Loads `System32\atiadlxx.dll`. Never called from tests.
    fn load() -> Option<Self> {
        let module = Module::load("atiadlxx.dll")?;
        unsafe { Some(Self {
            create: module.symbol("ADL_Main_Control_Create")?,
            destroy: module.symbol("ADL_Main_Control_Destroy"),
            count: module.symbol("ADL_Adapter_NumberOfAdapters_Get")?,
            active: module.symbol("ADL_Adapter_Active_Get"),
            activity: module.symbol("ADL_Overdrive5_CurrentActivity_Get"),
            temperature: module.symbol("ADL_Overdrive5_Temperature_Get"),
            fan_speed: module.symbol("ADL_Overdrive5_FanSpeed_Get"),
            adapter_info: module.symbol("ADL_Adapter_AdapterInfo_Get"),
            _module: module,
        }) }
    }
}

impl AdlBackend for RealAdl {
    fn has_destroy(&self) -> bool { self.destroy.is_some() }
    fn create(&self, malloc: AdlMalloc) -> i32 {
        unsafe { (self.create)(malloc as usize as *mut c_void, 1) }
    }
    fn destroy(&self) { if let Some(destroy) = self.destroy { unsafe { destroy(); } } }
    fn adapter_count(&self) -> Result<i32, i32> {
        let mut count = 0i32;
        let status = unsafe { (self.count)(&mut count) };
        (status == ADL_OK).then_some(count).ok_or(status)
    }
    fn adapter_active(&self, adapter: i32) -> Result<i32, i32> {
        let active = self.active.ok_or(ADL_ERR_NOT_SUPPORTED)?;
        let mut value = 0i32;
        let status = unsafe { active(adapter, &mut value) };
        (status == ADL_OK).then_some(value).ok_or(status)
    }
    fn adapter_info(&self, buffer: &mut [u8]) -> Result<(), i32> {
        let info = self.adapter_info.ok_or(ADL_ERR_NOT_SUPPORTED)?;
        let status = unsafe { info(buffer.as_mut_ptr(), buffer.len() as i32) };
        (status == ADL_OK).then_some(()).ok_or(status)
    }
    fn activity(&self, adapter: i32) -> Result<AdlPmActivity, i32> {
        let activity = self.activity.ok_or(ADL_ERR_NOT_SUPPORTED)?;
        let mut value = AdlPmActivity { size: ADL_PM_ACTIVITY_SIZE, ..Default::default() };
        let status = unsafe { activity(adapter, &mut value) };
        (status == ADL_OK).then_some(value).ok_or(status)
    }
    fn temperature(&self, adapter: i32, controller: i32) -> Result<AdlTemperature, i32> {
        let temperature = self.temperature.ok_or(ADL_ERR_NOT_SUPPORTED)?;
        let mut value = AdlTemperature { size: ADL_TEMPERATURE_SIZE, ..Default::default() };
        let status = unsafe { temperature(adapter, controller, &mut value) };
        (status == ADL_OK).then_some(value).ok_or(status)
    }
    fn fan_speed(&self, adapter: i32, controller: i32) -> Result<AdlFanSpeedValue, i32> {
        let fan = self.fan_speed.ok_or(ADL_ERR_NOT_SUPPORTED)?;
        let mut value = AdlFanSpeedValue {
            size: ADL_FAN_SPEED_VALUE_SIZE,
            speed_type: ADL_DL_FANCTRL_SPEED_TYPE_RPM,
            ..Default::default()
        };
        let status = unsafe { fan(adapter, controller, &mut value) };
        (status == ADL_OK).then_some(value).ok_or(status)
    }
}

#[derive(Default)]
struct AdlStatuses {
    activity: Cell<Option<i32>>,
    temperature: Cell<Option<i32>>,
    fan: Cell<Option<i32>>,
    activity_logged: Cell<bool>,
    temperature_logged: Cell<bool>,
    fan_logged: Cell<bool>,
}

#[derive(Clone, Copy)]
enum AdlChannel { Activity, Temperature, Fan }

struct Adl {
    backend: Box<dyn AdlBackend>,
    adapter: i32,
    initialized: Cell<bool>,
    statuses: AdlStatuses,
}

impl Adl {
    fn new_with(bdf: Option<VendorBdf>, allow_single: bool) -> Option<Self> {
        Self::from_backend(Box::new(RealAdl::load()?), bdf, allow_single)
    }

    /// Build a session over any ADL backend. `create` runs here; every
    /// post-create failure destroys the ADL context exactly once.
    fn from_backend(backend: Box<dyn AdlBackend>, bdf: Option<VendorBdf>, allow_single: bool) -> Option<Self> {
        if !backend.has_destroy() { return None; }
        if backend.create(adl_malloc) != ADL_OK { return None; }
        let mut session = Self { backend, adapter: 0, initialized: Cell::new(true), statuses: AdlStatuses::default() };
        let count = match session.backend.adapter_count() {
            Ok(count) if count > 0 => count,
            _ => { session.close(); return None; }
        };
        let mut adapter = None;
        if let Some(wanted) = bdf {
            let stride = 1572usize;
            let mut buffer = vec![0u8; stride * count as usize];
            if session.backend.adapter_info(&mut buffer).is_ok() {
                for index in 0..count as usize {
                    if adl_bdf(&buffer, index, stride) == Some(wanted) { adapter = Some(index as i32); break; }
                }
            }
        }
        if adapter.is_none() && allow_single {
            let mut index = 0i32;
            let mut found = false;
            for candidate in 0..count {
                if matches!(session.backend.adapter_active(candidate), Ok(value) if value != 0) {
                    index = candidate;
                    found = true;
                    break;
                }
            }
            if !found { index = 0; }
            adapter = Some(index);
        }
        let Some(adapter) = adapter else { session.close(); return None; };
        session.adapter = adapter;
        Some(session)
    }

    /// Records the last status per channel and logs the FIRST failure once
    /// per adapter (a missing symbol / unsupported OD5 call is an honest
    /// omission, never a wrong number).
    fn record(&self, channel: AdlChannel, status: i32) {
        let (slot, logged) = match channel {
            AdlChannel::Activity => (&self.statuses.activity, &self.statuses.activity_logged),
            AdlChannel::Temperature => (&self.statuses.temperature, &self.statuses.temperature_logged),
            AdlChannel::Fan => (&self.statuses.fan, &self.statuses.fan_logged),
        };
        slot.set(Some(status));
        if status != ADL_OK && !logged.replace(true) {
            let label = match channel {
                AdlChannel::Activity => "activity",
                AdlChannel::Temperature => "temperature",
                AdlChannel::Fan => "fan",
            };
            eprintln!("ADL {label} read failed on adapter {} (status {status})", self.adapter);
        }
    }

    fn sample(&self) -> Map<String, Value> {
        let mut out = Map::new();
        match self.backend.activity(self.adapter) {
            Ok(activity) => {
                self.record(AdlChannel::Activity, ADL_OK);
                if let Some(mhz) = adl_clock_mhz(activity.engine_clock) { out.insert("gpuClockMhz".into(), json!(mhz)); }
                if let Some(mhz) = adl_clock_mhz(activity.memory_clock) { out.insert("memClockMhz".into(), json!(mhz)); }
                if plausible_util(activity.activity_percent) { out.insert("utilPct".into(), json!(activity.activity_percent)); }
            }
            Err(status) => self.record(AdlChannel::Activity, status),
        }
        match self.backend.temperature(self.adapter, ADL_THERMAL_CONTROLLER) {
            Ok(temperature) => {
                self.record(AdlChannel::Temperature, ADL_OK);
                if let Some(celsius) = adl_temp_c(temperature.temperature) { out.insert("tempC".into(), json!(celsius)); }
            }
            Err(status) => self.record(AdlChannel::Temperature, status),
        }
        match self.backend.fan_speed(self.adapter, ADL_THERMAL_CONTROLLER) {
            Ok(fan) => {
                if fan.speed_type != ADL_DL_FANCTRL_SPEED_TYPE_RPM {
                    // The driver ignores the RPM request and answers in percent.
                    self.record(AdlChannel::Fan, ADL_ERR_NOT_SUPPORTED);
                } else {
                    self.record(AdlChannel::Fan, ADL_OK);
                    if plausible_fan_rpm(fan.fan_speed) { out.insert("fanRpm".into(), json!([fan.fan_speed])); }
                }
            }
            Err(status) => self.record(AdlChannel::Fan, status),
        }
        out
    }

    fn diagnostics(&self) -> Map<String, Value> {
        let mut out = Map::new();
        out.insert("activityStatus".into(), json!(self.statuses.activity.get()));
        out.insert("temperatureStatus".into(), json!(self.statuses.temperature.get()));
        out.insert("fanStatus".into(), json!(self.statuses.fan.get()));
        out
    }

    fn close(&self) {
        if self.initialized.replace(false) {
            self.backend.destroy();
        }
    }

    fn device_info(&self) -> VendorDeviceInfo { VendorDeviceInfo::default() }
}

/// Loader used by `start_for_target`; tests inject a fake instead.
fn load_real_adl(bdf: Option<VendorBdf>, allow_single: bool) -> Option<Adl> {
    Adl::new_with(bdf, allow_single)
}

fn adl_bdf(buffer: &[u8], index: usize, stride: usize) -> Option<VendorBdf> {
    let base = index.checked_mul(stride)?;
    if base + 276 > buffer.len() { return None; }
    let read = |offset: usize| i32::from_le_bytes(buffer[base + offset..base + offset + 4].try_into().unwrap());
    let size = read(0);
    let (bus, device, function) = (read(264), read(268), read(272));
    if size <= 0 || !(0..=0xff).contains(&bus) || !(0..=0xff).contains(&device)
        || !(0..=7).contains(&function) || (bus == 0 && device == 0) { return None; }
    Some(VendorBdf { bus: bus as u32, device: device as u32, function: function as u32 })
}

impl Drop for Adl { fn drop(&mut self) { self.close(); } }

pub struct VendorTelemetry { inner: Inner }
enum Inner { Nvml(Nvml), Adl(Adl) }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VendorDeviceInfo { pub vram_bytes: Option<u64>, pub compute_cores: Option<u32> }

impl VendorTelemetry {
    /// `hint` is "nvidia", "amd", or None for auto-detection.
    pub fn start(hint: Option<&str>) -> Option<Self> { Self::start_for_target(None, hint) }

    /// Select the provider instance that matches the target's BDF. With one
    /// adapter for the vendor, index 0 is safe; with several, an unmatched
    /// target is an honest null rather than a wrong-device sample.
    pub fn start_for_target(target: Option<&Value>, hint: Option<&str>) -> Option<Self> {
        Self::start_for_target_with_loader(target, hint, &load_real_adl)
    }

    /// The ADL loader is injectable so tests can exercise create/count
    /// failures without loading atiadlxx.dll or touching a GPU.
    fn start_for_target_with_loader(
        target: Option<&Value>,
        hint: Option<&str>,
        load_adl: &dyn Fn(Option<VendorBdf>, bool) -> Option<Adl>,
    ) -> Option<Self> {
        let explicit_vendor = vendor_hint_for_target(target);
        if target.is_some() && explicit_vendor.is_none() { return None; }
        let hint = hint.or(explicit_vendor);
        let bdf = target_bdf(target);
        let allow_single = target.and_then(|target| target.get("vendorCount"))
            .and_then(Value::as_u64).unwrap_or(1) <= 1;
        match hint {
            Some("nvidia") => Nvml::new_with(bdf, allow_single).map(|nvml| Self { inner: Inner::Nvml(nvml) }),
            Some("amd") => load_adl(bdf, allow_single).map(|adl| Self { inner: Inner::Adl(adl) }),
            _ => Nvml::new_with(bdf, allow_single).map(|nvml| Self { inner: Inner::Nvml(nvml) })
                .or_else(|| load_adl(bdf, allow_single).map(|adl| Self { inner: Inner::Adl(adl) })),
        }
    }
    pub fn sample(&self) -> Map<String, Value> {
        match &self.inner { Inner::Nvml(nvml) => nvml.sample(), Inner::Adl(adl) => adl.sample() }
    }
    pub fn device_info(&self) -> VendorDeviceInfo {
        match &self.inner { Inner::Nvml(nvml) => nvml.device_info(), Inner::Adl(adl) => adl.device_info() }
    }
    /// ADL-only read statuses: the last OD5 result per channel
    /// (`activityStatus` / `temperatureStatus` / `fanStatus`). None for NVML.
    pub fn diagnostics(&self) -> Option<Map<String, Value>> {
        match &self.inner { Inner::Adl(adl) => Some(adl.diagnostics()), Inner::Nvml(_) => None }
    }
}
unsafe impl Send for VendorTelemetry {}

pub fn vendor_hint_for_target(target: Option<&Value>) -> Option<&'static str> {
    let vendor = target?.get("pciVendorId")?.as_str()?;
    let vendor = u32::from_str_radix(vendor.trim_start_matches("0x"), 16).ok()?;
    match vendor { 0x10de => Some("nvidia"), 0x1002 => Some("amd"), _ => None }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn layouts_match_the_vendor_sdk_x64_contract() {
        assert_eq!(std::mem::size_of::<NvmlUtilization>(), 8);
        assert_eq!(std::mem::size_of::<NvmlMemory>(), 24);
        assert_eq!(std::mem::size_of::<NvmlFieldValue>(), 32);
    }

    #[test]
    fn vendor_hints_are_limited_to_non_intel_ids() {
        assert_eq!(vendor_hint_for_target(Some(&json!({"pciVendorId":"0x000010de"}))), Some("nvidia"));
        assert_eq!(vendor_hint_for_target(Some(&json!({"pciVendorId":"0x00001002"}))), Some("amd"));
        assert_eq!(vendor_hint_for_target(Some(&json!({"pciVendorId":"0x00008086"}))), None);
        assert_eq!(vendor_hint_for_target(None), None);
    }

    #[test]
    fn target_and_provider_bdf_parsing_selects_the_requested_adapter() {
        let object = json!({"bdf":{"bus":1,"device":2,"function":3}});
        assert_eq!(target_bdf(Some(&object)), Some(VendorBdf { bus: 1, device: 2, function: 3 }));
        assert_eq!(target_bdf(Some(&json!({"bdf":"0000:01:02.3"}))), Some(VendorBdf { bus: 1, device: 2, function: 3 }));
        assert_eq!(parse_bdf_text("0000:0a:1f.7"), Some(VendorBdf { bus: 10, device: 31, function: 7 }));
        let mut adl = vec![0u8; 1572];
        adl[0..4].copy_from_slice(&1572i32.to_le_bytes());
        adl[264..268].copy_from_slice(&1i32.to_le_bytes());
        adl[268..272].copy_from_slice(&2i32.to_le_bytes());
        adl[272..276].copy_from_slice(&3i32.to_le_bytes());
        assert_eq!(adl_bdf(&adl, 0, 1572), Some(VendorBdf { bus: 1, device: 2, function: 3 }));
        assert_eq!(adl_bdf(&adl, 1, 1572), None);
    }

    // ---- AMD ADL OD5 ABI + fake-backend tests -------------------------

    #[test]
    fn adl_od5_structs_match_the_sdk_layout() {
        use std::mem::{offset_of, size_of};
        // ADLPMActivity: 10 x int32 = 40 bytes, iSize first.
        assert_eq!(size_of::<AdlPmActivity>(), 40);
        assert_eq!(offset_of!(AdlPmActivity, size), 0);
        assert_eq!(offset_of!(AdlPmActivity, engine_clock), 4);
        assert_eq!(offset_of!(AdlPmActivity, memory_clock), 8);
        assert_eq!(offset_of!(AdlPmActivity, vddc), 12);
        assert_eq!(offset_of!(AdlPmActivity, activity_percent), 16);
        assert_eq!(offset_of!(AdlPmActivity, current_performance_level), 20);
        assert_eq!(offset_of!(AdlPmActivity, current_bus_speed), 24);
        assert_eq!(offset_of!(AdlPmActivity, current_bus_lanes), 28);
        assert_eq!(offset_of!(AdlPmActivity, maximum_bus_lanes), 32);
        assert_eq!(offset_of!(AdlPmActivity, reserved), 36);
        // ADLTemperature: 8 bytes, iSize first, millidegrees at offset 4.
        assert_eq!(size_of::<AdlTemperature>(), 8);
        assert_eq!(offset_of!(AdlTemperature, size), 0);
        assert_eq!(offset_of!(AdlTemperature, temperature), 4);
        // ADLFanSpeedValue: 16 bytes, iSize first.
        assert_eq!(size_of::<AdlFanSpeedValue>(), 16);
        assert_eq!(offset_of!(AdlFanSpeedValue, size), 0);
        assert_eq!(offset_of!(AdlFanSpeedValue, speed_type), 4);
        assert_eq!(offset_of!(AdlFanSpeedValue, fan_speed), 8);
        assert_eq!(offset_of!(AdlFanSpeedValue, flags), 12);
    }

    #[test]
    fn adl_converters_apply_plausibility_gates() {
        assert_eq!(adl_clock_mhz(220_000), Some(2200.0));
        assert_eq!(adl_clock_mhz(0), None);
        assert_eq!(adl_clock_mhz(-1), None);
        assert_eq!(adl_temp_c(45_000), Some(45.0));
        assert_eq!(adl_temp_c(0), None);
        assert_eq!(adl_temp_c(999_000), None);
        assert!(plausible_util(0));
        assert!(plausible_util(100));
        assert!(!plausible_util(101));
        assert!(plausible_fan_rpm(1150));
        assert!(!plausible_fan_rpm(0));
        assert!(!plausible_fan_rpm(10_001));
    }

    #[derive(Default)]
    struct FakeAdlState {
        created: Cell<u32>,
        destroyed: Cell<u32>,
        malloc: Cell<usize>,
        malloc_block: Cell<usize>,
    }

    struct FakeAdl {
        state: Rc<FakeAdlState>,
        create_status: i32,
        destroy_available: bool,
        count: Result<i32, i32>,
        active: Result<i32, i32>,
        activity: Result<AdlPmActivity, i32>,
        temperature: Result<AdlTemperature, i32>,
        fan: Result<AdlFanSpeedValue, i32>,
    }

    impl FakeAdl {
        fn new(state: Rc<FakeAdlState>) -> Self {
            Self {
                state,
                create_status: ADL_OK,
                destroy_available: true,
                count: Ok(1),
                active: Ok(1),
                activity: Ok(AdlPmActivity::default()),
                temperature: Ok(AdlTemperature::default()),
                fan: Ok(AdlFanSpeedValue::default()),
            }
        }
    }

    impl AdlBackend for FakeAdl {
        fn has_destroy(&self) -> bool { self.destroy_available }
        fn create(&self, malloc: AdlMalloc) -> i32 {
            self.state.created.set(self.state.created.get() + 1);
            self.state.malloc.set(malloc as usize);
            // Prove the callback is callable and returns real memory.
            self.state.malloc_block.set(unsafe { malloc(16) } as usize);
            self.create_status
        }
        fn destroy(&self) { self.state.destroyed.set(self.state.destroyed.get() + 1); }
        fn adapter_count(&self) -> Result<i32, i32> { self.count }
        fn adapter_active(&self, _adapter: i32) -> Result<i32, i32> { self.active }
        fn adapter_info(&self, _buffer: &mut [u8]) -> Result<(), i32> { Err(ADL_ERR_NOT_SUPPORTED) }
        fn activity(&self, _adapter: i32) -> Result<AdlPmActivity, i32> { self.activity }
        fn temperature(&self, _adapter: i32, _controller: i32) -> Result<AdlTemperature, i32> { self.temperature }
        fn fan_speed(&self, _adapter: i32, _controller: i32) -> Result<AdlFanSpeedValue, i32> { self.fan }
    }

    fn open_fake(fake: FakeAdl) -> Option<Adl> { Adl::from_backend(Box::new(fake), None, true) }

    // Cross-lane key checklist (vendor-adl-abi.test.js mirrors this by
    // convention, not by a shared fixture): gpuClockMhz, memClockMhz,
    // utilPct, tempC, fanRpm - and never powerW on AMD.
    #[test]
    fn adl_sample_maps_od5_reads_without_power() {
        let state = Rc::new(FakeAdlState::default());
        let mut fake = FakeAdl::new(state.clone());
        fake.activity = Ok(AdlPmActivity {
            engine_clock: 220_000,
            memory_clock: 112_500,
            activity_percent: 42,
            ..Default::default()
        });
        fake.temperature = Ok(AdlTemperature { size: ADL_TEMPERATURE_SIZE, temperature: 45_000 });
        fake.fan = Ok(AdlFanSpeedValue {
            size: ADL_FAN_SPEED_VALUE_SIZE,
            speed_type: ADL_DL_FANCTRL_SPEED_TYPE_RPM,
            fan_speed: 1150,
            flags: 0,
        });
        let adl = open_fake(fake).expect("fake ADL session");
        let sample = adl.sample();
        assert_eq!(sample.len(), 5);
        assert_eq!(sample["gpuClockMhz"], json!(2200.0));
        assert_eq!(sample["memClockMhz"], json!(1125.0));
        assert_eq!(sample["utilPct"], json!(42));
        assert_eq!(sample["tempC"], json!(45.0));
        assert_eq!(sample["fanRpm"], json!([1150]));
        assert!(!sample.contains_key("powerW"));
        assert_eq!(adl.diagnostics()["activityStatus"], json!(ADL_OK));
        assert_eq!(adl.diagnostics()["temperatureStatus"], json!(ADL_OK));
        assert_eq!(adl.diagnostics()["fanStatus"], json!(ADL_OK));
        adl.close();
        assert_eq!(state.destroyed.get(), 1);
    }

    #[test]
    fn adl_unsupported_od5_calls_yield_an_empty_sample() {
        let state = Rc::new(FakeAdlState::default());
        let mut fake = FakeAdl::new(state.clone());
        fake.activity = Err(ADL_ERR_NOT_SUPPORTED);
        fake.temperature = Err(ADL_ERR_NOT_SUPPORTED);
        fake.fan = Err(ADL_ERR_NOT_SUPPORTED);
        let adl = open_fake(fake).expect("fake ADL session");
        assert!(adl.sample().is_empty());
        assert!(adl.sample().is_empty());
        assert_eq!(adl.diagnostics()["activityStatus"], json!(ADL_ERR_NOT_SUPPORTED));
        assert_eq!(adl.diagnostics()["temperatureStatus"], json!(ADL_ERR_NOT_SUPPORTED));
        assert_eq!(adl.diagnostics()["fanStatus"], json!(ADL_ERR_NOT_SUPPORTED));
    }

    #[test]
    fn adl_garbage_values_are_omitted() {
        let state = Rc::new(FakeAdlState::default());
        let mut fake = FakeAdl::new(state.clone());
        fake.activity = Ok(AdlPmActivity {
            engine_clock: 0,
            memory_clock: 0,
            activity_percent: 4242,
            ..Default::default()
        });
        fake.temperature = Ok(AdlTemperature { temperature: 0, ..Default::default() });
        fake.fan = Ok(AdlFanSpeedValue { fan_speed: 0, ..Default::default() });
        let adl = open_fake(fake).expect("fake ADL session");
        assert!(adl.sample().is_empty());
    }

    #[test]
    fn adl_create_failure_returns_none_from_start_for_target() {
        let state = Rc::new(FakeAdlState::default());
        let loader = {
            let state = state.clone();
            move |bdf: Option<VendorBdf>, allow_single: bool| {
                let mut fake = FakeAdl::new(state.clone());
                fake.create_status = -1; // ADL_ERR
                Adl::from_backend(Box::new(fake), bdf, allow_single)
            }
        };
        let target = json!({"pciVendorId":"0x00001002"});
        let started = VendorTelemetry::start_for_target_with_loader(Some(&target), None, &loader);
        assert!(started.is_none());
        assert_eq!(state.created.get(), 1);
        assert_eq!(state.destroyed.get(), 0);
    }

    #[test]
    fn adl_count_failure_destroys_once_and_returns_none() {
        let state = Rc::new(FakeAdlState::default());
        let loader = {
            let state = state.clone();
            move |bdf: Option<VendorBdf>, allow_single: bool| {
                let mut fake = FakeAdl::new(state.clone());
                fake.count = Err(ADL_ERR_NOT_SUPPORTED);
                Adl::from_backend(Box::new(fake), bdf, allow_single)
            }
        };
        let target = json!({"pciVendorId":"0x00001002"});
        let started = VendorTelemetry::start_for_target_with_loader(Some(&target), None, &loader);
        assert!(started.is_none());
        assert_eq!(state.created.get(), 1);
        assert_eq!(state.destroyed.get(), 1);
    }

    #[test]
    fn adl_close_is_idempotent() {
        let state = Rc::new(FakeAdlState::default());
        let adl = open_fake(FakeAdl::new(state.clone())).expect("fake ADL session");
        adl.close();
        adl.close();
        assert_eq!(state.destroyed.get(), 1);
    }

    #[test]
    fn adl_create_receives_non_null_malloc_callback() {
        let state = Rc::new(FakeAdlState::default());
        let adl = open_fake(FakeAdl::new(state.clone())).expect("fake ADL session");
        assert_ne!(state.malloc.get(), 0);
        assert_ne!(state.malloc_block.get(), 0);
        adl.close();
    }

    #[test]
    fn adl_malloc_callback_returns_non_null_aligned_memory() {
        let block = unsafe { adl_malloc(40) };
        assert!(!block.is_null());
        assert_eq!(block as usize % 16, 0);
        // Intentionally never freed: ADL offers no free callback by design.
    }

    #[test]
    fn adl_missing_destroy_blocks_create() {
        let state = Rc::new(FakeAdlState::default());
        let loader = {
            let state = state.clone();
            move |bdf: Option<VendorBdf>, allow_single: bool| {
                let mut fake = FakeAdl::new(state.clone());
                fake.destroy_available = false;
                Adl::from_backend(Box::new(fake), bdf, allow_single)
            }
        };
        let target = json!({"pciVendorId":"0x00001002"});
        let started = VendorTelemetry::start_for_target_with_loader(Some(&target), None, &loader);
        assert!(started.is_none());
        assert_eq!(state.created.get(), 0);
        assert_eq!(state.destroyed.get(), 0);
    }

    #[test]
    fn adl_zero_adapter_count_destroys_once_and_returns_none() {
        let state = Rc::new(FakeAdlState::default());
        let loader = {
            let state = state.clone();
            move |bdf: Option<VendorBdf>, allow_single: bool| {
                let mut fake = FakeAdl::new(state.clone());
                fake.count = Ok(0);
                Adl::from_backend(Box::new(fake), bdf, allow_single)
            }
        };
        let target = json!({"pciVendorId":"0x00001002"});
        let started = VendorTelemetry::start_for_target_with_loader(Some(&target), None, &loader);
        assert!(started.is_none());
        assert_eq!(state.created.get(), 1);
        assert_eq!(state.destroyed.get(), 1);
    }

    #[test]
    fn adl_fan_percent_speed_type_is_omitted() {
        let state = Rc::new(FakeAdlState::default());
        let mut fake = FakeAdl::new(state.clone());
        fake.fan = Ok(AdlFanSpeedValue { speed_type: 1, fan_speed: 1150, ..Default::default() });
        let adl = open_fake(fake).expect("fake ADL session");
        let sample = adl.sample();
        assert!(!sample.contains_key("fanRpm"));
        assert_eq!(adl.diagnostics()["fanStatus"], json!(ADL_ERR_NOT_SUPPORTED));

        // The same value with the RPM speed type is kept.
        let state = Rc::new(FakeAdlState::default());
        let mut fake = FakeAdl::new(state.clone());
        fake.fan = Ok(AdlFanSpeedValue {
            speed_type: ADL_DL_FANCTRL_SPEED_TYPE_RPM,
            fan_speed: 1150,
            ..Default::default()
        });
        let adl = open_fake(fake).expect("fake ADL session");
        assert_eq!(adl.sample()["fanRpm"], json!([1150]));
    }

    #[test]
    fn adl_mixed_valid_and_invalid_fields_are_filtered() {
        let state = Rc::new(FakeAdlState::default());
        let mut fake = FakeAdl::new(state.clone());
        fake.activity = Ok(AdlPmActivity {
            engine_clock: 220_000,
            memory_clock: 0,
            activity_percent: 42,
            ..Default::default()
        });
        fake.temperature = Ok(AdlTemperature { temperature: 0, ..Default::default() });
        fake.fan = Ok(AdlFanSpeedValue {
            speed_type: ADL_DL_FANCTRL_SPEED_TYPE_RPM,
            fan_speed: 1150,
            ..Default::default()
        });
        let adl = open_fake(fake).expect("fake ADL session");
        let sample = adl.sample();
        assert_eq!(sample.len(), 3);
        assert_eq!(sample["gpuClockMhz"], json!(2200.0));
        assert_eq!(sample["utilPct"], json!(42));
        assert_eq!(sample["fanRpm"], json!([1150]));
        assert!(!sample.contains_key("memClockMhz"));
        assert!(!sample.contains_key("tempC"));
    }
}
