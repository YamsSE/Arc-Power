//! Production adapters for the native Arc Sleep controller.
//!
//! The controller ([`super::arc_sleep_controller`]) is deliberately seam-based:
//! it owns the persisted Base Cap, the recovery journal and every decision,
//! while this module supplies the real clock, policy inputs and limiter
//! providers. Nothing here writes the Base Cap or the journal - only
//! [`super::arc_sleep_controller::ArcSleepController`] does that.
//!
//! RTSS goes through the single RTSS writer (`RtssProfileController`); the IGCL
//! fallback goes through the native Graphics frame-limit helpers, which reuse
//! that module's capability validation. A policy input the host cannot observe
//! stays `None`; this module never invents a sample.
use super::arc_sleep_controller::{ArcSleepController, ArcSleepStore, Clock, PolicySampler, Sample};
use super::arc_sleep_limiter::LimiterIo;
use super::native_store::NativeStore;
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

/// Monotonic milliseconds for the controller cadence and the availability
/// throttle. Unrelated to wall-clock time, and never goes backwards.
pub struct SystemClock {
    origin: Instant,
}

impl SystemClock {
    pub fn new() -> Self { Self { origin: Instant::now() } }
}

impl Default for SystemClock {
    fn default() -> Self { Self::new() }
}

impl Clock for SystemClock {
    fn now_ms(&self) -> f64 { self.origin.elapsed().as_secs_f64() * 1000.0 }
}

/// What the host can observe for the policy without owning any provider state.
/// Implemented by the Tauri host over `TelemetryHub` and the native FPS provider.
pub trait SleepEnvironment: Send + Sync {
    /// The composed main telemetry sample for a device, if the renderer lane is
    /// running.
    fn latest_sample(&self, device_id: u64) -> Option<Value>;
    /// The native foreground FPS rows (`pid`, `fps`, `frameTimeMs`, `api`).
    fn foreground_metrics(&self) -> Value;
}

/// A telemetry sample older than this (when it carries a timestamp) is not a
/// current load observation; Arc Sleep must not act on a frozen lane.
const TELEMETRY_STALE_AFTER_MS: f64 = 5_000.0;

/// The telemetry lane stamps samples with epoch milliseconds in `t`. Accept
/// epoch seconds too (a legacy shape), normalizing to milliseconds.
fn telemetry_sample_timestamp_ms(sample: &Value) -> Option<f64> {
    let raw = sample.get("t")?.as_f64().filter(|value| value.is_finite() && *value > 0.0)?;
    Some(if raw < 100_000_000_000.0 { raw * 1000.0 } else { raw })
}

fn load_percent_from_sample(sample: Option<&Value>, now_ms: f64) -> Option<f64> {
    let sample = sample?;
    if let Some(timestamp_ms) = telemetry_sample_timestamp_ms(sample) {
        if now_ms.is_finite() && now_ms > 0.0 && now_ms - timestamp_ms > TELEMETRY_STALE_AFTER_MS {
            return None;
        }
    }
    sample.get("gpuUtilPct").and_then(Value::as_f64)
        .filter(|load| load.is_finite() && (0.0..=100.0).contains(load))
}

/// Idle-clock seam. Production prefers the low-level hook tracker and falls
/// back to wrap-safe `GetLastInputInfo`; tests inject a deterministic fake.
pub trait IdleInputSource: Send + Sync {
    /// Milliseconds since the last real user input, or `None` when unavailable.
    fn idle_ms(&self) -> Option<f64>;
    /// Stable additive label exposed in sampler/controller diagnostics.
    fn source(&self) -> &'static str;
}

/// Pure monotonic idle accumulator used by the hook path and tests. Unlike
/// `GetLastInputInfo`, advancing the clock without an observed low-level input
/// event never clears accumulated idle. Startup initialization preserves the
/// pre-existing system idle so an already-idle desktop still triggers policy.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct IdleTracker {
    last_input_ms: u64,
}

