//! Native LibreHardwareMonitor telemetry lanes. The renderer-facing sample
//! shape and cadence mirror ipc-core's LHM branch; composed samples are also
//! relayed to the compatibility broker so the RTSS OSD publisher stays live
//! until it is ported.
use arc_power_tauri::backend::{
    cpu_frequency::{CpuFreqSource, CpuFrequency},
    d3dkmt_util::D3dkmtGpuUtil,
    driver_package,
    gpu_devices,
    gpu_memory,
    gpu_telemetry::VramTempResolver,
    igcl_runtime::{IgclRuntime, VramTempReading, VramTempStatus},
    lhm_bridge::{self, LhmTelemetry},
    memory,
    native_store::NativeStore,
    pawnio,
    pdh_gpu_engine::{self, PdhGpuEngine},
    settings::TELEMETRY_POLL_MS_DEFAULT,
    vendor_telemetry::{vendor_hint_for_target, VendorTelemetry},
    wire::{self, WireValue},
};
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Emitter, Runtime};

const DEFAULT_POLL_MS: u64 = TELEMETRY_POLL_MS_DEFAULT;
const MIN_POLL_MS: u64 = 100;
const MAX_POLL_MS: u64 = 2000;

/// Mock runs must not initialize IGCL (a live hardware read) just because a
/// fixture names an Intel adapter. The host sets this once at startup.
static IGCL_TELEMETRY_ENABLED: AtomicBool = AtomicBool::new(true);
pub fn set_igcl_telemetry_enabled(enabled: bool) {
    IGCL_TELEMETRY_ENABLED.store(enabled, Ordering::Release);
}

#[derive(Clone, Copy)]
enum VendorChoice { Disabled, Auto, Nvidia, Amd }

fn vendor_choice(target: Option<&Value>) -> VendorChoice {
    match target {
        Some(target) => match vendor_hint_for_target(Some(target)) {
            Some("nvidia") => VendorChoice::Nvidia,
            Some("amd") => VendorChoice::Amd,
            _ => VendorChoice::Disabled,
        },
        None => VendorChoice::Auto,
    }
}

/// The native action a telemetry channel selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChannelRoute { Start, Stop, Latest, OverlayStart }

/// Pure routing for a telemetry channel.
///
/// Ownership is a property of the channel alone: the composed sample's CPU
/// clock (PDH -> NtPowerInformation -> registry), D3DKMT used-VRAM/utilization
/// and the ADL/NVML vendor lane never touch LibreHardwareMonitor, so a missing
/// bridge must keep the channel on the native hub instead of handing it to the
/// compatibility broker. Routed here without any bridge input, so no caller
/// can turn bridge availability back into an ownership gate.
fn route_channel(channel: &str) -> Option<ChannelRoute> {
    match channel {
        "telemetry-start" => Some(ChannelRoute::Start),
        "telemetry-stop" => Some(ChannelRoute::Stop),
        "telemetry-latest" => Some(ChannelRoute::Latest),
        "overlay-telemetry-start" => Some(ChannelRoute::OverlayStart),
        _ => None,
    }
}

struct Lane {
    latest: Arc<Mutex<Option<Value>>>,
    stop: Arc<AtomicBool>,
    started: bool,
}

pub struct TelemetryHub {
    lhm: Arc<Mutex<LhmTelemetry>>,
    d3dkmt: Arc<Mutex<D3dkmtGpuUtil>>,
    pdh: Arc<Mutex<Option<PdhGpuEngine>>>,
    /// Read-only system-wide used-VRAM fallback (D3DKMT segment bytes),
    /// shared by every lane; the kernel call takes the adapter LUID directly.
    gpu_memory: Arc<Mutex<gpu_memory::D3dkmtVideoMemory>>,
    host_events: mpsc::SyncSender<(String, String, Value)>,
    main: Mutex<HashMap<Option<u64>, Lane>>,
    overlay: Mutex<HashMap<u64, Lane>>,
    owners: Mutex<HashMap<String, Vec<Value>>>,
    generation: AtomicU64,
}

impl TelemetryHub {
    pub fn new(host_events: mpsc::SyncSender<(String, String, Value)>) -> Self {
        let lhm = LhmTelemetry::new();
        Self {
            lhm: Arc::new(Mutex::new(lhm)),
            d3dkmt: Arc::new(Mutex::new(D3dkmtGpuUtil::new())),
            pdh: Arc::new(Mutex::new(PdhGpuEngine::new())),
            gpu_memory: Arc::new(Mutex::new(gpu_memory::D3dkmtVideoMemory::new())),
            host_events,
            main: Mutex::new(HashMap::new()),
            overlay: Mutex::new(HashMap::new()),
            owners: Mutex::new(HashMap::new()),
            generation: AtomicU64::new(0),
        }
    }

    /// Read-only latest composed sample for a main telemetry lane, while it
    /// is fresh. Stability Lab and Arc Sleep's adaptive load sampler use this
    /// without taking ownership of the renderer's lane; a stopped or stalled
    /// lane must not keep feeding a stale utilization value (adaptive load
    /// treats anything older than five seconds as unavailable).
    pub fn latest_for_device(&self, device_id: u64) -> Option<Value> {
        let sample = self.main.lock().ok()?
            .get(&Some(device_id))
            .and_then(|lane| lane.latest.lock().ok().and_then(|value| value.clone()))?;
        sample_is_fresh(&sample, now_ms()).then_some(sample)
    }

    /// Ensure the selected device has a live main telemetry lane. Stability
    /// Lab uses this before sampling instead of silently treating a cold lane
    /// as zero utilization.
    pub fn ensure_for_device<R: Runtime>(&self, device_id: u64, app: &AppHandle<R>, store: &NativeStore) -> Result<(), String> {
        // The lane is not gated on the optional LHM bridge: CPU frequency,
        // D3DKMT VRAM/utilization and the vendor lanes do not need it.
        let mut lanes = self.main.lock().map_err(|_| "telemetry lane lock failed")?;
        if lanes.get(&Some(device_id)).is_some_and(|lane| lane.started) { return Ok(()); }
        if let Some(lane) = lanes.remove(&Some(device_id)) { lane.stop.store(true, Ordering::Release); }
        let target = device_target(device_id).ok_or("selected device is unavailable")?;
        let device_key = target["deviceKey"].as_str().map(str::to_owned);
        let choice = vendor_choice(Some(&target));
        let generation = self.next_generation();
        let lane = spawn_lane(app.clone(), self.lhm.clone(), self.d3dkmt.clone(), self.pdh.clone(),
            self.gpu_memory.clone(), self.host_events.clone(), Some(device_id), Some(target), device_key, choice,
            poll_ms(store), generation);
        if !lane.started { return Err("main telemetry lane thread could not start".into()); }
        lanes.insert(Some(device_id), lane);
        Ok(())
    }