fn initial_last_input_ms(now_ms: u64, initial_idle_ms: Option<f64>) -> u64 {
    let idle = initial_idle_ms
        .filter(|idle| idle.is_finite() && *idle >= 0.0)
        .unwrap_or(0.0);
    now_ms.saturating_sub(idle.round() as u64)
}

#[cfg(test)]
impl IdleTracker {
    fn start(now_ms: u64, initial_idle_ms: Option<f64>) -> Self {
        Self { last_input_ms: initial_last_input_ms(now_ms, initial_idle_ms) }
    }

    fn observe_input(&mut self, now_ms: u64) {
        self.last_input_ms = self.last_input_ms.max(now_ms);
    }

    fn idle_ms(&self, now_ms: u64) -> f64 {
        now_ms.saturating_sub(self.last_input_ms) as f64
    }
}

/// Legacy wrap-safe `GetLastInputInfo` idle source and fallback.
struct LastInputInfoSource;

impl IdleInputSource for LastInputInfoSource {
    fn idle_ms(&self) -> Option<f64> { system_idle_ms() }
    fn source(&self) -> &'static str { if cfg!(windows) { "last-input-info" } else { "unavailable" } }
}

/// `PolicySampler` over the host observations:
/// - idle time from low-level keyboard/mouse hooks (fallback: `GetLastInputInfo`);
/// - load from the selected device's native telemetry sample (`gpuUtilPct`);
/// - observed FPS/process from the native FPS provider.
pub struct SystemSampler {
    store: Arc<NativeStore>,
    environment: Arc<dyn SleepEnvironment>,
    input: Box<dyn IdleInputSource>,
}

impl SystemSampler {
    pub fn new(store: Arc<NativeStore>, environment: Arc<dyn SleepEnvironment>) -> Self {
        Self { store, environment, input: Box::new(LastInputInfoSource) }
    }

    fn with_input_source(
        store: Arc<NativeStore>,
        environment: Arc<dyn SleepEnvironment>,
        input: Box<dyn IdleInputSource>,
    ) -> Self {
        Self { store, environment, input }
    }

    fn selected_device_id(&self) -> Option<u64> {
        // The store keeps the in-memory settings snapshot refreshed by every
        // native save, so the 1 s policy sample must not re-read settings.json.
        // Only an absent cache (first observation) falls back to the loader.
        let settings = match self.store.settings_store().load_settings_sync() {
            Ok(Some(settings)) => Some(settings),
            _ => super::services::native_json(&self.store, "load-settings", json!([])).ok(),
        };
        settings.and_then(|settings| settings.get("deviceId").and_then(Value::as_u64))
    }
}

impl PolicySampler for SystemSampler {
    fn sample(&self) -> Sample {
        let sample = self.selected_device_id()
            .and_then(|device_id| self.environment.latest_sample(device_id));
        let now_ms = super::platform_context::clock_snapshot()
            .map(|clock| clock.now_ms)
            .unwrap_or(0.0);
        let load_percent = load_percent_from_sample(sample.as_ref(), now_ms);
        let foreground = self.environment.foreground_metrics();
        let observed_fps = foreground.get("fps").and_then(Value::as_f64)
            .filter(|fps| fps.is_finite() && *fps > 0.0 && *fps <= 1000.0);
        let observed_process_id = foreground.get("pid").and_then(Value::as_u64);
        Sample {
            idle_ms: self.input.idle_ms(),
            idle_source: Some(self.input.source()),
            load_percent,
            observed_fps,
            observed_process_id: observed_fps.and(observed_process_id),
        }
    }
}

/// `GetLastInputInfo` returns a 32-bit tick count (wrapping ~49.7 days), so
/// compare it against the low 32 bits of the 64-bit tick counter with a
/// wrapping difference; a 64-bit subtraction would turn a wrapped tick into a
/// huge idle time and let Arc Sleep trigger during play.
fn idle_ms_since_input(now_tick_low32: u32, last_input_tick: u32) -> f64 {
    f64::from(now_tick_low32.wrapping_sub(last_input_tick))
}

#[cfg(windows)]
fn system_idle_ms() -> Option<f64> {
    use windows_sys::Win32::System::SystemInformation::GetTickCount64;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    if unsafe { GetLastInputInfo(&mut info) } == 0 { return None; }
    let now_low32 = unsafe { GetTickCount64() } as u32;
    Some(idle_ms_since_input(now_low32, info.dwTime))
}

#[cfg(not(windows))]
fn system_idle_ms() -> Option<f64> { None }

#[cfg(windows)]
static HOOK_LAST_INPUT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(windows)]
static HOOK_INPUT_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(windows)]
fn record_hook_input() {
    use std::sync::atomic::Ordering;
    if !HOOK_INPUT_READY.load(Ordering::Acquire) { return; }
    let now = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() };
    HOOK_LAST_INPUT_MS.fetch_max(now, Ordering::AcqRel);
}

#[cfg(windows)]
unsafe extern "system" fn low_level_keyboard_hook(
    code: i32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    if code >= 0 { record_hook_input(); }
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::CallNextHookEx(
            std::ptr::null_mut(), code, wparam, lparam,
        )
    }
}

#[cfg(windows)]
unsafe extern "system" fn low_level_mouse_hook(
    code: i32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    if code >= 0 { record_hook_input(); }
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::CallNextHookEx(
            std::ptr::null_mut(), code, wparam, lparam,
        )
    }
}

#[cfg(windows)]
fn hook_message_loop(tx: std::sync::mpsc::SyncSender<(bool, u32)>) {
    use std::sync::atomic::Ordering;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::SystemInformation::GetTickCount64;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, PeekMessageW, SetWindowsHookExW, TranslateMessage,
        UnhookWindowsHookEx, MSG, PM_NOREMOVE, WH_KEYBOARD_LL, WH_MOUSE_LL,
    };
    let module = unsafe { GetModuleHandleW(std::ptr::null()) };
    let keyboard = unsafe {
        SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_keyboard_hook), module, 0)
    };
    if keyboard.is_null() {
        let _ = tx.send((false, 0));
        return;
    }
    let mouse = unsafe {
        SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse_hook), module, 0)
    };
    if mouse.is_null() {
        unsafe { UnhookWindowsHookEx(keyboard); }
        let _ = tx.send((false, 0));
        return;
    }
    // Force creation of this thread's message queue before Drop can post
    // WM_QUIT to it.
    let mut message: MSG = unsafe { std::mem::zeroed() };
    unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_NOREMOVE); }
    // Initialize from the current system idle so time already spent idle before
    // hooks existed is preserved. After this point only low-level hook events
    // update the timestamp; GetLastInputInfo tick advances are ignored.
    let now = unsafe { GetTickCount64() };
    HOOK_LAST_INPUT_MS.store(initial_last_input_ms(now, system_idle_ms()), Ordering::Release);
    HOOK_INPUT_READY.store(true, Ordering::Release);
    let thread_id = unsafe { GetCurrentThreadId() };
    if tx.send((true, thread_id)).is_err() {
        HOOK_INPUT_READY.store(false, Ordering::Release);
        unsafe { UnhookWindowsHookEx(mouse); UnhookWindowsHookEx(keyboard); }
        return;
    }
    loop {
        let result = unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) };
        if result <= 0 { break; }
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    HOOK_INPUT_READY.store(false, Ordering::Release);
    unsafe {
        UnhookWindowsHookEx(mouse);
        UnhookWindowsHookEx(keyboard);
    }
}