    /// Telemetry channels belong to the native hub even when the optional
    /// LibreHardwareMonitor bridge is missing.
    ///
    /// The composed sample's CPU clock (PDH -> NtPowerInformation ->
    /// registry), D3DKMT used-VRAM/utilization and the ADL/NVML vendor lane do
    /// not touch LHM at all. Delegating these channels to the compatibility
    /// broker on an LHM-locate failure left every generic metric dead on a
    /// native-only install, so the bridge is an optional input, never an
    /// ownership gate: `self.lhm.available()` must not short-circuit here.
    pub fn handle<R: Runtime>(&self, channel: &str, args: &Value, app: &AppHandle<R>, store: &NativeStore) -> Option<Result<Value, String>> {
        match route_channel(channel)? {
            ChannelRoute::Start => Some(self.telemetry_start(args, app, store)),
            ChannelRoute::Stop => Some(self.telemetry_stop(args)),
            ChannelRoute::Latest => Some(self.telemetry_latest(args, app, store)),
            ChannelRoute::OverlayStart => Some(self.overlay_start(args, app, store)),
        }
    }

    fn telemetry_start<R: Runtime>(&self, args: &Value, app: &AppHandle<R>, store: &NativeStore) -> Result<Value, String> {
        let items = args_array(args)?;
        if items.len() > 2 { return Err("telemetry-start expects a device id and optional options".into()); }
        let device_id = match items.first() {
            None | Some(WireValue::Undefined) | Some(WireValue::Null) => None,
            Some(WireValue::Number(number)) => Some(number.as_u64().ok_or("telemetry-start: invalid device id")?),
            _ => return Err("telemetry-start: invalid device id".into()),
        };
        let poll_ms = poll_ms(store);
        let target = device_id.and_then(device_target);
        let device_key = target.as_ref().and_then(|target| target["deviceKey"].as_str().map(str::to_owned));
        let choice = vendor_choice(target.as_ref());
        let _ = self.host_events.try_send(("main".to_owned(), "telemetry-target".to_owned(),
            json!({"target": target.clone().unwrap_or(Value::Null)})));
        self.stop_main(device_id);
        let generation = self.next_generation();
        let lane = spawn_lane(app.clone(), self.lhm.clone(), self.d3dkmt.clone(), self.pdh.clone(), self.gpu_memory.clone(), self.host_events.clone(), device_id,
            target, device_key, choice, poll_ms, generation);
        self.main.lock().map_err(|_| "telemetry lane lock failed")?.insert(device_id, lane);
        Ok(undefined())
    }

    fn telemetry_stop(&self, args: &Value) -> Result<Value, String> {
        let items = args_array(args)?;
        if items.len() > 2 { return Err("telemetry-stop expects a device id and optional options".into()); }
        let device_id = match items.first() {
            None | Some(WireValue::Undefined) | Some(WireValue::Null) => None,
            Some(WireValue::Number(number)) => Some(number.as_u64().ok_or("telemetry-stop: invalid device id")?),
            _ => return Err("telemetry-stop: invalid device id".into()),
        };
        self.stop_main(device_id);
        Ok(undefined())
    }

    fn telemetry_latest<R: Runtime>(&self, args: &Value, app: &AppHandle<R>, store: &NativeStore) -> Result<Value, String> {
        let items = args_array(args)?;
        if items.len() != 1 { return Err("telemetry-latest expects one device id".into()); }
        let WireValue::Number(number) = &items[0] else { return Err("telemetry-latest: invalid device id".into()); };
        let device_id = number.as_u64().ok_or("telemetry-latest: invalid device id")?;
        let existing = self.main.lock().map_err(|_| "telemetry lane lock failed")?
            .get(&Some(device_id)).and_then(|lane| lane.latest.lock().ok().and_then(|value| value.clone()));
        if let Some(sample) = existing { return wire::encode_json(&sample); }
        // A panel can open before the main renderer's first start. Start the
        // missing lane synchronously (the first sample follows on its thread)
        // and return null, matching a cold snapshot.
        let poll_ms = poll_ms(store);
        let target = device_target(device_id);
        let device_key = target.as_ref().and_then(|target| target["deviceKey"].as_str().map(str::to_owned));
        let choice = vendor_choice(target.as_ref());
        let generation = self.next_generation();
        let lane = spawn_lane(app.clone(), self.lhm.clone(), self.d3dkmt.clone(), self.pdh.clone(), self.gpu_memory.clone(), self.host_events.clone(), Some(device_id),
            target, device_key, choice, poll_ms, generation);
        self.main.lock().map_err(|_| "telemetry lane lock failed")?.insert(Some(device_id), lane);
        wire::encode_json(&Value::Null)
    }

    pub fn set_rtss_overlay_targets<R: Runtime>(&self, app: &AppHandle<R>, store: &NativeStore, device_keys: Vec<Value>, force: bool) {
        const OWNER: &str = "native-rtss";
        let unchanged = self.owners.lock().map(|owners| {
            owners.get(OWNER).map_or(device_keys.is_empty(), |previous| *previous == device_keys)
        }).unwrap_or(true);
        if unchanged && !force { return; }
        if let Ok(args) = wire::encode_json(&json!([{"owner":OWNER,"deviceKeys":device_keys}])) {
            if let Err(error) = self.overlay_start(&args, app, store) {
                eprintln!("[overlay] could not update RTSS telemetry targets: {error}");
            }
        }
    }

    fn overlay_start<R: Runtime>(&self, args: &Value, app: &AppHandle<R>, store: &NativeStore) -> Result<Value, String> {
        let items = args_array(args)?;
        if items.len() != 1 { return Err("overlay-telemetry-start expects one request".into()); }
        let request = items[0].clone().into_json()?;
        let (owner, requests) = match &request {
            Value::Array(values) => ("legacy".to_owned(), values.clone()),
            Value::Object(object) => {
                let owner = object.get("owner").and_then(Value::as_str).map(str::trim)
                    .filter(|owner| !owner.is_empty()).unwrap_or("legacy").to_owned();
                let requests = object.get("deviceKeys").and_then(Value::as_array)
                    .ok_or("overlay telemetry request must contain device keys or device ids")?.clone();
                (owner, requests)
            }
            _ => return Err("overlay telemetry request must contain device keys or device ids".into()),
        };
        if requests.iter().any(|value| !matches!(value, Value::Number(number) if number.as_u64().is_some())
            && !matches!(value, Value::String(text) if !text.is_empty() && text.len() <= 256)) {
            return Err("overlay telemetry request must contain device keys or non-negative device ids".into());
        }
        self.owners.lock().map_err(|_| "telemetry owner lock failed")?.insert(owner, requests);
        let union: Vec<Value> = {
            let owners = self.owners.lock().map_err(|_| "telemetry owner lock failed")?;
            let mut union = Vec::new();
            for value in owners.values().flatten() {
                if !union.contains(value) { union.push(value.clone()); }
            }
            union
        };
        // Stop and reconcile like startOverlayTelemetry: an explicit request
        // replaces the previous secondary-lane set.
        {
            let mut lanes = self.overlay.lock().map_err(|_| "telemetry lane lock failed")?;
            for (_, lane) in lanes.drain() { lane.stop.store(true, Ordering::Release); }
        }
        let devices = device_rows().unwrap_or_default();
        let poll_ms = poll_ms(store);        let mut lanes = self.overlay.lock().map_err(|_| "telemetry lane lock failed")?;
        for request in union {
            let matched = match &request {
                Value::Number(number) => number.as_u64().and_then(|id| devices.iter().find(|device| device["id"].as_u64() == Some(id))),
                Value::String(key) => devices.iter().find(|device| {
                    device["deviceKey"].as_str() == Some(key)
                        || device.get("deviceKeys").and_then(Value::as_array).is_some_and(|keys| keys.iter().any(|value| value.as_str() == Some(key)))
                }),
                _ => None,
            };
            let Some(device) = matched else { continue; };
            let Some(device_id) = device["id"].as_u64() else { continue; };
            if lanes.contains_key(&device_id) { continue; }
            let device_key = device["deviceKey"].as_str().map(str::to_owned);
            let choice = vendor_choice(Some(device));
            let generation = self.next_generation();
            let lane = spawn_lane(app.clone(), self.lhm.clone(), self.d3dkmt.clone(), self.pdh.clone(), self.gpu_memory.clone(), self.host_events.clone(), Some(device_id),
                Some(device.clone()), device_key, choice, poll_ms, generation);
            lanes.insert(device_id, lane);
        }
        Ok(undefined())
    }

    fn stop_main(&self, device_id: Option<u64>) {
        if let Ok(mut lanes) = self.main.lock() {
            if let Some(lane) = lanes.remove(&device_id) { lane.stop.store(true, Ordering::Release); }
        }
    }

    fn next_generation(&self) -> u64 { self.generation.fetch_add(1, Ordering::SeqCst) + 1 }
}

/// One shared IGCL worker for the whole process. IGCL initialization is
/// process-global, so the main and overlay lanes sample the same adapter
/// through one runtime instead of racing a second `ctlInit`.
#[derive(Default)]
struct IgclVramState {
    key: Option<String>,
    source: Option<(IgclRuntime, usize)>,
    last_attempt_ms: u128,
    last_used_ms: u128,
    last_error: Option<String>,
}
static IGCL_VRAM: std::sync::OnceLock<Mutex<IgclVramState>> = std::sync::OnceLock::new();
const IGCL_RETRY_MS: u128 = 30_000;
/// A second lane for a different Intel adapter must not tear down the active
/// process-global IGCL runtime every poll. After this idle window a genuine
/// device switch can take it over.
const IGCL_OTHER_ADAPTER_MS: u128 = 5_000;

fn igcl_vram_state() -> &'static Mutex<IgclVramState> {
    IGCL_VRAM.get_or_init(|| Mutex::new(IgclVramState::default()))
}

fn is_intel_target(target: &Value) -> bool {
    target.get("pciVendorId").and_then(Value::as_str)
        .map(|value| value.trim().trim_start_matches("0x"))
        .and_then(|value| u32::from_str_radix(value, 16).ok())
        == Some(0x8086)
}

fn target_bdf(target: &Value) -> Option<(u8, u8, u8)> {
    let bdf = target.get("bdf")?;
    Some((bdf.get("bus")?.as_u64()?.try_into().ok()?,
        bdf.get("device")?.as_u64()?.try_into().ok()?,
        bdf.get("function").and_then(Value::as_u64).unwrap_or(0).try_into().ok()?))
}

/// Rebuild IGCL's raw LUID hex from the renderer spelling
/// `0x{high:08x}:0x{low:08x}` (see gpu_devices::luid_parts).
fn luid_native_hex(text: &str) -> Option<String> {
    let (high, low) = text.split_once(':')?;
    let high = u32::from_str_radix(high.trim().trim_start_matches("0x"), 16).ok()? as u64;
    let low = u32::from_str_radix(low.trim().trim_start_matches("0x"), 16).ok()? as u64;
    let value = (high << 32) | low;
    Some(value.to_le_bytes().iter().map(|byte| format!("{byte:02x}")).collect())
}

fn adapter_index(runtime: &IgclRuntime, target: &Value) -> Option<usize> {
    let adapters = &runtime.info().adapters;
    if let Some((bus, device, function)) = target_bdf(target) {
        if let Some(adapter) = adapters.iter().find(|adapter|
            adapter.bus == bus && adapter.device == device && adapter.function == function) {
            return Some(adapter.index);
        }
    }
    if let Some(luid) = target.get("luid").and_then(Value::as_str).and_then(luid_native_hex) {
        if let Some(adapter) = adapters.iter().find(|adapter| adapter.luid.as_deref() == Some(luid.as_str())) {
            return Some(adapter.index);
        }
    }
    // Only a single-adapter package is unambiguous without a physical match.
    (adapters.len() == 1).then(|| adapters[0].index)
}

fn start_igcl_source(target: &Value) -> Result<(IgclRuntime, usize), String> {
    let discovery = driver_package::discover_active_intel_display_packages()
        .map_err(|error| error.to_string())?;
    if discovery.packages.is_empty() {
        return Err(format!("no active Intel display package ({:?})", discovery.status));
    }
    let mut errors = Vec::new();
    for package in discovery.packages {
        match IgclRuntime::start(&package.instance_id) {
            Ok(runtime) => match adapter_index(&runtime, target) {
                Some(index) => return Ok((runtime, index)),
                None => errors.push(format!("{}: adapter not present in the package", package.instance_id)),
            },
            Err(error) => errors.push(format!("{}: {error}", package.instance_id)),
        }
    }
    Err(errors.join("; "))
}

fn now_ms_u128() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_millis()).unwrap_or(0)
}

/// Sample the shared IGCL VRAM-temperature read. A start/sample failure is a
/// classified read failure, never a silent null; it is retried after a bounded
/// backoff so a transient driver conflict does not hide the lane forever.
fn igcl_vram_reading(target: &Value) -> VramTempReading {
    let key = target.get("deviceKey").and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| Some(format!("{}:{}", target.get("pciVendorId").and_then(Value::as_str).unwrap_or(""),
            target.get("pciDeviceId").and_then(Value::as_str).unwrap_or(""))))
        .unwrap_or_default();
    let Ok(mut state) = igcl_vram_state().lock() else {
        return VramTempReading::read_failed("igcl", 0, 0, "IGCL telemetry lock failed");
    };
    let now = now_ms_u128();
    if state.key.as_deref() != Some(key.as_str()) {
        if state.source.is_some() && now.saturating_sub(state.last_used_ms) < IGCL_OTHER_ADAPTER_MS {
            return VramTempReading::read_failed("igcl", 0, 0,
                "IGCL telemetry is already active for another adapter; this lane uses the LHM fallback");
        }
        state.source = None;
        state.last_error = None;
        state.last_attempt_ms = 0;
        state.last_used_ms = 0;
        state.key = Some(key);
    }
    if let Some((runtime, index)) = state.source.as_ref() {
        let reading = match runtime.sample(*index) {
            Ok(raw) => raw.vram_temp,
            Err(error) => {
                state.source = None;
                state.last_attempt_ms = now;
                state.last_error = Some(error.to_string());
                return VramTempReading::read_failed("igcl", 0, 0, error.to_string());
            }
        };
        if reading.status != VramTempStatus::ReadFailed { state.last_used_ms = now; }
        return reading;
    }
    if let Some(error) = state.last_error.as_ref() {
        if now.saturating_sub(state.last_attempt_ms) < IGCL_RETRY_MS {
            return VramTempReading::read_failed("igcl", 0, 0, error.clone());
        }
    }
    state.last_attempt_ms = now;
    match start_igcl_source(target) {
        Ok((runtime, index)) => {
            state.last_error = None;
            let reading = runtime.sample(index).map(|raw| raw.vram_temp)
                .unwrap_or_else(|error| {
                    state.last_error = Some(error.to_string());
                    VramTempReading::read_failed("igcl", 0, 0, error.to_string())
                });
            if reading.status == VramTempStatus::ReadFailed {
                state.source = None;
            } else {
                state.source = Some((runtime, index));
                state.last_used_ms = now;
            }
            reading
        }
        Err(error) => {
            state.last_error = Some(error.clone());
            VramTempReading::read_failed("igcl", 0, 0, error)
        }
    }
}