/// Dedicated-thread low-level keyboard/mouse hook tracker. The hook thread
/// owns both hooks and a message loop; Drop posts WM_QUIT, joins the thread and
/// lets the thread unhook. Hook callbacks always call CallNextHookEx so input
/// is never swallowed or altered.
#[cfg(windows)]
struct HookInputSource {
    thread_id: u32,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
impl HookInputSource {
    fn start() -> Option<Self> {
        let (tx, rx) = std::sync::mpsc::sync_channel::<(bool, u32)>(1);
        let thread = std::thread::Builder::new()
            .name("arc-sleep-input-hook".into())
            .spawn(move || hook_message_loop(tx))
            .ok()?;
        match rx.recv() {
            Ok((true, thread_id)) => Some(Self { thread_id, thread: Some(thread) }),
            _ => {
                let _ = thread.join();
                None
            }
        }
    }
}

#[cfg(windows)]
impl IdleInputSource for HookInputSource {
    fn idle_ms(&self) -> Option<f64> {
        use std::sync::atomic::Ordering;
        if !HOOK_INPUT_READY.load(Ordering::Acquire) { return None; }
        let now = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() };
        let last = HOOK_LAST_INPUT_MS.load(Ordering::Acquire);
        Some(now.saturating_sub(last) as f64)
    }

    fn source(&self) -> &'static str { "low-level-hook" }
}

#[cfg(windows)]
impl Drop for HookInputSource {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        if let Some(thread) = self.thread.take() {
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                    self.thread_id,
                    windows_sys::Win32::UI::WindowsAndMessaging::WM_QUIT,
                    0,
                    0,
                );
            }
            let _ = thread.join();
        }
        HOOK_INPUT_READY.store(false, Ordering::Release);
    }
}

/// Production input source: real low-level hook tracking when the hooks can be
/// installed, otherwise the legacy wrap-safe GetLastInputInfo source.
fn production_idle_source() -> Box<dyn IdleInputSource> {
    #[cfg(windows)]
    {
        if let Some(hook) = HookInputSource::start() {
            return Box::new(hook);
        }
    }
    Box::new(LastInputInfoSource)
}

/// The RTSS global frame-limit writer seam. Production is the single
/// `RtssProfileController` owned by `NativeStore`.
pub trait RtssWriter: Send + Sync {
    fn ownership(&self) -> Value;
    fn apply(&self, options: &Value) -> Value;
    fn restore_state(&self, options: &Value) -> Value;
    fn restore_token(&self, token: &Value) -> Value;
}

/// The selected-adapter frame-limit writer seam. Production reuses the native
/// Graphics feature-2 path (device-scoped and gate-free).
pub trait IgclWriter: Send + Sync {
    fn read(&self, device_key: Option<&str>) -> Value;
    fn apply(&self, request: &Value) -> Value;
}

/// `LimiterIo` over the two provider owners. The controller keeps ownership of
/// the Base Cap and journal; this type only routes provider calls.
pub struct SystemLimiterIo<R: RtssWriter, I: IgclWriter> {
    rtss: R,
    igcl: I,
}

impl<R: RtssWriter, I: IgclWriter> SystemLimiterIo<R, I> {
    pub fn new(rtss: R, igcl: I) -> Self { Self { rtss, igcl } }
}

impl<R: RtssWriter, I: IgclWriter> LimiterIo for SystemLimiterIo<R, I> {
    fn rtss_ownership(&self) -> Value { self.rtss.ownership() }
    fn rtss_apply(&self, options: &Value) -> Value { self.rtss.apply(options) }
    fn rtss_restore_state(&self, options: &Value) -> Value { self.rtss.restore_state(options) }
    fn rtss_restore(&self, token: &Value) -> Value { self.rtss.restore_token(token) }
    fn igcl_read(&self, device_key: Option<&str>) -> Value { self.igcl.read(device_key) }
    fn igcl_apply(&self, request: &Value) -> Value { self.igcl.apply(request) }
}

struct StoreRtss(Arc<NativeStore>);