fn vram_diagnostic(reading: &VramTempReading, lhm: Option<f64>) -> String {
    format!("igcl status={} api={} size={} version={} supported={} type={:?} raw={:?} detail={:?} lhm={lhm:?}",
        reading.status.as_str(), reading.api, reading.struct_size, reading.struct_version,
        reading.raw_supported, reading.raw_type, reading.raw_value, reading.detail)
}

fn spawn_lane<R: Runtime>(
    app: AppHandle<R>,
    lhm: Arc<Mutex<LhmTelemetry>>,
    d3dkmt: Arc<Mutex<D3dkmtGpuUtil>>,
    pdh: Arc<Mutex<Option<PdhGpuEngine>>>,
    gpu_memory: Arc<Mutex<gpu_memory::D3dkmtVideoMemory>>,
    host_events: mpsc::SyncSender<(String, String, Value)>,
    device_id: Option<u64>,
    target: Option<Value>,
    device_key: Option<String>,
    vendor_choice: VendorChoice,
    poll_ms: u64,
    generation: u64,
) -> Lane {
    let latest = Arc::new(Mutex::new(None));
    let stop = Arc::new(AtomicBool::new(false));
    let thread_latest = latest.clone();
    let thread_stop = stop.clone();
    let started = thread::Builder::new().name("arc-telemetry".into()).spawn(move || {
        pawnio::ensure_installed_once_async();
        let vendor = match vendor_choice {
            VendorChoice::Disabled => None,
            VendorChoice::Auto => VendorTelemetry::start_for_target(target.as_ref(), None),
            VendorChoice::Nvidia => VendorTelemetry::start_for_target(target.as_ref(), Some("nvidia")),
            VendorChoice::Amd => VendorTelemetry::start_for_target(target.as_ref(), Some("amd")),
        };
        // One estimator per lane: each PDH read then spans this lane's own poll
        // interval instead of racing another lane's collect.
        let mut cpu_frequency = CpuFrequency::new();
        // Per-lane source stickiness: the shared IGCL worker is process-wide,
        // but each lane keeps its own resolved VRAM source.
        let mut vram_resolver = VramTempResolver::default();
        let mut vram_note: Option<String> = None;
        // Log source transitions as well as publishing the source on each sample.
        let mut cpu_freq_note: Option<CpuFreqSource> = None;
        while !thread_stop.load(Ordering::Acquire) {
            let (mut sample, cpu_freq_source) = compose_sample(&lhm, &mut cpu_frequency, target.as_ref(), device_id, device_key.as_deref(), generation);
            if cpu_freq_source != cpu_freq_note {
                match cpu_freq_source {
                    Some(source) => eprintln!("[telemetry] cpu_freq_source={} (device={})",
                        source.label(), device_key.as_deref().unwrap_or("system")),
                    None => eprintln!("[telemetry] cpu_freq_source=none (all sources absent; device={})",
                        device_key.as_deref().unwrap_or("system")),
                }
                cpu_freq_note = cpu_freq_source;
            }
            if let Some(vendor) = vendor.as_ref() { merge_vendor(&mut sample, &vendor.sample()); }
            // D3DKMT segment bytes are the non-PDH used-VRAM fallback: they
            // fill only after LHM and the vendor merge left gpuMemUsedBytes
            // absent or null.
            apply_gpu_memory(&mut sample, target.as_ref(), &gpu_memory);
            apply_gpu_utilization(&mut sample, target.as_ref(), &d3dkmt, &pdh);
            // IGCL is the primary VRAM source; the LHM mapper already ran and
            // only contributes its adapter-matched memory-junction sensor when
            // the IGCL item is absent. The resolved value is written back so
            // the Monitoring tile, overlay and monitor log all see it.
            if IGCL_TELEMETRY_ENABLED.load(Ordering::Acquire) {
                if let Some(target) = target.as_ref().filter(|target| is_intel_target(target)) {
                    let igcl = igcl_vram_reading(target);
                    let lhm_vram = sample.get("vramTempC").and_then(Value::as_f64)
                        .filter(|value| value.is_finite());
                    let resolved = vram_resolver.resolve(Some(&igcl), lhm_vram);
                    if let Some(object) = sample.as_object_mut() {
                        object.insert("vramTempC".into(), resolved.value.map_or(Value::Null, |value| json!(value)));
                        object.insert("vramTempSource".into(), resolved.source.map_or(Value::Null, |source| json!(source)));
                        object.insert("vramTempStatus".into(), json!(resolved.status.as_str()));
                        object.insert("vramTempDetail".into(), resolved.value.is_none()
                            .then(|| resolved.detail.clone().unwrap_or_else(|| "no IGCL or LHM VRAM temperature".into()))
                            .map_or(Value::Null, Value::String));
                    }
                    let note = match (resolved.value, resolved.source) {
                        (Some(_), Some(source)) => format!("source={source}"),
                        _ => format!("unresolved: {}", vram_diagnostic(&igcl, lhm_vram)),
                    };
                    if vram_note.as_deref() != Some(note.as_str()) {
                        eprintln!("[telemetry] VRAM temperature {note} (device={})",
                            target.get("name").and_then(Value::as_str).unwrap_or("Intel GPU"));
                        vram_note = Some(note);
                    }
                }
            }
            // Compose once, then publish the same sample to three sinks. The
            // wire form is built from a borrow (no temporary [sample] clone);
            // the host event queue owns a plain Value, so it takes the single
            // remaining clone, and the composed sample moves into the latest
            // slot afterwards.
            let wire_args = wire::encode_args_with_one(&sample).ok();
            if let Some(args) = wire_args {
                let _ = app.emit("arc-power:broker-event", json!({"channel":"telemetry:sample","args":args}));
            }
            let _ = host_events.try_send(("main".to_owned(), "telemetry-sample".to_owned(), sample.clone()));
            if let Ok(mut slot) = thread_latest.lock() { *slot = Some(sample); }
            let mut remaining = poll_ms;
            while remaining > 0 && !thread_stop.load(Ordering::Acquire) {
                let step = remaining.min(50);
                thread::sleep(Duration::from_millis(step));
                remaining = remaining.saturating_sub(step);
            }
        }
    }).is_ok();
    Lane { latest, stop, started }
}

fn compose_sample(lhm: &Arc<Mutex<LhmTelemetry>>, cpu_frequency: &mut CpuFrequency, target: Option<&Value>, device_id: Option<u64>, device_key: Option<&str>, generation: u64) -> (Value, Option<CpuFreqSource>) {
    // LHM opens its hardware once at bridge startup. Wait to start that bridge
    // until the one-time PawnIO ensure attempt completes, without holding up
    // GPU/PDH sampling or blocking the telemetry-start RPC.
    let payload = pawnio::ensure_attempt_finished()
        .then(|| lhm.lock().ok().and_then(|mut bridge| bridge.sample().ok()))
        .flatten();
    let mut sample = compose_from_payload_with_memory(payload.as_ref(), target, device_id, device_key, generation,
        memory::detect_used_physical_bytes());
    let source = apply_cpu_frequency(&mut sample, cpu_frequency);
    (sample, source)
}

/// Fill a missing CPU clock from the ordered source chain. LHM's MSR maximum
/// wins whenever the sample already carries a positive `cpuFreqMhz`; otherwise
/// the PDH estimate, `NtPowerInformation` and finally the labelled registry
/// base clock are tried in that order. When every source is absent the field
/// stays absent rather than becoming a fabricated zero.
///
/// Publish the source alongside the value and return it for the host log.
fn apply_cpu_frequency(sample: &mut Value, cpu_frequency: &mut CpuFrequency) -> Option<CpuFreqSource> {
    let measured = sample.get("cpuFreqMhz").and_then(Value::as_f64).filter(|mhz| mhz.is_finite() && *mhz > 0.0);
    let reading = measured.map(|mhz| (mhz, CpuFreqSource::LhmMsr))
        .or_else(|| cpu_frequency.sample_reading().map(|reading| (reading.mhz, reading.source)));
    let sample = sample.as_object_mut()?;
    match reading {
        Some((mhz, source)) => {
            sample.insert("cpuFreqMhz".into(), json!(mhz));
            sample.insert("cpuFreqSource".into(), json!(source.label()));
            Some(source)
        }
        None => {
            sample.remove("cpuFreqMhz");
            sample.remove("cpuFreqSource");
            None
        }
    }
}

/// Fill `gpuMemUsedBytes` from the D3DKMT segment reader when the field is
/// still absent after the LHM and vendor merges. A missing LUID, a failed
/// query or a zero total is an honest null, never a zero.
fn apply_gpu_memory(
    sample: &mut Value,
    target: Option<&Value>,
    gpu_memory: &Arc<Mutex<gpu_memory::D3dkmtVideoMemory>>,
) {
    let Ok(mut reader) = gpu_memory.lock() else { return; };
    gpu_memory::apply_gpu_memory(sample, target, &mut *reader);
}

#[cfg(test)]
fn compose_from_payload(payload: Option<&Value>, target: Option<&Value>, device_id: Option<u64>, device_key: Option<&str>, generation: u64) -> Value {
    compose_from_payload_with_memory(payload, target, device_id, device_key, generation, None)
}

fn compose_from_payload_with_memory(payload: Option<&Value>, target: Option<&Value>, device_id: Option<u64>, device_key: Option<&str>, generation: u64, memory_used_bytes: Option<u64>) -> Value {
    let mut sample = Map::new();
    sample.insert("t".into(), json!(now_ms()));
    sample.insert("deviceId".into(), device_id.map_or(Value::Null, |id| json!(id)));
    sample.insert("deviceKey".into(), device_key.map_or(Value::Null, |key| json!(key)));
    sample.insert("deviceKeys".into(), device_key.map_or(Value::Null, |key| json!([key])));
    sample.insert("deviceName".into(), target.and_then(|target| target["name"].as_str()).map_or(Value::Null, |name| json!(name)));
    if let Some(vram) = target.and_then(|target| target["vramBytes"].as_f64()).filter(|value| *value > 0.0) {
        sample.insert("vramTotalBytes".into(), json!(vram));
    }
    sample.insert("sessionGeneration".into(), json!(generation));
    if let Some(payload) = payload {
        for (key, value) in lhm_bridge::map_snapshot(payload, target) { sample.insert(key, value); }
    }
    // Match Electron's hybrid lane precedence: a real LHM memory sensor wins;
    // otherwise use the fast GlobalMemoryStatusEx total-minus-available value.
    // When both sources fail, publish null instead of an LHM placeholder.
    if sample.get("memoryUsedBytes").is_none_or(Value::is_null) {
        sample.insert("memoryUsedBytes".into(), memory_used_bytes.map_or(Value::Null, |bytes| json!(bytes as f64)));
    }
    if let Some(util) = sample.get("gpuUtilPct").cloned() { sample.insert("utilPct".into(), util); }
    Value::Object(sample)
}

fn merge_vendor(sample: &mut Value, vendor: &Map<String, Value>) {
    let Some(sample) = sample.as_object_mut() else { return; };
    for (key, value) in vendor { sample.insert(key.clone(), value.clone()); }
    if let Some(utilization) = sample.get("utilPct").cloned() {
        sample.insert("gpuUtilPct".into(), utilization);
        sample.remove("gpuUtilSource");
    }
}

fn combined_gpu_utilization(d3dkmt: Option<f64>, pdh: Option<f64>) -> Option<f64> {
    match (d3dkmt, pdh) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

fn apply_gpu_utilization(
    sample: &mut Value,
    target: Option<&Value>,
    d3dkmt: &Arc<Mutex<D3dkmtGpuUtil>>,
    pdh: &Arc<Mutex<Option<PdhGpuEngine>>>,
) {
    let Some(luid) = target.and_then(pdh_gpu_engine::luid_from_target) else { return; };
    let detail = d3dkmt.lock().ok().and_then(|mut reader| reader.sample_detail(luid))
        .filter(|detail| !detail.nodes.is_empty());
    let d3dkmt_util = detail.as_ref().and_then(|detail| detail.nodes.iter().map(|node| node.pct).reduce(f64::max));
    // Task Manager reports the busiest GPU engine (3D, Compute, Copy, ...).
    // D3DKMT nodes and the PDH GPU Engine list do not always expose the same
    // engines, so the higher of the two is the honest device-wide reading.
    let pdh_util = pdh.lock().ok().and_then(|mut reader| reader.as_mut().and_then(|reader| reader.sample(luid)));
    let Some(utilization) = combined_gpu_utilization(d3dkmt_util, pdh_util) else { return; };
    let source = match (d3dkmt_util.is_some(), pdh_util.is_some()) {
        (true, true) => "windows-d3dkmt+windows-gpu-engine",
        (true, false) => "windows-d3dkmt",
        (false, true) => "windows-gpu-engine",
        (false, false) => return,
    };
    let Some(sample) = sample.as_object_mut() else { return; };
    sample.insert("gpuUtilPct".into(), json!(utilization));
    sample.insert("gpuUtilSource".into(), json!(source));
    sample.insert("utilPct".into(), json!(utilization));
    // The numbers behind the scalar: the wall interval and every node's raw
    // tick delta and percentage over it. A Stability run persists these, so the
    // utilization reading can be audited instead of inferred.
    if let Some(detail) = detail {
        sample.insert("gpuUtilWallMs".into(), json!(detail.wall_ms));
        sample.insert("gpuUtilNodes".into(), json!(detail.nodes.iter()
            .map(|node| json!([node.node, node.delta_ticks, node.pct])).collect::<Vec<_>>()));
    }
}

/// Maximum age of a composed sample accepted by feature consumers. The
/// policy's unavailable-load grace is the same five seconds, so a lane that
/// stops publishing expires on the same cadence.
pub const TELEMETRY_FRESH_MAX_AGE_MS: f64 = 5000.0;

fn sample_is_fresh(sample: &Value, now_ms: f64) -> bool {
    match sample.get("t").and_then(Value::as_f64) {
        Some(sampled_at) if sampled_at.is_finite() => now_ms - sampled_at <= TELEMETRY_FRESH_MAX_AGE_MS,
        // A timestamp is not required by every synthetic sample consumer; only
        // a provably older timestamp is rejected.
        _ => true,
    }
}

fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_millis() as f64).unwrap_or(0.0)
}