impl RtssWriter for StoreRtss {
    fn ownership(&self) -> Value { self.0.rtss_profile().get_ownership() }
    fn apply(&self, options: &Value) -> Value { self.0.rtss_profile().apply_frame_limit(options) }
    fn restore_state(&self, options: &Value) -> Value { self.0.rtss_profile().restore_frame_limit_state(options) }
    fn restore_token(&self, token: &Value) -> Value { self.0.rtss_profile().restore_frame_limit(token) }
}

struct StoreIgcl(Arc<NativeStore>);

impl IgclWriter for StoreIgcl {
    fn read(&self, device_key: Option<&str>) -> Value {
        super::graphics::sleep_frame_limit_read(&self.0, device_key)
    }
    fn apply(&self, request: &Value) -> Value {
        super::graphics::sleep_frame_limit_apply(&self.0, request)
    }
}

/// `ArcSleepStore` over the native settings store. Both methods are the native
/// owners, so a concurrent write can never be erased by a stale snapshot.
struct StoreSettings(Arc<NativeStore>);

impl ArcSleepStore for StoreSettings {
    fn load(&self) -> Result<Value, String> { self.0.settings_store().load_settings() }
    // The cadence adopts a policy change from the cached document: every policy
    // write in this process goes through `save_arc_sleep_state` /
    // `save_settings_with_arc_sleep`, which refresh this cache, so the tick does
    // not have to re-read the settings file while it holds the state lock.
    fn load_cached(&self) -> Option<Value> { self.0.settings_store().load_settings_sync().ok().flatten() }
    fn save(&self, patch: &Value) -> Result<(), String> { self.0.settings_store().save_arc_sleep_state(patch) }
}

/// The process-wide controller. Only the Tauri host installs it, and only for
/// an elevated, non-mock run: Electron remains the single owner elsewhere.
static CONTROLLER: OnceLock<Arc<ArcSleepController>> = OnceLock::new();

pub fn install(controller: Arc<ArcSleepController>) -> Result<(), String> {
    CONTROLLER.set(controller).map_err(|_| "The Arc Sleep controller is already installed".into())
}

pub fn controller() -> Option<&'static Arc<ArcSleepController>> { CONTROLLER.get() }

/// Build the production controller. The caller decides ownership (elevated
/// non-mock Tauri runs only) and installs it with [`install`].
pub fn system_controller(store: Arc<NativeStore>, environment: Arc<dyn SleepEnvironment>) -> Arc<ArcSleepController> {
    Arc::new(ArcSleepController::new(
        Box::new(SystemLimiterIo::new(StoreRtss(store.clone()), StoreIgcl(store.clone()))),
        Box::new(SystemSampler::with_input_source(store.clone(), environment, production_idle_source())),
        Box::new(SystemClock::new()),
        Box::new(StoreSettings(store)),
    ))
}

/// Elevated is required for the native limiter writers.
#[cfg(windows)]
pub fn host_elevated() -> bool {
    unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
}