fn poll_ms(store: &NativeStore) -> u64 {
    let value = wire::encode_json(&json!([])).ok()
        .and_then(|args| store.invoke("load-settings", &args).ok())
        .and_then(|reply| wire::decode(&reply).ok().and_then(|value| value.into_json().ok()));
    let Some(settings) = value else { return DEFAULT_POLL_MS; };
    let value = settings.get("overlayPollMs").and_then(Value::as_f64).filter(|value| value.is_finite())
        .unwrap_or(DEFAULT_POLL_MS as f64);
    (value.round() as u64).clamp(MIN_POLL_MS, MAX_POLL_MS)
}

fn device_rows() -> Option<Vec<Value>> {
    gpu_devices::list_devices_merged().as_array().cloned()
}

fn device_target(device_id: u64) -> Option<Value> {
    device_rows()?.into_iter().find(|device| device["id"].as_u64() == Some(device_id))
}

fn args_array(args: &Value) -> Result<Vec<WireValue>, String> {
    let WireValue::Array(values) = wire::decode(args)? else { return Err("Expected argument array".into()); };
    Ok(values)
}

fn undefined() -> Value { json!({"t":"undefined"}) }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intel_target_and_luid_conversion_match_the_renderer_contract() {
        assert!(is_intel_target(&json!({"pciVendorId":"0x00008086"})));
        assert!(is_intel_target(&json!({"pciVendorId":"0x8086"})));
        assert!(!is_intel_target(&json!({"pciVendorId":"0x000010de"})));
        assert!(!is_intel_target(&json!({})));
        // gpu_devices::luid_parts formats value = (high << 32) | low and then
        // writes its little-endian bytes, so this is the inverse spelling.
        assert_eq!(luid_native_hex("0x00000001:0x00000002").as_deref(), Some("0200000001000000"));
        assert_eq!(luid_native_hex("0x0:0x0").as_deref(), Some("0000000000000000"));
        assert_eq!(target_bdf(&json!({"bdf":{"bus":3,"device":0,"function":0}})), Some((3, 0, 0)));
        assert_eq!(target_bdf(&json!({"bdf":null})), None);
    }

    #[test]
    fn poll_cadence_is_bounded() {
        // Pure clamp check without a store.
        assert_eq!(DEFAULT_POLL_MS, 600);
        assert_eq!((50_u64).clamp(MIN_POLL_MS, MAX_POLL_MS), MIN_POLL_MS);
        assert_eq!((5000_u64).clamp(MIN_POLL_MS, MAX_POLL_MS), MAX_POLL_MS);
        assert_eq!((500_u64).clamp(MIN_POLL_MS, MAX_POLL_MS), 500);
    }

    #[test]
    fn argument_shapes_reject_malformed_requests() {
        assert!(args_array(&json!({"t":"null"})).is_err());
        assert!(args_array(&json!({"t":"array","v":[]})).is_ok());
        assert_eq!(undefined(), json!({"t":"undefined"}));
    }

    #[test]
    fn vendor_samples_override_matching_fields_and_own_utilization() {
        let mut sample = json!({"gpuUtilPct": 10.0, "gpuUtilSource": "libre-hardware-monitor", "tempC": 50.0});
        let mut vendor = Map::new();
        vendor.insert("utilPct".into(), json!(65.0));
        vendor.insert("powerW".into(), json!(120.0));
        merge_vendor(&mut sample, &vendor);
        assert_eq!(sample["gpuUtilPct"], 65.0);
        assert_eq!(sample["utilPct"], 65.0);
        assert_eq!(sample["powerW"], 120.0);
        assert_eq!(sample["tempC"], 50.0);
        assert!(sample.get("gpuUtilSource").is_none());
    }

    #[test]
    fn the_busiest_engine_wins_across_d3dkmt_and_pdh() {
        assert_eq!(combined_gpu_utilization(Some(30.0), Some(100.0)), Some(100.0));
        assert_eq!(combined_gpu_utilization(Some(80.0), Some(45.0)), Some(80.0));
        assert_eq!(combined_gpu_utilization(Some(50.0), None), Some(50.0));
        assert_eq!(combined_gpu_utilization(None, Some(70.0)), Some(70.0));
        assert_eq!(combined_gpu_utilization(None, None), None);
    }

    #[test]
    fn latest_for_device_reads_only_a_fresh_matching_main_lane_sample() {
        let (sender, _receiver) = mpsc::sync_channel(1);
        let hub = TelemetryHub::new(sender);
        assert!(hub.latest_for_device(7).is_none());
        let fresh = json!({"deviceId":7,"gpuUtilPct":88.0,"t": now_ms()});
        let lane = Lane {
            latest: Arc::new(Mutex::new(Some(fresh))),
            stop: Arc::new(AtomicBool::new(false)),
            started: true,
        };
        hub.main.lock().unwrap().insert(Some(7), lane);
        assert_eq!(hub.latest_for_device(7).unwrap()["gpuUtilPct"], 88.0);
        assert!(hub.latest_for_device(8).is_none());

        // A lane that stopped publishing must not keep feeding adaptive load:
        // the sample expires once it is older than the freshness window.
        let stale = json!({"deviceId":7,"gpuUtilPct":88.0,"t": now_ms() - TELEMETRY_FRESH_MAX_AGE_MS - 1000.0});
        *hub.main.lock().unwrap().get(&Some(7)).unwrap().latest.lock().unwrap() = Some(stale);
        assert!(hub.latest_for_device(7).is_none(), "a stale sample is rejected");
        let missing_timestamp = json!({"deviceId":7,"gpuUtilPct":88.0});
        *hub.main.lock().unwrap().get(&Some(7)).unwrap().latest.lock().unwrap() = Some(missing_timestamp);
        assert_eq!(hub.latest_for_device(7).unwrap()["gpuUtilPct"], 88.0, "a sample without a timestamp is not age-gated");
        let within = json!({"deviceId":7,"gpuUtilPct":72.0,"t": now_ms() - TELEMETRY_FRESH_MAX_AGE_MS + 1000.0});
        *hub.main.lock().unwrap().get(&Some(7)).unwrap().latest.lock().unwrap() = Some(within);
        assert_eq!(hub.latest_for_device(7).unwrap()["gpuUtilPct"], 72.0);
    }

    #[test]
    fn sample_shape_matches_the_renderer_contract() {
        let payload = json!({"ok":true,"hardware":[
            {"type":"Cpu","sensors":[{"type":"Load","name":"CPU Total","value":20.0}]},
            {"type":"GpuIntel","identifier":"/gpu-intel/0/0x56a0","sensors":[
                {"type":"Load","name":"GPU Core","value":44.0,"fresh":true},
                {"type":"Power","name":"GPU Package","value":150.0}
            ]}
        ]});
        let target = json!({"name":"Intel Arc B580","pciVendorId":"0x8086","pciDeviceId":"0x56a0"});
        let sample = compose_from_payload(Some(&payload), Some(&target), Some(2), Some("pci:0x8086:0x56a0@3:0.0"), 9);
        assert_eq!(sample["deviceId"], 2);
        assert_eq!(sample["deviceKey"], "pci:0x8086:0x56a0@3:0.0");
        assert_eq!(sample["deviceKeys"], json!(["pci:0x8086:0x56a0@3:0.0"]));
        assert_eq!(sample["deviceName"], "Intel Arc B580");
        assert_eq!(sample["sessionGeneration"], 9);
        assert_eq!(sample["cpuUtilPct"], 20.0);
        assert_eq!(sample["gpuUtilPct"], 44.0);
        assert_eq!(sample["utilPct"], 44.0);
        assert_eq!(sample["powerW"], 150.0);
        let system = compose_from_payload(None, None, None, None, 10);
        assert_eq!(system["deviceId"], Value::Null);
        assert_eq!(system["deviceKey"], Value::Null);
        assert!(system.get("cpuUtilPct").is_none());
    }

    #[test]
    fn system_memory_fallback_matches_hybrid_precedence_and_degrades_to_null() {
        let lhm_payload = json!({"ok":true,"hardware":[
            {"type":"Memory","name":"Total Memory","sensors":[
                {"type":"Data","name":"Memory Used","value":12.0}
            ]}
        ]});
        let lhm_sample = compose_from_payload_with_memory(Some(&lhm_payload), None, None, None, 11, Some(12_400_000_000));
        assert_eq!(lhm_sample["memoryUsedBytes"], 12.0 * 1024_f64.powi(3),
            "a real LHM value keeps Electron's hybrid-lane precedence");

        let no_lhm_memory = json!({"ok":true,"hardware":[]});
        let mut sampled = compose_from_payload_with_memory(Some(&no_lhm_memory), None, None, None, 12, Some(12_400_000_000));
        assert_eq!(sampled["memoryUsedBytes"], 12_400_000_000_f64);
        let mut vendor = Map::new();
        vendor.insert("gpuMemUsedBytes".into(), json!(512 * 1024 * 1024_u64));
        merge_vendor(&mut sampled, &vendor);
        assert_eq!(sampled["memoryUsedBytes"], 12_400_000_000_f64,
            "the native null-device vendor lane keeps VRAM separate from system RAM");
        assert_eq!(sampled["gpuMemUsedBytes"], 512 * 1024 * 1024_u64);

        let unavailable = compose_from_payload_with_memory(Some(&no_lhm_memory), None, None, None, 13, None);
        assert_eq!(unavailable["memoryUsedBytes"], Value::Null,
            "failed system and LHM samples degrade to null");
    }

    #[test]
    fn cpu_frequency_precedence_is_msr_then_pdh_then_power_info_then_registry() {
        use arc_power_tauri::backend::cpu_frequency::PerformancePercent;
        use arc_power_tauri::backend::cpu_power_info::{ProcessorMhz, ProcessorPower};
        struct FixedPercent(Option<f64>);
        impl PerformancePercent for FixedPercent {
            fn read_percent(&mut self) -> Option<f64> { self.0 }
        }
        struct FixedPower(Option<Vec<ProcessorMhz>>);
        impl ProcessorPower for FixedPower {
            fn read(&mut self) -> Option<Vec<ProcessorMhz>> { self.0.clone() }
        }
        let rows = || Some(vec![ProcessorMhz { number: 0, current_mhz: 4200, max_mhz: 4200 }]);

        // 1. All four present: the LHM MSR maximum already in the sample wins.
        let mut sample = json!({"cpuFreqMhz": 4000.0});
        let mut freq = CpuFrequency::with_sources(
            Some(4192),
            Some(Box::new(FixedPercent(Some(130.0)))),
            Some(Box::new(FixedPower(rows()))),
        );
        assert_eq!(apply_cpu_frequency(&mut sample, &mut freq), Some(CpuFreqSource::LhmMsr));
        assert_eq!(sample["cpuFreqMhz"], 4000.0);
        assert_eq!(sample["cpuFreqSource"], "lhm-msr");

        // 2. MSR absent and PDH absent: power-info supplies the clock.
        let mut sample = json!({});
        let mut freq = CpuFrequency::with_sources(
            Some(4192),
            Some(Box::new(FixedPercent(None))),
            Some(Box::new(FixedPower(rows()))),
        );
        assert_eq!(apply_cpu_frequency(&mut sample, &mut freq), Some(CpuFreqSource::PowerInformation));
        assert_eq!(sample["cpuFreqMhz"], 4200.0);
        assert_eq!(sample["cpuFreqSource"], "power-information");

        // 3. MSR, PDH and power-info absent: the labelled base clock.
        let mut sample = json!({});
        let mut freq = CpuFrequency::with_sources(
            Some(4192),
            Some(Box::new(FixedPercent(None))),
            Some(Box::new(FixedPower(None))),
        );
        assert_eq!(apply_cpu_frequency(&mut sample, &mut freq), Some(CpuFreqSource::RegistryBase));
        assert_eq!(sample["cpuFreqMhz"], 4192.0);
        assert_eq!(sample["cpuFreqSource"], "registry-base");

        // 4. All four absent: the field is omitted, never 0.
        let mut sample = json!({});
        let mut freq = CpuFrequency::with_sources(None, None, None);
        assert_eq!(apply_cpu_frequency(&mut sample, &mut freq), None);
        assert!(sample.get("cpuFreqMhz").is_none());
        assert!(sample.get("cpuFreqSource").is_none());

        // An LHM zero is not a measurement: the chain replaces it.
        let mut zeroed = json!({"cpuFreqMhz": 0.0});
        let mut freq = CpuFrequency::with_sources(
            Some(4192),
            Some(Box::new(FixedPercent(Some(100.0)))),
            None,
        );
        assert_eq!(apply_cpu_frequency(&mut zeroed, &mut freq), Some(CpuFreqSource::PdhEstimate));
        assert_eq!(zeroed["cpuFreqMhz"], 4192.0);
        assert_eq!(zeroed["cpuFreqSource"], "pdh-estimate");
    }

    #[test]
    fn telemetry_routing_and_sampling_survive_a_missing_lhm_bridge() {
        // Routing takes no bridge input at all, so a bridge-less install
        // routes exactly like a bridged one. Ownership through `handle` is
        // pinned separately by
        // `handle_serves_telemetry_start_without_the_lhm_bridge`.
        for (channel, route) in [
            ("telemetry-start", ChannelRoute::Start),
            ("telemetry-stop", ChannelRoute::Stop),
            ("telemetry-latest", ChannelRoute::Latest),
            ("overlay-telemetry-start", ChannelRoute::OverlayStart),
        ] {
            assert_eq!(route_channel(channel), Some(route),
                "{channel} must stay native when the LHM bridge is unavailable");
        }
        assert_eq!(route_channel("get-capabilities"), None);
        assert_eq!(route_channel("device-get"), None);

        // What a lane composes on an LHM-less machine: no payload at all, and
        // still a published sample with the selected device attached.
        let target = json!({"name":"AMD Radeon 780M","pciVendorId":"0x1002","pciDeviceId":"0x73ff"});
        let sample = compose_from_payload(None, Some(&target), Some(3), Some("pci:0x1002:0x73ff@3:0.0"), 77);
        assert_eq!(sample["deviceId"], 3);
        assert_eq!(sample["deviceKey"], "pci:0x1002:0x73ff@3:0.0");
        assert_eq!(sample["deviceName"], "AMD Radeon 780M");
        assert_eq!(sample["sessionGeneration"], 77);
    }

    #[test]
    fn handle_serves_telemetry_start_without_the_lhm_bridge() {
        // The regression this pins: re-adding
        // `if !self.lhm.lock().unwrap().available() { return None; }` to
        // `handle` once left all thirteen telemetry tests green while a
        // native install silently handed every channel to the compatibility
        // broker. Only a call through `handle` with an unavailable bridge
        // sees that gate; the routing tests above cannot.
        let app = tauri::test::mock_app();
        let root = std::env::temp_dir().join(format!("arc-telemetry-handle-{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&root).unwrap();
        let store = NativeStore::new(root.clone(), "advanced").unwrap();
        let mut hub = TelemetryHub::new(mpsc::sync_channel(1).0);
        hub.lhm = Arc::new(Mutex::new(LhmTelemetry::without_bridge()));
        assert!(!hub.lhm.lock().unwrap().available(), "the fixture bridge must report unavailable");

        // Three arguments are rejected by shape *after* routing, so this
        // proves ownership without starting a lane or reading hardware.
        let args = json!({"t":"array","v":[
            {"t":"number","v":1}, {"t":"number","v":2}, {"t":"number","v":3}
        ]});
        let served = hub.handle("telemetry-start", &args, app.handle(), &store)
            .expect("telemetry-start must stay on the native hub without an LHM bridge");
        let error = served.expect_err("a three-argument telemetry-start request is rejected");
        assert!(error.contains("telemetry-start expects a device id"), "unexpected rejection: {error}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_lhm_less_amd_lane_still_publishes_the_cpu_clock_and_d3dkmt_vram() {
        use arc_power_tauri::backend::cpu_frequency::PerformancePercent;
        use arc_power_tauri::backend::cpu_power_info::{ProcessorMhz, ProcessorPower};
        use arc_power_tauri::backend::gpu_memory::VideoMemoryQuery;
        use arc_power_tauri::backend::d3dkmt_util::Luid;

        struct NoPdh;
        impl PerformancePercent for NoPdh {
            // The target host's counter registry is broken (0xc0000bc4).
            fn read_percent(&mut self) -> Option<f64> { None }
        }
        struct NtRows;
        impl ProcessorPower for NtRows {
            fn read(&mut self) -> Option<Vec<ProcessorMhz>> {
                Some(vec![
                    ProcessorMhz { number: 0, current_mhz: 800, max_mhz: 4200 },
                    ProcessorMhz { number: 1, current_mhz: 4200, max_mhz: 4200 },
                ])
            }
        }
        struct Resident;
        impl VideoMemoryQuery for Resident {
            fn current_usage(&mut self, luid: Luid) -> Option<u64> {
                (luid.low == 0xadfb).then_some(6_442_450_944)
            }
        }

        let target = json!({
            "id": 1, "name": "AMD Radeon RX 9070 XT", "pciVendorId": "0x00001002",
            "pciDeviceId": "0x00007550", "utilizationLuid": "0x00000000:0x0000adfb",
            "deviceKey": "pnp:PCI\\VEN_1002&DEV_7550",
        });
        // LHM absent (payload None) and PawnIO absent (no MSR clock).
        let mut sample = compose_from_payload_with_memory(None, Some(&target), Some(1),
            Some("pnp:PCI\\VEN_1002&DEV_7550"), 4, None);
        assert!(sample.get("cpuFreqMhz").is_none(), "no LHM MSR clock is present");

        let mut frequency = CpuFrequency::with_sources(
            Some(4192),
            Some(Box::new(NoPdh)),
            Some(Box::new(NtRows)),
        );
        let source = apply_cpu_frequency(&mut sample, &mut frequency);
        assert_eq!(source, Some(CpuFreqSource::PowerInformation));
        assert_eq!(sample["cpuFreqMhz"], 4200.0,
            "PDH failure falls through to NtPowerInformation");

        assert!(sample.get("gpuMemUsedBytes").is_none(), "no LHM/NVML memory value");
        let mut reader = Resident;
        gpu_memory::apply_gpu_memory(&mut sample, Some(&target), &mut reader);
        assert_eq!(sample["gpuMemUsedBytes"], 6_442_450_944_u64,
            "the D3DKMT segment reader fills the missing VRAM value");
    }

    #[test]
    fn a_target_without_a_luid_never_publishes_zero_utilization() {
        // luid_from_target returns None before either reader is touched, so
        // these empty readers cannot make a live call.
        let d3dkmt = Arc::new(Mutex::new(D3dkmtGpuUtil::new()));
        let pdh: Arc<Mutex<Option<PdhGpuEngine>>> = Arc::new(Mutex::new(None));
        for target in [
            None,
            Some(json!({})),
            Some(json!({"luid": null, "utilizationLuid": null})),
        ] {
            let mut sample = json!({"t": 1.0});
            apply_gpu_utilization(&mut sample, target.as_ref(), &d3dkmt, &pdh);
            assert!(sample.get("gpuUtilPct").is_none(), "no utilization key is inserted");
            assert!(sample.get("utilPct").is_none(), "no zero is fabricated");
            assert!(sample.get("gpuUtilSource").is_none());
        }
    }
}