#[cfg(not(windows))]
pub fn host_elevated() -> bool { false }

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::arc_sleep_limiter::parse_raw_state;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeRtss(Mutex<Vec<String>>);

    impl RtssWriter for FakeRtss {
        fn ownership(&self) -> Value {
            self.0.lock().unwrap().push("ownership".into());
            json!({"ok": true, "state": {"limit": 60, "denominator": 1, "limiterEnabled": true}})
        }
        fn apply(&self, _options: &Value) -> Value {
            self.0.lock().unwrap().push("apply".into());
            json!({"ok": true, "used": true, "observedState": {"limit": 90, "denominator": 1, "limiterEnabled": true}})
        }
        fn restore_state(&self, _options: &Value) -> Value {
            self.0.lock().unwrap().push("restore-state".into());
            json!({"ok": true, "observedState": {"limit": 60, "denominator": 1, "limiterEnabled": true}})
        }
        fn restore_token(&self, _token: &Value) -> Value {
            self.0.lock().unwrap().push("restore-token".into());
            json!({"ok": true})
        }
    }

    #[derive(Default)]
    struct FakeIgcl(Mutex<Vec<String>>);

    impl IgclWriter for FakeIgcl {
        fn read(&self, device_key: Option<&str>) -> Value {
            self.0.lock().unwrap().push(format!("read:{device_key:?}"));
            json!({"ok": true, "deviceKey": "gpu-a", "limit": 100, "denominator": 1, "limiterEnabled": true})
        }
        fn apply(&self, request: &Value) -> Value {
            self.0.lock().unwrap().push(format!("apply:{}", request.get("op").and_then(Value::as_str).unwrap_or("cap")));
            json!({"ok": true, "used": true, "observedState": request.get("state").cloned().unwrap_or(Value::Null)})
        }
    }

    #[test]
    fn limiter_io_routes_each_provider_to_its_owner() {
        let io = SystemLimiterIo::new(FakeRtss::default(), FakeIgcl::default());
        assert_eq!(io.rtss_ownership()["state"]["limit"], json!(60));
        assert_eq!(io.rtss_apply(&json!({}))["used"], json!(true));
        assert_eq!(io.rtss_restore_state(&json!({}))["ok"], json!(true));
        assert_eq!(io.rtss_restore(&json!({}))["ok"], json!(true));
        assert_eq!(io.igcl_read(Some("gpu-a"))["deviceKey"], json!("gpu-a"));
        assert_eq!(io.igcl_apply(&json!({"op": "restore"}))["ok"], json!(true));
        // RTSS calls never reach the IGCL seam and vice versa.
        assert_eq!(&*io.rtss.0.lock().unwrap(), &["ownership", "apply", "restore-state", "restore-token"]);
        assert_eq!(&*io.igcl.0.lock().unwrap(), &["read:Some(\"gpu-a\")", "apply:restore"]);
    }

    struct FakeEnvironment {
        sample: Option<Value>,
        foreground: Value,
        device: Option<u64>,
    }

    impl SleepEnvironment for FakeEnvironment {
        fn latest_sample(&self, device_id: u64) -> Option<Value> {
            if Some(device_id) == self.device { self.sample.clone() } else { None }
        }
        fn foreground_metrics(&self) -> Value { self.foreground.clone() }
    }

    fn sampler(environment: FakeEnvironment) -> SystemSampler {
        // The sampler only touches the settings store for the selected device.
        // Tests use a throwaway store root so no %APPDATA% data is read.
        let root = std::env::temp_dir().join(format!("arc-sleep-sampler-{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&root).unwrap();
        let store = Arc::new(NativeStore::new(root, "advanced").unwrap());
        SystemSampler::new(store, Arc::new(environment))
    }

    #[test]
    fn sampler_keeps_unavailable_inputs_none() {
        let sampler = sampler(FakeEnvironment {
            sample: None,
            foreground: json!({"pid": Value::Null, "fps": Value::Null, "frameTimeMs": Value::Null, "api": Value::Null}),
            device: None,
        });
        let sample = sampler.sample();
        assert_eq!(sample.load_percent, None);
        assert_eq!(sample.observed_fps, None);
        assert_eq!(sample.observed_process_id, None);
    }

    #[test]
    fn sampler_reads_load_and_foreground_rows_without_fabricating() {
        let sampled = sampler(FakeEnvironment {
            sample: Some(json!({"gpuUtilPct": 87.5})),
            foreground: json!({"pid": 4242, "fps": 118.0, "frameTimeMs": 8.47, "api": "DX12"}),
            device: Some(3),
        });
        // Without a persisted selected device id the telemetry sample is never
        // attributed to a device, but the foreground rows still resolve.
        let sample = sampled.sample();
        assert_eq!(sample.load_percent, None);
        assert_eq!(sample.observed_fps, Some(118.0));
        assert_eq!(sample.observed_process_id, Some(4242));
        // Out-of-range provider values are dropped, never clamped or invented.
        let invalid = sampler(FakeEnvironment {
            sample: None,
            foreground: json!({"pid": 4242, "fps": 0.0}),
            device: None,
        }).sample();
        assert_eq!(invalid.load_percent, None);
        assert_eq!(invalid.observed_fps, None);
        assert_eq!(invalid.observed_process_id, None);
    }

    #[test]
    fn raw_state_parser_accepts_the_controller_provider_shape() {
        let state = parse_raw_state(&json!({"limit": 60, "denominator": null, "limiterEnabled": true})).unwrap();
        assert_eq!(state.limit, 60);
        assert_eq!(state.denominator, None);
    }

    #[test]
    fn sampler_reads_the_selected_device_from_the_cached_settings_snapshot() {
        let root = std::env::temp_dir().join(format!("arc-sleep-sampler-cache-{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&root).unwrap();
        let store = Arc::new(NativeStore::new(root.clone(), "advanced").unwrap());
        store.settings_store().save_settings(&json!({"deviceId": 3})).unwrap();
        // The cache is already warm; removing the file proves the 1 s sample
        // does not re-read settings.json to resolve the selected device.
        let cached = store.settings_store().load_settings_sync().unwrap();
        assert!(cached.is_some());
        let _ = std::fs::remove_file(root.join("settings.json"));
        let sampler = SystemSampler::new(store, Arc::new(FakeEnvironment {
            sample: Some(json!({"gpuUtilPct": 42.0})),
            foreground: json!({}),
            device: Some(3),
        }));
        let sample = sampler.sample();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(sample.load_percent, Some(42.0));
    }

    #[test]
    fn idle_tick_wrap_uses_the_low_32_bit_wrapping_difference() {
        assert_eq!(idle_ms_since_input(0x0000_0100, 0xFFFF_FF00), 512.0);
        assert_eq!(idle_ms_since_input(1_000, 1_000), 0.0);
        assert_eq!(idle_ms_since_input(0, 0xFFFF_FFFE), 2.0);
        assert_eq!(idle_ms_since_input(500, 250), 250.0);
    }

    #[test]
    fn stale_telemetry_samples_are_rejected_when_they_carry_a_timestamp() {
        let now = 1_700_000_000_000.0;
        assert_eq!(load_percent_from_sample(Some(&json!({"t": now - 1_000.0, "gpuUtilPct": 80.0})), now), Some(80.0));
        assert_eq!(load_percent_from_sample(Some(&json!({"t": now - 5_000.0, "gpuUtilPct": 80.0})), now), Some(80.0),
            "the 5 s bound is inclusive");
        assert_eq!(load_percent_from_sample(Some(&json!({"t": now - 5_001.0, "gpuUtilPct": 80.0})), now), None,
            "a stale timestamped sample is not a current load reading");
        assert_eq!(load_percent_from_sample(Some(&json!({"gpuUtilPct": 80.0})), now), Some(80.0),
            "a sample without a timestamp is not age-gated");
        assert_eq!(load_percent_from_sample(Some(&json!({"t": (now - 1_000.0) / 1000.0, "gpuUtilPct": 70.0})), now), Some(70.0),
            "epoch-seconds timestamps normalize to milliseconds");
        assert_eq!(load_percent_from_sample(Some(&json!({"t": now - 6_000.0, "gpuUtilPct": 101.0})), now), None);
        assert_eq!(load_percent_from_sample(None, now), None);
    }


    struct FakeInputSource {
        idle: Option<f64>,
        source: &'static str,
    }

    impl IdleInputSource for FakeInputSource {
        fn idle_ms(&self) -> Option<f64> { self.idle }
        fn source(&self) -> &'static str { self.source }
    }

    fn temp_store(label: &str) -> (std::path::PathBuf, Arc<NativeStore>) {
        let root = std::env::temp_dir().join(format!("arc-sleep-{label}-{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&root).unwrap();
        let store = Arc::new(NativeStore::new(root.clone(), "advanced").unwrap());
        (root, store)
    }

    #[test]
    fn idle_tracker_ignores_unobserved_system_tick_advances() {
        // Startup initialization preserves pre-existing idle, and advancing the
        // monotonic clock without a low-level hook event never clears it. This
        // is the E33 case: GetLastInputInfo's tick may reset while the hook
        // clock must keep accumulating until 60 s.
        let tracker = IdleTracker::start(1_000_000, Some(45_000.0));
        assert_eq!(tracker.idle_ms(1_000_000), 45_000.0);
        assert_eq!(tracker.idle_ms(1_010_000), 55_000.0);
        assert_eq!(tracker.idle_ms(1_060_000), 105_000.0);
        assert_eq!(tracker.idle_ms(1_060_016), 105_016.0);
        // Missing initial idle is treated as zero rather than inventing idle.
        let fresh = IdleTracker::start(5_000, None);
        assert_eq!(fresh.idle_ms(5_000), 0.0);
        assert_eq!(fresh.idle_ms(65_000), 60_000.0);
        // Invalid/negative idle never reduces the timestamp below now.
        assert_eq!(IdleTracker::start(5_000, Some(-100.0)).idle_ms(5_000), 0.0);
    }

    #[test]
    fn idle_tracker_resets_only_on_observed_keyboard_or_mouse_events() {
        let mut tracker = IdleTracker::start(10_000, Some(0.0));
        assert_eq!(tracker.idle_ms(70_000), 60_000.0);
        // A low-level keyboard or mouse hook event calls observe_input.
        tracker.observe_input(70_000);
        assert_eq!(tracker.idle_ms(70_000), 0.0);
        assert_eq!(tracker.idle_ms(100_000), 30_000.0);
        // A second observed event resets again.
        tracker.observe_input(100_000);
        assert_eq!(tracker.idle_ms(100_000), 0.0);
        // Out-of-order/older observations never rewind the last input time.
        tracker.observe_input(50_000);
        assert_eq!(tracker.idle_ms(101_000), 1_000.0);
    }

    #[test]
    fn sampler_reports_the_input_source_and_hook_idle() {
        let (root, store) = temp_store("input-source");
        let sampler = SystemSampler::with_input_source(
            store,
            Arc::new(FakeEnvironment {
                sample: None,
                foreground: json!({}),
                device: None,
            }),
            Box::new(FakeInputSource { idle: Some(61_250.0), source: "low-level-hook" }),
        );
        let sample = sampler.sample();
        assert_eq!(sample.idle_ms, Some(61_250.0));
        assert_eq!(sample.idle_source, Some("low-level-hook"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fallback_source_reports_last_input_info() {
        let fallback = LastInputInfoSource;
        assert_eq!(fallback.source(), if cfg!(windows) { "last-input-info" } else { "unavailable" });
        // Still wrap-safe when GetLastInputInfo answers; no hook is installed.
        if cfg!(windows) {
            assert!(fallback.idle_ms().is_some_and(|idle| idle >= 0.0));
        }
    }

    #[test]
    fn sampler_drops_a_stale_timestamped_telemetry_sample() {
        let root = std::env::temp_dir().join(format!("arc-sleep-sampler-stale-{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&root).unwrap();
        let store = Arc::new(NativeStore::new(root.clone(), "advanced").unwrap());
        store.settings_store().save_settings(&json!({"deviceId": 3})).unwrap();
        let sampler = SystemSampler::new(store, Arc::new(FakeEnvironment {
            sample: Some(json!({"t": 1.0, "gpuUtilPct": 42.0})),
            foreground: json!({"pid": 4242, "fps": 60.0}),
            device: Some(3),
        }));
        let sample = sampler.sample();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(sample.load_percent, None, "a decades-old sample must not drive Arc Sleep");
        assert_eq!(sample.observed_fps, Some(60.0), "foreground rows still resolve independently");
    }
}
