#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// The broker wire codec is still exercised by its own tests and by the
// retained fail-closed compatibility surface; native-only runs never open a
// broker pipe.
#[allow(dead_code)]
mod protocol;
mod transport;
mod lifecycle;
mod runtime;
mod native_tuning_safety;
mod native_checkpoint;
mod native_uninstall_policy_cli;
mod overlay_monitors;
mod registry_apply_helper;
mod roles;
mod readiness;
mod telemetry;
mod host_shell;
mod tray;
mod tray_menu;
mod recording_status_pill;
mod update_hub;
mod startup_update;
use rand::RngCore;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    io::Write,
    path::PathBuf,
    process::Child,
    sync::{mpsc, Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use tauri::{Emitter, Manager};

const CONTRACT: &str = include_str!("../generated/bridge-contract.json");
type Reply = Result<Value, String>;

static BOOT_APPLY_REPORT: OnceLock<
    arc_power_tauri::backend::host_apply::BootApplyReportStore,
> = OnceLock::new();
use arc_power_tauri::backend::boot_diagnostics::WorkerEvent as BootDiagnosticEvent;
use arc_power_tauri::backend::settings::DEFAULT_THEME;
static BOOT_DIAGNOSTIC: Mutex<Option<mpsc::SyncSender<BootDiagnosticEvent>>> = Mutex::new(None);

fn start_boot_diagnostic(
    root: PathBuf, build: &'static str, owner: arc_power_tauri::backend::boot_diagnostics::Owner,
) {
    let (sender, receiver) = mpsc::sync_channel(64);
    let started = boot_diagnostic_now();
    if std::thread::Builder::new().name("boot-diagnostic".into()).spawn(move || {
        let Ok(mut writer) = arc_power_tauri::backend::boot_diagnostics::Diagnostic::start(&root, build, owner, started) else { return; };
        arc_power_tauri::backend::boot_diagnostics::deliver_events(receiver, |event| writer.deliver(event));
    }).is_ok() {
        if let Ok(mut guard) = BOOT_DIAGNOSTIC.lock() { *guard = Some(sender); }
    }
}

/// Which boot-apply owner this process records. An unelevated packaged run
/// performs no apply at all, so it must still write the witness with
/// `owner: "none"` instead of leaving an older run's record as the only
/// evidence. Mock runs and dev runs are not a boot path and write nothing.
fn boot_diagnostic_owner(
    build_kind: arc_power_tauri::backend::native_system::BuildKind,
    mock_mode: bool, elevated: bool,
) -> Option<arc_power_tauri::backend::boot_diagnostics::Owner> {
    use arc_power_tauri::backend::{boot_diagnostics::Owner, native_system::BuildKind};
    if mock_mode { return None; }
    if elevated { return Some(Owner::NATIVE); }
    match build_kind {
        BuildKind::Installed | BuildKind::Portable => Some(Owner::UNELEVATED),
        BuildKind::Dev => None,
    }
}

fn boot_diagnostic_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default().as_millis().min(u64::MAX as u128) as u64
}

fn boot_diagnostic_phase(phase: &'static str) {
    if let Ok(mut guard) = BOOT_DIAGNOSTIC.lock() {
        if let Some(writer) = guard.as_mut() { let _ = writer.try_send(BootDiagnosticEvent::Phase(phase, boot_diagnostic_now())); }
    }
}

fn boot_diagnostic_controls(index: usize, controls: &Value) {
    if let Ok(mut guard) = BOOT_DIAGNOSTIC.lock() {
        if let Some(writer) = guard.as_mut() { let _ = writer.try_send(BootDiagnosticEvent::Controls(index, controls.clone(), boot_diagnostic_now())); }
    }
}

fn boot_diagnostic_result(index: usize, result: &Value) {
    if let Ok(mut guard) = BOOT_DIAGNOSTIC.lock() {
        if let Some(writer) = guard.as_mut() { let _ = writer.try_send(BootDiagnosticEvent::Result(index, result.clone(), boot_diagnostic_now())); }
    }
}

fn set_boot_apply_report(report: arc_power_tauri::backend::host_apply::BootApplyReport) {
    // Serialize mutations and persistence together so older snapshots cannot
    // replace a newer report when the boot workers overlap.
    let mut diagnostic = BOOT_DIAGNOSTIC.lock().ok();
    boot_apply_report_store().set(report);
    if let (Some(writer), Some(report)) = (diagnostic.as_mut().and_then(|g| g.as_mut()), boot_apply_report_store().snapshot()) {
        let _ = writer.try_send(BootDiagnosticEvent::Report(report, boot_diagnostic_now()));
    }
}

fn boot_apply_report_store(
) -> &'static arc_power_tauri::backend::host_apply::BootApplyReportStore {
    BOOT_APPLY_REPORT.get_or_init(Default::default)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BootApplyOutcomeRoute {
    NativeReport,
    NoReport,
}

fn boot_apply_outcome_route(
    native_boot_apply_owner: bool,
    mock_mode: bool,
) -> BootApplyOutcomeRoute {
    if mock_mode {
        // Mock has no native boot apply and no compatibility service, so the
        // renderer gets an explicit "no outcome" (null), never a broker round
        // trip.
        BootApplyOutcomeRoute::NoReport
    } else if native_boot_apply_owner {
        BootApplyOutcomeRoute::NativeReport
    } else {
        BootApplyOutcomeRoute::NoReport
    }
}

fn update_boot_apply_report(
    update: impl FnOnce(&mut arc_power_tauri::backend::host_apply::BootApplyReport),
) {
    let mut diagnostic = BOOT_DIAGNOSTIC.lock().ok();
    boot_apply_report_store().update(update);
    if let (Some(writer), Some(report)) = (diagnostic.as_mut().and_then(|g| g.as_mut()), boot_apply_report_store().snapshot()) {
        let _ = writer.try_send(BootDiagnosticEvent::Report(report, boot_diagnostic_now()));
    }
}

fn set_boot_apply_failure(
    status: arc_power_tauri::backend::host_apply::BootApplyStatus,
    detail: impl Into<String>,
) {
    set_boot_apply_report(
        arc_power_tauri::backend::host_apply::BootApplyReport::new(status, false, detail),
    );
}

struct BootApplyReportWorkerGuard {
    armed: bool,
}

impl BootApplyReportWorkerGuard {
    fn new() -> Self {
        Self { armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for BootApplyReportWorkerGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        update_boot_apply_report(|report| {
            if report.is_terminal() {
                return;
            }
            report.status = arc_power_tauri::backend::host_apply::BootApplyStatus::Failed;
            report.ok = false;
            report.detail = "Native boot apply worker stopped before publishing a result".into();
            for entry in &mut report.entries {
                match entry.status {
                    arc_power_tauri::backend::host_apply::BootApplyEntryStatus::Applying => {
                        entry.status = arc_power_tauri::backend::host_apply::BootApplyEntryStatus::Failed;
                        entry.category = Some("execution-failed".into());
                        entry.reason = Some("apply worker stopped unexpectedly".into());
                    }
                    arc_power_tauri::backend::host_apply::BootApplyEntryStatus::Planned => {
                        entry.status = arc_power_tauri::backend::host_apply::BootApplyEntryStatus::NotAttempted;
                    }
                    _ => {}
                }
            }
        });
    }
}

/// The exact exit attribution line. Split from the writer so a test can prove
/// the format without touching stderr.
fn exit_line(reason: &str, code: i32) -> String {
    format!("[exit] reason={reason} code={code}")
}

/// The durable diagnostics directory (`%APPDATA%\ArcPower`). Absent only on a
/// host without a profile, where nothing can be written anyway.
fn arc_power_data_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("APPDATA").map(std::path::PathBuf::from).map(|root| root.join("ArcPower"))
}

/// Append one line to a diagnostics file under a directory, creating both if
/// needed. Never panics: diagnostics must not change how the host behaves.
fn append_diagnostic_at(dir: &std::path::Path, file: &str, line: &str) {
    use std::io::Write;
    let _ = std::fs::create_dir_all(dir);
    let Ok(mut handle) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(file)) else { return; };
    let _ = writeln!(handle, "{line}");
}

fn append_diagnostic(file: &str, line: &str) {
    let Some(dir) = arc_power_data_dir() else { return; };
    append_diagnostic_at(&dir, file, line);
}

fn wall_clock_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0)
}

/// Write the one exit attribution line without ever panicking: a detached
/// console or closed pipe must not change how the host exits. Mirrors
/// `display_log_write` in `backend/services.rs`. Release builds are
/// `windows_subsystem = "windows"`, so stderr is discarded: the same line is
/// appended to `%APPDATA%\ArcPower\exit.log` with a timestamp and pid.
/// The durable exit line: timestamp, pid, reason, tag. Split from the writer so
/// the format is testable without touching `%APPDATA%`.
fn exit_file_line(now_ms: u128, pid: u32, reason: &str, code: i32) -> String {
    format!("{now_ms} pid={pid} reason={reason} code={code}")
}

/// The durable panic line. The backtrace is appended by the hook separately so
/// this header stays one line and greppable.
fn panic_file_line(now_ms: u128, pid: u32, thread: &str, location: &str, message: &str) -> String {
    format!("{now_ms} pid={pid} thread={thread} location={location} message={message}")
}

fn exit_log_write(reason: &str, code: i32) {
    use std::io::Write;
    arc_power_tauri::backend::stability_runtime::set_exit_reason(reason);
    let line = exit_line(reason, code);
    let _ = writeln!(std::io::stderr(), "{line}");
    append_diagnostic("exit.log", &exit_file_line(wall_clock_ms(), std::process::id(), reason, code));
}

/// Record an unexpected process death. A Windows release build has no stderr,
/// so without this the thread/location/message/backtrace is lost.
fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current().name().unwrap_or("<unnamed>").to_owned();
        let location = info.location()
            .map(|location| format!("{}:{}:{}", location.file(), location.line(), location.column()))
            .unwrap_or_else(|| "unknown".into());
        let message = info.payload().downcast_ref::<&str>().map(|text| (*text).to_owned())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let backtrace = std::backtrace::Backtrace::force_capture();
        append_diagnostic("panic.log", &format!(
            "{}\n{}",
            panic_file_line(wall_clock_ms(), std::process::id(), &thread, &location, &message),
            backtrace,
        ));
        previous(info);
    }));
}
/// The optional compatibility-service pipe writer. Native-only builds never
/// construct one, but every consumer fails closed on its absence instead of
/// unwrapping.
#[allow(dead_code)]
struct Writer { stdin: transport::PipeStream, next_id: u64 }

/// Every broker IPC lock is recovered, never unwrapped, matching the crate-wide
/// `PoisonError::into_inner` convention. A panic while a broker lock is held
/// would otherwise poison it for the life of the process, and `fail()` runs on
/// the worker threads that deliver responses: a panic there takes response
/// delivery for every in-flight request with it. Each of these locks only
/// guards a flag (`writer`), an owned pipe handle (`child`) or one entry at a
/// time in a request map (`pending`), so using the poisoned value is safe:
/// no multi-step transaction is left half-applied by a single guard.
fn recovered_lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct Broker {
    session: String,
    writer: Mutex<Option<Writer>>,
    child: Mutex<Option<Child>>,
    pending: Mutex<HashMap<u64, mpsc::SyncSender<Reply>>>,
    ready: readiness::Readiness,
    permitted: HashSet<String>,
    role_channels: HashMap<String, HashSet<String>>,
    role_events: HashMap<String, HashSet<String>>,
    events: HashSet<String>,
    closing: std::sync::atomic::AtomicBool,
    allow_exit: std::sync::atomic::AtomicBool,
    failed: std::sync::atomic::AtomicBool,
    failure_close_requested: std::sync::atomic::AtomicBool,
    maintenance_pending: std::sync::atomic::AtomicBool,
    maintenance_boot_ready: std::sync::atomic::AtomicBool,
    maintenance_native_boot_ready: std::sync::atomic::AtomicBool,
    startup_reconcile_ready: std::sync::atomic::AtomicBool,
    /// Set once the broker is in an `Arc`; shutdown needs it to run the
    /// journal restore through the same apply route as every other write.
    weak_self: std::sync::OnceLock<std::sync::Weak<Broker>>,
    active_invocations: std::sync::atomic::AtomicUsize,
    tray_available: std::sync::atomic::AtomicBool,
    overlay_measured_devices: std::sync::atomic::AtomicUsize,
    host_events: mpsc::SyncSender<(String, String, Value)>,
    telemetry: Arc<telemetry::TelemetryHub>,
    stability: Option<Arc<arc_power_tauri::backend::stability_runtime::StabilityRuntime>>,
    /// The one admission owner for every recovery write (boot, shutdown,
    /// WebView fault, interactive reset and a run revert). It is the same
    /// handle the Stability runtime's `TuningSafetyIo` seam holds.
    recovery: native_tuning_safety::NativeRecovery,
    /// Operations admitted to a native GPU write or Stability window. A
    /// takeover closes admission and drains them before restoring anything.
    tuning_admissions: arc_power_tauri::backend::tuning_takeover::WriteAdmissions,
    recording: Arc<arc_power_tauri::backend::recording_hub::RecordingHub>,
    recording_status_pill: Option<Arc<recording_status_pill::RecordingStatusPill>>,
    fan_resume: Arc<arc_power_tauri::backend::fan_resume::FanResumeHub>,
    device_selection: Arc<arc_power_tauri::backend::device_selection::DeviceSelectionHub>,
    rtss_osd: Arc<arc_power_tauri::backend::rtss_osd::RtssOsdHub>,
    fps_provider: Arc<arc_power_tauri::backend::fps_provider::FpsProviderHub>,
    game_sessions: Option<Arc<arc_power_tauri::backend::game_session_hub::GameSessionHub>>,
    advanced_overlay: Option<Arc<arc_power_tauri::backend::advanced_overlay::AdvancedOverlayHub>>,
    arc_sleep: Option<Arc<arc_power_tauri::backend::arc_sleep_controller::ArcSleepController>>,
    native_store: Arc<arc_power_tauri::backend::native_store::NativeStore>,
    apply_transactions: Arc<arc_power_tauri::backend::apply_transaction::ApplyTransactionCoordinator>,
    startup_update: Arc<startup_update::StartupUpdateCoordinator>,
    startup_configuration_ready: std::sync::atomic::AtomicBool,
    startup_handoff_done: std::sync::atomic::AtomicBool,
    startup_handoff_lock: Mutex<()>,
    startup_main_reveal_expected: std::sync::atomic::AtomicBool,
    startup_splash_expected: std::sync::atomic::AtomicBool,
    startup_splash_lifecycle: std::sync::atomic::AtomicU8,
    startup_splash_timeout_elapsed: std::sync::atomic::AtomicBool,
    startup_main_ready: std::sync::atomic::AtomicBool,
    build_kind: arc_power_tauri::backend::native_system::BuildKind,
    mock_mode: bool,
    /// True when this elevated, non-mock Tauri host owns startup profile apply.
    /// Its report store is initialized before `Broker` is managed.
    native_boot_apply_owner: bool,
    /// True when the previous session left its `session-open.json` marker, so
    /// the host knows the last exit never reached `shutdown`. It never causes
    /// a write on its own; it is evidence attached to the boot report.
    unclean_previous_session: bool,
}

#[derive(Clone)]
struct ActiveInvocation(Arc<ActiveInvocationLease>);

struct ActiveInvocationLease(Arc<Broker>);

impl Drop for ActiveInvocationLease {
    fn drop(&mut self) {
        self.0.active_invocations.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn begin_active_invocation(broker: &Arc<Broker>) -> Result<ActiveInvocation, String> {
    use std::sync::atomic::Ordering::SeqCst;
    if broker.maintenance_pending.load(SeqCst) {
        return Err("Arc Power is restarting for maintenance".into());
    }
    broker.active_invocations.fetch_add(1, SeqCst);
    if broker.maintenance_pending.load(SeqCst) {
        broker.active_invocations.fetch_sub(1, SeqCst);
        return Err("Arc Power is restarting for maintenance".into());
    }
    Ok(ActiveInvocation(Arc::new(ActiveInvocationLease(broker.clone()))))
}

fn wait_startup_reconcile_ready(broker: &Broker) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(35);
    while !broker.startup_reconcile_ready.load(std::sync::atomic::Ordering::SeqCst) {
        if Instant::now() >= deadline {
            return Err("Native startup registration repair did not finish. Maintenance was cancelled.".into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

/// Clear only the WebView2 cache, using the native relaunch helper. Durable
/// data resets use the separate maintenance route below.
fn clear_cache_and_relaunch(app: &tauri::AppHandle, broker: &Arc<Broker>, args: &Value) -> Reply {
    match arc_power_tauri::backend::wire::decode(args)? {
        arc_power_tauri::backend::wire::WireValue::Array(items) if items.is_empty() => {}
        arc_power_tauri::backend::wire::WireValue::Array(_) => {
            return Err("app:clear-cache-restart does not accept a payload".into());
        }
        _ => return Err("Expected argument array".into()),
    }
    broker.wait_channel_ready("app:clear-cache-restart")?;
    use std::sync::atomic::Ordering::SeqCst;
    let startup_deadline = Instant::now() + Duration::from_secs(35);
    while !broker.maintenance_boot_ready.load(SeqCst) || !broker.maintenance_native_boot_ready.load(SeqCst) {
        if Instant::now() >= startup_deadline {
            return Err("Arc Power startup checks did not finish. Cache maintenance was cancelled.".into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    wait_startup_reconcile_ready(broker)?;
    if broker.maintenance_pending.compare_exchange(false, true, SeqCst, SeqCst).is_err() {
        return Err("Arc Power maintenance is already in progress".into());
    }

    let download_root = broker.native_store.root().to_path_buf();
    if let Err(error) = arc_power_tauri::backend::intel_driver_download::IntelDriverDownloadService::quiesce_shared(
        &download_root, Duration::from_secs(25)) {
        let _ = arc_power_tauri::backend::intel_driver_download::IntelDriverDownloadService::resume_shared(&download_root);
        broker.maintenance_pending.store(false, SeqCst);
        return Err(error);
    }
    arc_power_tauri::backend::postprocess_sharpening::quiesce_shared();

    // The gate rejects new renderer work. Drain all requests accepted before
    // it, including compatibility callbacks, before handing off the relaunch.
    let deadline = Instant::now() + Duration::from_secs(16);
    loop {
        let pending_empty = match broker.pending.lock() {
            Ok(pending) => pending.is_empty(),
            Err(_) => {
                let _ = arc_power_tauri::backend::intel_driver_download::IntelDriverDownloadService::resume_shared(&download_root);
                broker.maintenance_pending.store(false, SeqCst);
                return Err("Broker request queue is unavailable during maintenance".into());
            }
        };
        if broker.active_invocations.load(SeqCst) == 0 && pending_empty { break; }
        if Instant::now() >= deadline {
            let _ = arc_power_tauri::backend::intel_driver_download::IntelDriverDownloadService::resume_shared(&download_root);
            broker.maintenance_pending.store(false, SeqCst);
            return Err("Arc Power requests did not drain. Cache maintenance was cancelled.".into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    let mut relaunch_args: Vec<String> = std::env::args().skip(1)
        .filter(|arg| arg == "--profile-boot")
        .collect();
    relaunch_args.push("--clear-cache".into());
    if let Err(error) = lifecycle::spawn_relaunch_waiter(relaunch_args) {
        let _ = arc_power_tauri::backend::intel_driver_download::IntelDriverDownloadService::resume_shared(&download_root);
        broker.maintenance_pending.store(false, SeqCst);
        return Err(error);
    }

    broker.allow_exit.store(true, SeqCst);
    exit_log_write("native-clear-cache-restart", 0);
    app.exit(0);
    arc_power_tauri::backend::wire::encode_json(&json!({"ok":true,"restarting":true}))
}

fn maintenance_action(args: &Value) -> Result<&'static str, String> {
    let arc_power_tauri::backend::wire::WireValue::Array(items) =
        arc_power_tauri::backend::wire::decode(args)? else {
            return Err("Expected argument array".into());
        };
    if items.len() != 1 { return Err("app:maintenance-restart requires a valid maintenance action".into()); }
    let arc_power_tauri::backend::wire::WireValue::String(action) = &items[0] else {
        return Err("app:maintenance-restart requires a valid maintenance action".into());
    };
    match action.as_str() {
        "clear-cache" => Ok("clear-cache"),
        "reset" => Ok("reset"),
        "reset-with-drivers" => Ok("reset-with-drivers"),
        _ => Err("app:maintenance-restart requires a valid maintenance action".into()),
    }
}

fn clear_rtss_boot_preference(store: &arc_power_tauri::backend::native_store::NativeStore) -> Result<(), String> {
    arc_power_tauri::backend::settings_patch::with_save_queue(|| {
        let encoded = arc_power_tauri::backend::wire::encode_json(&json!([]))?;
        let loaded = store.invoke("load-settings", &encoded)?;
        let mut settings = arc_power_tauri::backend::wire::decode(&loaded)?.into_json()?;
        if settings.as_object().is_some() && settings.get("rtssOnBoot").and_then(Value::as_bool) == Some(true) {
            settings["rtssOnBoot"] = json!(false);
            let encoded = arc_power_tauri::backend::wire::encode_json(&json!([settings]))?;
            store.invoke("save-settings", &encoded)?;
        }
        Ok(())
    })
}

fn restore_rtss_boot_preference(
    store: &arc_power_tauri::backend::native_store::NativeStore,
    previous: Option<bool>,
) -> Result<(), String> {
    let Some(previous) = previous else { return Ok(()); };
    arc_power_tauri::backend::settings_patch::with_save_queue(|| {
        let encoded = arc_power_tauri::backend::wire::encode_json(&json!([]))?;
        let loaded = store.invoke("load-settings", &encoded)?;
        let mut settings = arc_power_tauri::backend::wire::decode(&loaded)?.into_json()?;
        if settings.as_object().is_some() && settings.get("rtssOnBoot").and_then(Value::as_bool) != Some(previous) {
            settings["rtssOnBoot"] = json!(previous);
            let encoded = arc_power_tauri::backend::wire::encode_json(&json!([settings]))?;
            store.invoke("save-settings", &encoded)?;
        }
        Ok(())
    })
}

#[derive(Clone, Debug)]
struct MaintenanceCleanupSnapshot {
    startup: arc_power_tauri::backend::startup::RegistrationSnapshot,
    legacy_startup: arc_power_tauri::backend::startup::LegacyRegistrationSnapshot,
    rtss_run_value: Option<String>,
    boot_apply_task: Option<Vec<u8>>,
    rtss_on_boot: Option<bool>,
}

fn snapshot_maintenance_cleanup(broker: &Broker) -> Result<MaintenanceCleanupSnapshot, String> {
    let settings_args = arc_power_tauri::backend::wire::encode_json(&json!([]))?;
    let settings_reply = broker.native_store.invoke("load-settings", &settings_args)?;
    let settings = arc_power_tauri::backend::wire::decode(&settings_reply)?.into_json()?;
    Ok(MaintenanceCleanupSnapshot {
        startup: arc_power_tauri::backend::startup::registration_snapshot(broker.build_kind)?,
        legacy_startup: arc_power_tauri::backend::startup::legacy_registration_snapshot()?,
        rtss_run_value: arc_power_tauri::backend::rtss_startup::registration_snapshot()?,
        boot_apply_task: arc_power_tauri::backend::startup::boot_apply_task_snapshot()?,
        rtss_on_boot: settings.get("rtssOnBoot").and_then(Value::as_bool),
    })
}

fn rollback_maintenance_cleanup(broker: &Broker, snapshot: &MaintenanceCleanupSnapshot) -> Vec<String> {
    let mut failures = Vec::new();
    let mut attempt = |label: &str, result: Result<(), String>| {
        if let Err(error) = result { failures.push(format!("{label}: {error}")); }
    };
    attempt("Legacy startup registrations", arc_power_tauri::backend::startup::restore_legacy_registration(
        &snapshot.legacy_startup));
    attempt("Arc Power startup registration", arc_power_tauri::backend::startup::restore_registration(
        broker.build_kind, snapshot.startup.clone()));
    attempt("RTSS boot preference", restore_rtss_boot_preference(&broker.native_store, snapshot.rtss_on_boot));
    attempt("ArcPowerBootApply task", arc_power_tauri::backend::startup::restore_boot_apply_task(
        snapshot.boot_apply_task.as_deref()));
    attempt("RTSS startup registration", arc_power_tauri::backend::rtss_startup::restore_registration(
        snapshot.rtss_run_value.as_deref()));
    drop(attempt);
    failures
}

fn maintenance_abort_before_teardown(broker: &Broker, download_root: &std::path::Path, error: String) -> Reply {
    match arc_power_tauri::backend::intel_driver_download::IntelDriverDownloadService::resume_shared(download_root) {
        Ok(()) => {
            broker.maintenance_pending.store(false, std::sync::atomic::Ordering::SeqCst);
            Err(error)
        }
        Err(resume_error) => Err(format!("{error}; driver downloads could not resume, so Arc Power remains quiesced: {resume_error}")),
    }
}

fn maintenance_abort_with_rollback(
    broker: &Broker,
    download_root: &std::path::Path,
    snapshot: &MaintenanceCleanupSnapshot,
    error: String,
) -> Reply {
    let mut failures = rollback_maintenance_cleanup(broker, snapshot);
    if let Err(error) = arc_power_tauri::backend::intel_driver_download::IntelDriverDownloadService::resume_shared(download_root) {
        failures.push(format!("driver download service: {error}"));
    }
    if failures.is_empty() {
        broker.maintenance_pending.store(false, std::sync::atomic::Ordering::SeqCst);
        Err(error)
    } else {
        Err(format!("{error}; rollback also failed, so Arc Power remains quiesced: {}", failures.join("; ")))
    }
}

fn show_maintenance_reset_failure(error: &str) {
    let body = format!(
        "Arc Power could not finish resetting saved data. Some saved data may already have been removed. Arc Power will restart with the remaining data after clearing its WebView2 cache.\n\nDetails: {error}"
    );
    #[cfg(windows)] {
        let title: Vec<u16> = "Arc Power reset incomplete\0".encode_utf16().collect();
        let text: Vec<u16> = body.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), 0x00000010); }
    }
    #[cfg(not(windows))]
    eprintln!("Arc Power reset incomplete: {body}");
}

/// Reset actions are fully prepared before the compatibility child is stopped.
/// The relaunch waiter is started before teardown so a late reset I/O failure
/// still returns the user to a fresh host with only the WebView2 cache cleared.
fn maintenance_and_relaunch(app: &tauri::AppHandle, broker: &Arc<Broker>, args: &Value) -> Reply {
    let action = maintenance_action(args)?;
    broker.wait_channel_ready("app:maintenance-restart")?;
    use std::sync::atomic::Ordering::SeqCst;
    let startup_deadline = Instant::now() + Duration::from_secs(35);
    while !broker.maintenance_boot_ready.load(SeqCst) || !broker.maintenance_native_boot_ready.load(SeqCst) {
        if Instant::now() >= startup_deadline {
            return Err("Arc Power startup checks did not finish. Maintenance was cancelled.".into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    wait_startup_reconcile_ready(broker)?;
    if broker.maintenance_pending.compare_exchange(false, true, SeqCst, SeqCst).is_err() {
        return Err("Arc Power maintenance is already in progress".into());
    }

    let download_root = broker.native_store.root().to_path_buf();
    if let Err(error) = arc_power_tauri::backend::intel_driver_download::IntelDriverDownloadService::quiesce_shared(
        &download_root, Duration::from_secs(25)) {
        return maintenance_abort_before_teardown(broker, &download_root, error);
    }
    let drain_deadline = Instant::now() + Duration::from_secs(16);
    loop {
        let pending_empty = match broker.pending.lock() {
            Ok(pending) => pending.is_empty(),
            Err(_) => return maintenance_abort_before_teardown(
                broker, &download_root, "Broker request queue is unavailable during maintenance".into()),
        };
        if broker.active_invocations.load(SeqCst) == 0 && pending_empty { break; }
        if Instant::now() >= drain_deadline {
            return maintenance_abort_before_teardown(
                broker, &download_root, "Arc Power requests did not drain. Maintenance was cancelled.".into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    let reset = action != "clear-cache";
    let app_data_root = if reset {
        let Some(root) = std::env::var_os("APPDATA").map(PathBuf::from) else {
            return maintenance_abort_before_teardown(broker, &download_root, "APPDATA is required for Arc Power data reset".into());
        };
        if !root.is_absolute() {
            return maintenance_abort_before_teardown(broker, &download_root, "APPDATA must be an absolute path for Arc Power data reset".into());
        }
        Some(root)
    } else { None };

    let cleanup_snapshot = if let Some(root) = app_data_root.as_ref() {
        let include_driver_downloads = action == "reset-with-drivers";
        if let Err(error) = lifecycle::preflight_arc_power_data_reset_at(root, include_driver_downloads) {
            return maintenance_abort_before_teardown(broker, &download_root, error);
        }
        match snapshot_maintenance_cleanup(broker) {
            Ok(snapshot) => Some(snapshot),
            Err(error) => return maintenance_abort_before_teardown(broker, &download_root, error),
        }
    } else { None };

    if reset {
        if let Err(error) = arc_power_tauri::backend::rtss_startup::set(false) {
            return maintenance_abort_with_rollback(broker, &download_root,
                cleanup_snapshot.as_ref().expect("reset cleanup snapshot"), error);
        }
        if let Err(error) = arc_power_tauri::backend::startup::remove_boot_apply_task() {
            return maintenance_abort_with_rollback(broker, &download_root,
                cleanup_snapshot.as_ref().expect("reset cleanup snapshot"), error);
        }
        if let Err(error) = clear_rtss_boot_preference(&broker.native_store) {
            return maintenance_abort_with_rollback(broker, &download_root,
                cleanup_snapshot.as_ref().expect("reset cleanup snapshot"), error);
        }
        if let Err(error) = arc_power_tauri::backend::startup::set_registration(broker.build_kind, false) {
            return maintenance_abort_with_rollback(broker, &download_root,
                cleanup_snapshot.as_ref().expect("reset cleanup snapshot"), error);
        }
    }

    let mut relaunch_args: Vec<String> = std::env::args().skip(1)
        .filter(|arg| arg == "--profile-boot")
        .collect();
    relaunch_args.push("--clear-cache".into());
    // A post-teardown reset error is reported in a modal dialog before this
    // process exits, so the maintenance helper must not time out while the
    // user is reading it.
    if let Err(error) = lifecycle::spawn_relaunch_waiter_indefinite(relaunch_args) {
        if let Some(snapshot) = cleanup_snapshot.as_ref() {
            return maintenance_abort_with_rollback(broker, &download_root, snapshot, error);
        }
        return maintenance_abort_before_teardown(broker, &download_root, error);
    }

    arc_power_tauri::backend::postprocess_sharpening::quiesce_shared();
    broker.shutdown();
    let reset_result = if let Some(app_data_root) = app_data_root {
        lifecycle::reset_arc_power_data_at(&app_data_root, action == "reset-with-drivers").map(|_| ())
    } else { Ok(()) };
    broker.allow_exit.store(true, SeqCst);
    match reset_result {
        Ok(()) => {
            exit_log_write("native-maintenance-restart", 0);
            app.exit(0);
            arc_power_tauri::backend::wire::encode_json(&json!({"ok":true,"restarting":true}))
        }
        Err(error) => {
            eprintln!("[maintenance] data reset failed after teardown: {error}");
            show_maintenance_reset_failure(&error);
            exit_log_write("native-maintenance-reset-failed", 1);
            app.exit(1);
            Err(error)
        }
    }
}

fn contract_set(contract: &Value, field: &str) -> HashSet<String> {
    contract[field].as_array().expect("generated bridge contract").iter().map(|v| v.as_str().unwrap().to_owned()).collect()
}

/// Native auxiliary windows are not registry proxies. Forward their
/// unmigrated channels through the main proxy, which owns the broker-ready
/// channel manifest.
fn broker_forward_target(role: &str, label: &str, mock_mode: bool) -> String {
    if !mock_mode && role == "advanced-overlay" { "main".into() } else { label.to_owned() }
}

/// The native host answers `fps-poll` from the native FPS provider chain
/// (RTSS -> PresentMon sidecar -> null) for every role whose channel allow-list
/// authorizes it. Mock runs keep the compatibility broker's synthetic sample.
fn native_fps_poll_owned(role: &str, channel: &str, mock_mode: bool) -> bool {
    channel == "fps-poll" && !mock_mode && matches!(role, "main" | "overlay")
}

/// Native channels whose synchronous work (dialogs, file I/O, device inventory,
/// driver/registry helpers, screen capture selection) must not run on the async
/// runtime thread in non-mock runs. Mock runs keep the explicit service fallback.
fn native_invoke_uses_blocking_pool(channel: &str, mock_mode: bool) -> bool {
    !mock_mode
        && (matches!(
            channel,
            "intel-driver-download-start"
                | "intel-driver-install"
                | "registry-catalog"
                | "registry-apply"
                | "recording-choose-folder"
                | "monitor-log-choose-folder"
                | "game-catalog-add"
                | "profiles-export-file"
                | "profiles-import-file"
        ) || arc_power_tauri::backend::postprocess_sharpening::is_channel(channel))
}

/// Run the native main-window close bridge action for the main role. Mock
/// runs are native too: with no tray the product close policy exits the
/// process. Other window roles keep the compatibility service's close handling.
fn native_window_close_request(
    channel: &str,
    role: &str,
    args: &Value,
    handle_close: impl FnOnce() -> bool,
    on_failure: impl FnOnce(),
) -> Result<Option<Value>, String> {
    if role != "main" || channel != "window-close" { return Ok(None); }
    let arc_power_tauri::backend::wire::WireValue::Array(payloads) =
        arc_power_tauri::backend::wire::decode(args)? else {
            return Err("Expected argument array".into());
        };
    if !payloads.is_empty() { return Err("window-close takes no payload".into()); }
    if !handle_close() {
        on_failure();
        return Err("window-close: the close event could not be queued; service shutdown was requested".into());
    }
    Ok(Some(json!({"t":"undefined"})))
}

/// Match the product close behavior: only literal `true` plus a successfully
/// created tray icon hides the main window. A missing cache, malformed value,
/// failed read, or unavailable tray uses normal close.
fn close_to_tray_enabled(broker: &Broker) -> bool {
    broker.tray_available.load(std::sync::atomic::Ordering::SeqCst)
        && broker.native_store.settings_store().load_settings_sync().ok().flatten()
            .is_some_and(|settings| settings.get("closeToTray").and_then(Value::as_bool) == Some(true))
}

/// Let normal product exits pass the `ExitRequested` guard and run the common
/// `RunEvent::Exit` shutdown cleanup.
fn request_controlled_host_exit(app: &tauri::AppHandle, broker: &Broker) {
    broker.allow_exit.store(true, std::sync::atomic::Ordering::SeqCst);
    exit_log_write("host-exit", 0);
    app.exit(0);
}

/// Apply the product close policy to the main window only. Transport failures
/// retain the bounded cleanup path, which drains or terminates the broker.
fn handle_native_main_close(app: &tauri::AppHandle, window: &tauri::WebviewWindow, broker: &Arc<Broker>) {
    if broker.allow_exit.load(std::sync::atomic::Ordering::SeqCst) { return; }
    if broker.failed.load(std::sync::atomic::Ordering::SeqCst) {
        broker.close_failed(app.clone());
        return;
    }
    if close_to_tray_enabled(broker) {
        match window.hide() {
            Ok(()) => {
                crate::tray::suspend_main_webview(app);
                broker.host_event_to("main", "hide", json!({}))
            }
            Err(error) => {
                eprintln!("[window-close] could not hide the main window: {error}");
                request_controlled_host_exit(app, broker);
            }
        }
    } else {
        request_controlled_host_exit(app, broker);
    }
}

/// Main-targeted broker events also reach live Advanced Overlay panels when the
/// event is authorized for the `advanced-overlay` role. Other roles never
/// receive this fan-out. Both normal and isolated mock hosts deliver the same
/// role/channel allow-listed events; mock mode never widens authorization.
fn advanced_overlay_event_targets<'a>(channel: &str, _mock_mode: bool,
    role_events: &HashMap<String, HashSet<String>>,
    labels: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    if !role_events.get("advanced-overlay")
        .is_some_and(|events| events.contains(channel)) {
        return Vec::new();
    }
    labels.into_iter()
        .filter(|label| roles::role(label) == Some("advanced-overlay"))
        .cloned().collect()
}

/// Role-targeted native event sink. One place owns the label/role fan-out, so
/// a new pushed channel only has to appear in `device_selection::target_roles`.
fn role_event_sink(app: tauri::AppHandle) -> impl Fn(&str, Value) + Send + Sync + 'static {
    move |channel: &str, args: Value| {
        let targets = arc_power_tauri::backend::device_selection::target_roles(channel);
        if targets.is_empty() { return; }
        for (label, _window) in app.webview_windows() {
            if roles::role(&label).is_some_and(|role| targets.contains(&role)) {
                let _ = app.emit_to(label.as_str(), "arc-power:broker-event",
                    json!({"channel": channel, "args": args.clone()}));
            }
        }
    }
}

/// `stability:status` is a main-window-only push. Keeping the target and the
/// broker-event envelope in one helper makes that scope testable without an
/// AppHandle.
fn stability_status_target() -> &'static str { "main" }

fn stability_status_event(status: &Value) -> Value {
    let args = arc_power_tauri::backend::wire::encode_json(&json!([status]))
        .unwrap_or_else(|_| json!({"t":"array","v":[]}));
    json!({"channel":"stability:status","args":args})
}

fn recording_snapshot_due(last: Option<Instant>, now: Instant) -> bool {
    last.map_or(true, |last| now.duration_since(last) >= Duration::from_millis(250))
}

fn prefer_latest_recording_state(snapshot: Option<Value>, event: Value) -> Value {
    snapshot.unwrap_or(event)
}

fn recording_pill_enabled(settings: Result<Value, String>) -> bool {
    settings.ok().is_some_and(|settings|
        settings.get("overlayRecordingPill").and_then(Value::as_bool) == Some(true))
}

fn recording_pill_enabled_value(settings: &Value) -> bool {
    settings.get("overlayRecordingPill").and_then(Value::as_bool) == Some(true)
}

fn recording_pill_settings_payload(settings: &Value) -> Option<Value> {
    let mut payload = serde_json::Map::new();
    if let Some(enabled) = settings.get("overlayRecordingPill").and_then(Value::as_bool) {
        payload.insert("enabled".into(), json!(enabled));
    }
    if let Some(enabled) = settings.get("recordingToastsEnabled").and_then(Value::as_bool) {
        payload.insert("toastsEnabled".into(), json!(enabled));
    }
    (!payload.is_empty()).then_some(Value::Object(payload))
}

static RECORDING_PILL_PUBLISH_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn publish_recording_pill_snapshot(
    lock: &std::sync::Mutex<()>,
    load: impl FnOnce() -> Option<Value>,
    publish: impl FnOnce(Value),
) {
    let _guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(settings) = load() { publish(settings); }
}

fn publish_recording_pill_settings(app: &tauri::AppHandle, broker: &Broker) {
    publish_recording_pill_snapshot(&RECORDING_PILL_PUBLISH_LOCK,
        || broker.native_store.settings_store().load_settings_sync().ok().flatten(),
        |settings| publish_recording_pill_settings_snapshot(app, broker, settings));
}

fn publish_recording_pill_settings_snapshot(app: &tauri::AppHandle, broker: &Broker, settings: Value) {
    if let Some(pill) = broker.recording_status_pill.as_ref() {
        pill.set_enabled(recording_pill_enabled_value(&settings));
    }
    let Some(payload) = recording_pill_settings_payload(&settings) else { return; };
    let Ok(args) = arc_power_tauri::backend::wire::encode_json(&json!([payload])) else { return; };
    for (label, _) in app.webview_windows() {
        if matches!(roles::role(&label), Some("main" | "advanced-overlay")) {
            let _ = app.emit_to(label.as_str(), "arc-power:broker-event", json!({"channel":"recording:pill-settings", "args":args}));
        }
    }
}

fn wait_for_device_manifest_before_renderer_ready(role: Option<&str>, native_pill_owner: bool) -> bool {
    // The tray menu needs no device inventory and must not wait for one; a
    // slow GPU manifest would otherwise keep the menu invisible and force the
    // native fallback on every open.
    role != Some("splash") && role != Some("tray-menu")
        && !(role == Some("recording-status-pill") && native_pill_owner)
}

fn startup_splash_dismissal_ready(mock_mode: bool, main_ready: bool, splash_ready: bool) -> bool {
    !mock_mode && main_ready && splash_ready
}

const SPLASH_PENDING: u8 = 0;
const SPLASH_READY: u8 = 1;
const SPLASH_TIMED_OUT: u8 = 2;

fn claim_splash_ready(lifecycle: &std::sync::atomic::AtomicU8) -> bool {
    lifecycle.compare_exchange(SPLASH_PENDING, SPLASH_READY,
        std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst).is_ok()
}

fn claim_splash_timeout(lifecycle: &std::sync::atomic::AtomicU8) -> bool {
    lifecycle.compare_exchange(SPLASH_PENDING, SPLASH_TIMED_OUT,
        std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst).is_ok()
}

fn claim_splash_timeout_if_ready(
    lifecycle: &std::sync::atomic::AtomicU8,
    timeout_elapsed: bool,
    main_ready: bool,
) -> bool {
    timeout_elapsed && main_ready && claim_splash_timeout(lifecycle)
}

fn startup_splash_watchdog_should_run(lifecycle: u8, splash_expected: bool, splash_exists: bool, handoff_done: bool) -> bool {
    !handoff_done && splash_expected && (lifecycle != SPLASH_READY || !splash_exists)
}

fn startup_main_should_be_visible(settings: Result<Value, String>) -> bool {
    !settings.ok().and_then(|value| value.get("startMinimized").and_then(Value::as_bool)).unwrap_or(false)
}

/// The native host reveals its own main window after startup in every
/// non-mock build, including Dev: the compatibility service used to perform
/// that window operation and no longer runs.
fn native_startup_reveal_expected(mock_mode: bool) -> bool {
    !mock_mode
}

fn native_startup_handoff_ready(
    mock_mode: bool,
    configuration_ready: bool,
    reveal_expected: bool,
    splash_expected: bool,
    main_ready: bool,
    splash_ready: bool,
    splash_exists: bool,
) -> bool {
    !mock_mode && configuration_ready && reveal_expected && main_ready
        && (!splash_expected || splash_ready || !splash_exists)
}

fn reveal_native_main_after_startup(app: &tauri::AppHandle, broker: &Broker) {
    let Some(window) = app.get_webview_window("main") else { return; };
    if startup_main_should_be_visible(broker.native_store.settings_store().load_settings_sync()
        .map(|value| value.unwrap_or(Value::Null))) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn dismiss_startup_splash_when_renderers_ready(app: &tauri::AppHandle, broker: &Broker) {
    use std::sync::atomic::Ordering::SeqCst;
    let splash_expected = broker.startup_splash_expected.load(SeqCst);
    let splash_exists = app.get_webview_window("splash-1000000").is_some();
    if native_startup_handoff_ready(
        broker.mock_mode,
        broker.startup_configuration_ready.load(SeqCst),
        broker.startup_main_reveal_expected.load(SeqCst),
        splash_expected,
        broker.startup_main_ready.load(SeqCst),
        broker.startup_splash_lifecycle.load(SeqCst) == SPLASH_READY,
        splash_exists,
    ) {
        {
            let Ok(_guard) = broker.startup_handoff_lock.lock() else { return; };
            if splash_expected && !broker.startup_update.can_dismiss_for_boot() { return; }
            if !claim_startup_handoff(&broker.startup_handoff_done) { return; }
        }
        if splash_expected {
            let _ = dismiss_native_startup_splash(app, broker);
        }
        reveal_native_main_after_startup(app, broker);
    }
}

fn claim_startup_handoff(done: &std::sync::atomic::AtomicBool) -> bool {
    done.compare_exchange(false, true, std::sync::atomic::Ordering::SeqCst,
        std::sync::atomic::Ordering::SeqCst).is_ok()
}

fn fail_timed_out_splash_when_main_is_ready(app: &tauri::AppHandle, broker: &Broker) {
    use std::sync::atomic::Ordering::SeqCst;
    let Ok(guard) = broker.startup_handoff_lock.lock() else { return; };
    if broker.startup_handoff_done.load(SeqCst) { return; }
    if !claim_splash_timeout_if_ready(
        &broker.startup_splash_lifecycle,
        broker.startup_splash_timeout_elapsed.load(SeqCst),
        broker.startup_main_ready.load(SeqCst),
    )
        || !broker.startup_splash_expected.load(SeqCst)
    {
        return;
    }
    let transition = broker.startup_update.fatal();
    drop(guard);
    publish_startup_update_transition(app, broker, transition);
    if let Some(splash) = app.get_webview_window("splash-1000000") {
        let _ = splash.destroy();
    }
    dismiss_startup_splash_when_renderers_ready(app, broker);
}

const STARTUP_SPLASH_READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);

fn start_startup_splash_ready_timeout(app: &tauri::AppHandle, broker: &Arc<Broker>) {
    let app = app.clone();
    let broker = broker.clone();
    let _ = std::thread::Builder::new()
        .name("arc-startup-splash-ready-timeout".into())
        .spawn(move || {
            std::thread::sleep(STARTUP_SPLASH_READY_TIMEOUT);
            use std::sync::atomic::Ordering::SeqCst;
            let splash_missing = app.get_webview_window("splash-1000000").is_none();
            if !startup_splash_watchdog_should_run(
                broker.startup_splash_lifecycle.load(SeqCst),
                broker.startup_splash_expected.load(SeqCst),
                !splash_missing,
                broker.startup_handoff_done.load(SeqCst),
            ) {
                return;
            }
            broker.startup_splash_timeout_elapsed.store(true, SeqCst);
            if splash_missing {
                // A destroyed splash cannot receive Skip/Update Now. Settle
                // the gate so a ready main window cannot remain hidden forever.
                let Ok(guard) = broker.startup_handoff_lock.lock() else { return; };
                if broker.startup_handoff_done.load(SeqCst) { return; }
                let transition = broker.startup_update.fatal();
                drop(guard);
                publish_startup_update_transition(&app, &broker, transition);
                dismiss_startup_splash_when_renderers_ready(&app, &broker);
                return;
            }
            // Keep the visible splash in place until main is ready, so the
            // timeout cannot leave both windows hidden. The main-ready path
            // then fails open explicitly if splash never became interactive.
            fail_timed_out_splash_when_main_is_ready(&app, &broker);
        });
}

#[cfg(test)]
mod startup_reveal_tests {
    use super::{claim_splash_ready, claim_splash_timeout, claim_splash_timeout_if_ready, claim_startup_handoff, native_startup_handoff_ready,
        native_startup_reveal_expected, startup_main_should_be_visible, startup_splash_watchdog_should_run,
        STARTUP_SPLASH_READY_TIMEOUT, SPLASH_PENDING, SPLASH_READY};
    use serde_json::json;

    #[test]
    fn startup_reveal_honors_minimized_preference_and_defaults_to_visible() {
        assert!(startup_main_should_be_visible(Ok(json!({"startMinimized": false}))));
        assert!(!startup_main_should_be_visible(Ok(json!({"startMinimized": true}))));
        assert!(startup_main_should_be_visible(Ok(json!({}))));
        assert!(startup_main_should_be_visible(Err("settings unavailable".into())));
    }

    #[test]
    fn native_reveal_is_enabled_for_every_non_mock_host_including_dev() {
        assert!(native_startup_reveal_expected(false));
        assert!(!native_startup_reveal_expected(true));
    }

    #[test]
    fn splash_handoff_waits_for_renderers_but_recovers_when_splash_is_missing() {
        assert!(!native_startup_handoff_ready(false, false, true, false, true, false, false));
        assert!(!native_startup_handoff_ready(false, false, true, true, true, false, false));
        assert!(!native_startup_handoff_ready(false, true, true, true, false, true, true));
        assert!(!native_startup_handoff_ready(false, true, true, true, true, false, true));
        assert!(native_startup_handoff_ready(false, true, true, true, true, true, true));
        assert!(native_startup_handoff_ready(false, true, true, true, true, false, false));
        assert!(native_startup_handoff_ready(false, true, true, false, true, false, false));
        assert!(!native_startup_handoff_ready(true, true, true, true, true, true, true));
        assert!(!native_startup_handoff_ready(false, true, false, true, false, false, false));
    }

    #[test]
    fn startup_handoff_is_claimed_only_once() {
        let done = std::sync::atomic::AtomicBool::new(false);
        assert!(claim_startup_handoff(&done));
        assert!(!claim_startup_handoff(&done));
    }

    #[test]
    fn splash_readiness_timeout_exceeds_the_update_check_window() {
        assert!(STARTUP_SPLASH_READY_TIMEOUT > crate::startup_update::STARTUP_CHECK_TIMEOUT);
    }

    #[test]
    fn splash_ready_and_timeout_have_one_atomic_winner() {
        let ready_first = std::sync::atomic::AtomicU8::new(SPLASH_PENDING);
        assert!(claim_splash_ready(&ready_first));
        assert!(!claim_splash_timeout(&ready_first));

        let timeout_first = std::sync::atomic::AtomicU8::new(SPLASH_PENDING);
        assert!(claim_splash_timeout(&timeout_first));
        assert!(!claim_splash_ready(&timeout_first));
    }

    #[test]
    fn elapsed_splash_timeout_waits_for_main_and_late_splash_ready_can_win() {
        let delayed_main = std::sync::atomic::AtomicU8::new(SPLASH_PENDING);
        assert!(!claim_splash_timeout_if_ready(&delayed_main, true, false));
        assert!(claim_splash_ready(&delayed_main));
        assert!(!claim_splash_timeout_if_ready(&delayed_main, true, true));

        let delayed_splash = std::sync::atomic::AtomicU8::new(SPLASH_PENDING);
        assert!(!claim_splash_timeout_if_ready(&delayed_splash, false, true));
        assert!(claim_splash_timeout_if_ready(&delayed_splash, true, true));
        assert!(!claim_splash_ready(&delayed_splash));
    }

    #[test]
    fn splash_watchdog_recovers_a_missing_window_even_after_renderer_ready() {
        assert!(!startup_splash_watchdog_should_run(SPLASH_READY, true, true, false));
        assert!(startup_splash_watchdog_should_run(SPLASH_READY, true, false, false));
        assert!(!startup_splash_watchdog_should_run(SPLASH_READY, false, false, false));
        assert!(!startup_splash_watchdog_should_run(SPLASH_READY, true, false, true));
        assert!(!startup_splash_watchdog_should_run(SPLASH_PENDING, true, false, true));
    }
}

fn native_stability_resolve(device_key: &str) -> Option<Value> {
    let devices = arc_power_tauri::backend::gpu_devices::list_devices_merged();
    let rows = devices.as_array().cloned().unwrap_or_default();
    arc_power_tauri::backend::stability_runtime::match_device_by_key(&rows, device_key)
}

fn native_stability_settings(target: &Value) -> Value {
    let Some(device_id) = target.get("id").and_then(Value::as_u64) else { return json!({}); };
    let Some(path) = arc_power_tauri::backend::gpu_devices::locate_dll() else { return json!({}); };
    let (mut settings, control_units) =
        arc_power_tauri::backend::gpu_capabilities::current_settings_with_units(&path, device_id)
            .unwrap_or_else(|_| (json!({}), Value::Null));
    if !settings.is_object() { settings = json!({}); }
    let name = target.get("name").and_then(Value::as_str).unwrap_or("");
    let power_limits = arc_power_tauri::backend::services::read_power_limits_for_device(device_id);
    let threshold_inputs = arc_power_tauri::backend::stability_runtime::device_threshold_inputs_with_control(
        name,
        &settings,
        control_units["powerLimitW"].as_str(),
        control_units["tempLimitC"].as_str(),
        &power_limits,
        &control_units,
    );
    settings["stabilityThresholdInputs"] = threshold_inputs;
    // The snapshot keeps the driver's raw value under `powerLimitW`, which on
    // Battlemage is a percentage. Record the real units (and the derived watts
    // when the board reference is known) so the persisted report cannot read
    // 100 % as 100 W.
    if let Value::Object(fields) =
        arc_power_tauri::backend::stability_runtime::snapshot_unit_fields(name, &settings, &control_units)
    {
        for (key, value) in fields { settings[key] = value; }
    }
    settings
}

fn native_stability_sample(target: &Value, telemetry: &telemetry::TelemetryHub,
    fps: &arc_power_tauri::backend::fps_provider::FpsProviderHub) -> Value {
    let received_at = arc_power_tauri::backend::platform_context::clock_snapshot()
        .map(|clock| clock.now_ms).unwrap_or(0.0);
    let Some(device_id) = target.get("id").and_then(Value::as_u64) else {
        return json!({"receivedAtMs":received_at,"readError":"selected device is unavailable"});
    };
    let sample = telemetry.latest_for_device(device_id);
    let mut keys = std::collections::HashSet::new();
    if let Some(key) = target.get("deviceKey").and_then(Value::as_str) { keys.insert(key.to_owned()); }
    for key in target.get("deviceKeys").and_then(Value::as_array).into_iter().flatten() {
        if let Some(key) = key.as_str() { keys.insert(key.to_owned()); }
    }
    let identity_matches = sample.as_ref().is_some_and(|sample| {
        sample.get("deviceKey").and_then(Value::as_str).is_none_or(|key| keys.contains(key))
    });
    let foreground = fps.foreground_metrics();
    let fps = foreground.get("fps").and_then(Value::as_f64);
    let fps_sample = if fps.is_some() || !foreground["api"].is_null() {
        json!({
            "fps":fps,
            "api":foreground.get("api").cloned().unwrap_or(Value::Null),
            "frameTimeMs":foreground.get("frameTimeMs").cloned().unwrap_or(Value::Null),
        })
    } else { Value::Null };
    let foreground_process = foreground.get("pid").and_then(Value::as_u64)
        .map(|pid| json!({"pid":pid})).unwrap_or(Value::Null);
    let read_error = if sample.is_none() { Some("telemetry sample unavailable") }
        else if !identity_matches { Some("telemetry sample identity mismatch") }
        else { None };
    let (driver_error, sample_missing) = stability_sample_flags(sample.as_ref(), identity_matches);
    json!({
        "sample":if identity_matches { sample } else { None::<Value> },
        "receivedAtMs":received_at,
        "fpsSample":fps_sample,
        "foregroundProcess":foreground_process,
        "readError":read_error,
        // The runtime's live driver-error lane. A missing sample is its own
        // flag so it can wait for a baseline before counting as a fault.
        "driverError":driver_error,
        "sampleMissing":sample_missing,
    })
}

/// IGCL status for a lost device (`ERROR_DEVICE_LOST`). The VRAM resolver
/// carries the driver status text, so the read is classified by its token.
const IGCL_DEVICE_LOST: u32 = 0x4000_0003;

/// `true` when a telemetry sample's IGCL read reported a lost device.
fn stability_sample_reports_device_lost(sample: &Value) -> bool {
    let token = format!("0x{IGCL_DEVICE_LOST:08x}");
    let lost = |text: &str| {
        let lower = text.to_ascii_lowercase();
        lower.contains(&token) || lower.contains("device lost") || lower.contains("device_lost")
    };
    sample.get("vramTempDetail").and_then(Value::as_str).is_some_and(lost)
        || sample.get("readError").and_then(Value::as_str).is_some_and(lost)
}

/// The two booleans native_stability_sample publishes:
/// `(driverError, sampleMissing)`. Identity mismatch and a DEVICE_LOST read are
/// driver errors; a plain absent sample is only "missing", and the runtime
/// decides whether it counts once a clean baseline exists.
fn stability_sample_flags(sample: Option<&Value>, identity_matches: bool) -> (bool, bool) {
    let sample_missing = sample.is_none();
    let identity_mismatched = sample.is_some() && !identity_matches;
    let driver_error = identity_mismatched
        || sample.is_some_and(stability_sample_reports_device_lost);
    (driver_error, sample_missing)
}

#[cfg(test)]
mod stability_sample_flag_tests {
    use super::{stability_sample_flags, stability_sample_reports_device_lost};
    use serde_json::json;

    #[test]
    fn device_loss_status_text_marks_the_sample() {
        let igcl_lost = json!({"vramTempStatus":"read-failed",
            "vramTempDetail":"ctlPowerTelemetryGetV2: IGCL returned 0x40000003"});
        assert!(stability_sample_reports_device_lost(&igcl_lost));
        // A compatibility status is not device loss.
        let unsupported = json!({"vramTempStatus":"unsupported",
            "vramTempDetail":"ctlPowerTelemetryGetV2: IGCL returned 0x4000000b"});
        assert!(!stability_sample_reports_device_lost(&unsupported));
        // An explicit descriptor from the driver is also recognised.
        assert!(stability_sample_reports_device_lost(&json!({"readError":"ERROR_DEVICE_LOST"})));
        assert!(!stability_sample_reports_device_lost(&json!({"tempC":60,"powerW":40})));
    }

    #[test]
    fn missing_mismatched_and_lost_samples_are_flagged_distinctly() {
        let clean = json!({"deviceKey":"gpu-a","tempC":60});
        assert_eq!(stability_sample_flags(Some(&clean), true), (false, false));
        // No sample at all: missing, not a driver error (the runtime decides
        // whether a baseline makes it one).
        assert_eq!(stability_sample_flags(None, false), (false, true));
        // A sample for another adapter: identity mismatch is a driver error.
        assert_eq!(stability_sample_flags(Some(&clean), false), (true, false));
        // A matching sample whose IGCL read lost the device.
        let lost = json!({"deviceKey":"gpu-a","vramTempDetail":"IGCL returned 0x40000003"});
        assert_eq!(stability_sample_flags(Some(&lost), true), (true, false));
    }
}

/// The `settings-cache` payload: the WHOLE settings snapshot, never a diff, so
/// the compatibility service can replace its cache in one step.
fn settings_cache_payload(settings: Option<Value>) -> Option<Value> {
    Some(json!({ "settings": settings? }))
}

/// Phase 2 of `profiles-settings-save`: a native save is invisible to the
/// compatibility service's `NativeProfileStore._settingsCache`, which supplies
/// the Electron/mock close policy, the toast gate and the compatibility
/// recording pill. After a landed save the host pushes the cache snapshot so
/// those readers see the saved values. The snapshot is an in-memory blocking
/// lock (no I/O) and the event is fire-and-forget: a dropped push never fails
/// or delays the save.
///
/// The native layout dispatcher reuses the same push for the same reason: its
/// transaction's committed snapshot is what the compatibility service needs to
/// resume as this request's layout defaults and as its own overlay baseline.
fn push_settings_cache(broker: &Broker) {
    // In packaged native-only runs there is no Electron NativeProfileStore
    // cache to update; cloning and forwarding a whole settings snapshot on
    // every save is pure waste. Dev/mock runs still need it for parity.
    if recovered_lock(&broker.writer).is_none() { return; }
    let settings = broker.native_store.settings_store().load_settings_sync().ok().flatten();
    if let Some(payload) = settings_cache_payload(settings) {
        broker.host_event("settings-cache", payload);
    }
}

/// After a landed native layout request: publish the transaction's own settings
/// snapshot, then refresh the surface that re-renders from it.
///
/// `ipc-core.js` publishes the committed snapshot inside its layout queue before
/// it re-applies the selected layout, so no reader can observe the reply without
/// the settings it produced. The native transaction holds the layout and
/// settings locks across both writes, so the snapshot published here is that
/// transaction's output rather than a later writer's. Rename and the snapshot
/// read never apply a layout and skip the refresh. Both steps are best effort
/// and never change the reply.
///
/// The advanced overlay panel is refreshed natively: it publishes the panel
/// payload from the settings document and re-applies its geometry, which is the
/// reaction the compatibility service performs. The software HUD envelope stays
/// with the compatibility service (its apply owns the Electron overlay window),
/// so an open classic HUD keeps its previous geometry until the next
/// settings-driven apply.
fn publish_layout_reaction(app: &tauri::AppHandle, broker: &Broker, channel: &str) {
    push_settings_cache(broker);
    if arc_power_tauri::backend::overlay_layout_channels::applies_layout(channel) {
        if let Some(service) = broker.advanced_overlay.as_ref() { service.poll(); }
        refresh_native_overlay(app, broker, true, true);
    }
}

/// Run the bounded registration reload and settings poll only after a
/// successful Electron-owned settings save in a normal Tauri run.
fn refresh_after_settings_save<Reload: FnOnce() -> (), Poll: FnOnce() -> ()>(channel: &str,
    mock_mode: bool, result: &Result<Value, String>, reload: Reload, poll: Poll) {
    if !mock_mode && channel == "profiles-settings-save" && result.is_ok() {
        reload();
        poll();
    }
}

/// Native aux windows are labelled by role plus a unique generation. The
/// compatibility broker's own counter starts near one million; use a high
/// numeric range so the two creators cannot collide.
static NEXT_ADVANCED_OVERLAY_GENERATION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1_000_000_000_000);
/// Process-lifetime revision for the native `oc-mode:updated` broadcast. Kept
/// separate from any host-event counter so a delayed reply can never look new.
static OC_MODE_REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn next_advanced_overlay_label(app: &tauri::AppHandle) -> String {
    loop {
        let generation = NEXT_ADVANCED_OVERLAY_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let label = format!("advanced-overlay-{generation}");
        if app.get_webview_window(&label).is_none() { return label; }
    }
}

fn primary_display_bounds(app: &tauri::AppHandle) -> arc_power_tauri::backend::advanced_overlay::DisplayBounds {
    use arc_power_tauri::backend::advanced_overlay::display_bounds_dip;
    match app.primary_monitor() {
        Ok(Some(monitor)) => {
            let scale = monitor.scale_factor();
            let position = monitor.position();
            let size = monitor.size();
            display_bounds_dip(position.x, position.y, size.width, size.height, scale)
        }
        _ => display_bounds_dip(0, 0, 1920, 1080, 1.0),
    }
}

/// Mock runs never register, query or report a real global hotkey. Normal
/// Tauri runs report the host shell's actual `RegisterHotKey` snapshot.
fn advanced_overlay_hotkey_callback(
    mock_mode: bool,
) -> arc_power_tauri::backend::advanced_overlay::HotkeyRegistered {
    if mock_mode {
        Box::new(|_| false)
    } else {
        Box::new(|accelerator: &str| {
            arc_power_tauri::backend::postprocess_sharpening::advanced_hotkey_registered(accelerator)
        })
    }
}

/// In mock mode the panel window may only be created when both the WebView data
/// directory (`APPDATA`) and the settings store live under the validated
/// isolated mock root. Non-mock runs do not call this check.
fn mock_advanced_overlay_root_allowed(
    mock_root: Option<&std::path::Path>,
    appdata: Option<&std::path::Path>,
    store_root: &std::path::Path,
) -> bool {
    mock_root.is_some_and(|root| {
        root.is_absolute()
            && appdata.is_some_and(|appdata| appdata.starts_with(root))
            && store_root.starts_with(root)
    })
}

struct NativeAdvancedOverlayWindows {
    app: tauri::AppHandle,
    mock_mode: bool,
    store_root: PathBuf,
}
impl NativeAdvancedOverlayWindows {
    fn windows(&self) -> Vec<(String, tauri::WebviewWindow)> {
        let mut windows: Vec<_> = self.app.webview_windows().into_iter()
            .filter(|(label, _)| roles::role(label) == Some("advanced-overlay"))
            .collect();
        windows.sort_by(|left, right| left.0.cmp(&right.0));
        windows
    }
}

impl arc_power_tauri::backend::advanced_overlay::PanelWindows for NativeAdvancedOverlayWindows {    fn panels(&self) -> Vec<arc_power_tauri::backend::advanced_overlay::PanelSnapshot> {
        use arc_power_tauri::backend::advanced_overlay::{PanelBounds, PanelSnapshot};
        self.windows().into_iter().map(|(label, window)| {
            let scale = window.scale_factor().unwrap_or(1.0);
            let position = window.outer_position().ok().map(|value| value.to_logical::<f64>(scale));
            let size = window.inner_size().ok().map(|value| value.to_logical::<f64>(scale));
            let bounds = position.zip(size).map(|(position, size)| PanelBounds {
                x: position.x, y: position.y, width: size.width, height: size.height,
            }).unwrap_or(PanelBounds { x: 0.0, y: 0.0, width: 0.0, height: 0.0 });
            PanelSnapshot { label, visible: window.is_visible().unwrap_or(false), bounds }
        }).collect()
    }

    fn create(&self, geometry: &arc_power_tauri::backend::advanced_overlay::PanelGeometry, theme: &str) -> Result<(), String> {
        if self.mock_mode {
            let mock_root = std::env::var_os("ARC_POWER_TAURI_MOCK_ROOT").map(PathBuf::from);
            let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
            if !mock_advanced_overlay_root_allowed(mock_root.as_deref(), appdata.as_deref(), &self.store_root) {
                return Err("Advanced overlay panel requires the isolated mock root".into());
            }
        }
        let label = next_advanced_overlay_label(&self.app);
        create_auxiliary_window(&self.app, &label, "advanced-overlay",
            geometry.x, geometry.y, geometry.width.max(1.0), geometry.height.max(1.0), Some(theme)).map(|_| ())
    }

    fn show(&self) {
        for (_, window) in self.windows() {
            let _ = window.show();
            let _ = window.set_always_on_top(true);
        }
    }

    fn hide(&self) {
        for (_, window) in self.windows() { let _ = window.hide(); }
    }

    fn destroy(&self) {
        for (_, window) in self.windows() { let _ = window.destroy(); }
    }

    fn set_bounds(&self, geometry: &arc_power_tauri::backend::advanced_overlay::PanelGeometry) {
        for (_, window) in self.windows() {
            let _ = window.set_position(tauri::LogicalPosition::new(geometry.x, geometry.y));
            let _ = window.set_size(tauri::LogicalSize::new(
                geometry.width.max(1.0), geometry.height.max(1.0)));
        }
    }

    fn emit_settings(&self, payload: &Value) {
        let args = arc_power_tauri::backend::wire::encode_json(&json!([payload]))
            .unwrap_or_else(|_| json!({"t":"array","v":[]}));
        for (label, _) in self.windows() {
            let _ = self.app.emit_to(label.as_str(), "arc-power:broker-event", json!({
                "channel": arc_power_tauri::backend::advanced_overlay::SETTINGS_CHANNEL,
                "args": args,
            }));
        }
    }
}

/// Arc Sleep policy inputs the native host can observe: the renderer's main
/// telemetry lane and the shared native FPS provider. Nothing here writes state.
struct NativeSleepEnvironment {
    telemetry: Arc<telemetry::TelemetryHub>,
    fps: Arc<arc_power_tauri::backend::fps_provider::FpsProviderHub>,
}

impl arc_power_tauri::backend::arc_sleep_system::SleepEnvironment for NativeSleepEnvironment {
    fn latest_sample(&self, device_id: u64) -> Option<Value> {
        self.telemetry.latest_for_device(device_id)
    }
    fn foreground_metrics(&self) -> Value { self.fps.foreground_metrics() }
}

/// Read-only host inputs for the native per-game session collector.
struct NativeSessionEnvironment {
    telemetry: Arc<telemetry::TelemetryHub>,
    fps: Arc<arc_power_tauri::backend::fps_provider::FpsProviderHub>,
    store: Arc<arc_power_tauri::backend::native_store::NativeStore>,
    guard: arc_power_tauri::backend::postprocess_sharpening::IdentityGuard,
    started: std::time::Instant,
    /// The 1 Hz collector asks for the catalog and the selected device every
    /// tick. Both live behind one revision-gated cache that the store writers
    /// invalidate, so a steady state does no file IO.
    session_cache: std::sync::Mutex<arc_power_tauri::backend::session_inputs::SessionInputsCache>,
}

impl NativeSessionEnvironment {
    fn load_catalog(&self) -> Result<Value, String> {
        let encoded = self.store.invoke("game-load-catalog", &json!({"t":"array","v":[]}))?;
        arc_power_tauri::backend::wire::decode(&encoded)?.into_json()
    }
    fn load_selected_device(&self) -> Option<u64> {
        self.store.settings_store().try_load_settings_sync()
            .or_else(|| self.store.settings_store().load_settings().ok())
            .and_then(|settings| settings.get("deviceId").and_then(Value::as_u64))
    }
}

impl arc_power_tauri::backend::game_session_hub::SessionEnvironment for NativeSessionEnvironment {
    fn foreground(&self) -> Result<arc_power_tauri::backend::postprocess_sharpening::ForegroundIdentity, String> {
        arc_power_tauri::backend::postprocess_sharpening::detect_foreground_identity(&self.guard)
    }
    fn foreground_fps(&self) -> Option<(u32, f64, Option<f64>)> {
        let metrics = self.fps.foreground_metrics();
        let pid = u32::try_from(metrics.get("pid")?.as_u64()?).ok()?;
        let fps = metrics.get("fps")?.as_f64().filter(|value| value.is_finite() && *value >= 0.0)?;
        let low1 = metrics.get("low1Pct").and_then(Value::as_f64).filter(|value| value.is_finite() && *value >= 0.0);
        Some((pid, fps, low1))
    }
    /// Read-only enumeration; the session tracker keeps a game alive while its
    /// process exists even when the player alt-tabs away.
    fn running_processes(&self) -> Vec<arc_power_tauri::backend::process_scan::ProcessSnapshot> {
        arc_power_tauri::backend::process_scan::snapshot()
    }
    fn sample(&self, device_id: u64) -> Option<Value> { self.telemetry.latest_for_device(device_id) }
    fn catalog(&self) -> Result<Value, String> {
        let Ok(mut cache) = self.session_cache.lock() else { return self.load_catalog(); };
        cache.catalog(
            arc_power_tauri::backend::session_inputs::global(),
            || self.load_catalog(),
        )
    }
    fn selected_device(&self) -> u64 {
        let Ok(mut cache) = self.session_cache.lock() else {
            return self.load_selected_device().unwrap_or(0);
        };
        cache.selected_device(
            arc_power_tauri::backend::session_inputs::global(),
            || self.load_selected_device(),
        )
    }
    fn monotonic_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
    fn wall_ms(&self) -> u64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)).unwrap_or(0)
    }
}

impl Broker {
    fn start(app: tauri::AppHandle) -> Result<Arc<Self>, String> {
        let data_root = PathBuf::from(std::env::var_os("APPDATA").ok_or("APPDATA is unavailable for native storage")?).join("ArcPower");
        let mock_mode = lifecycle::mock_selected(&std::env::args().skip(1).collect::<Vec<_>>(), std::env::var("RID_BACKEND").as_deref().ok());
        let mode = if mock_mode && std::env::var("RID_MOCK_STOCK_MODE").as_deref() != Ok("1") { "advanced" } else { "stock" };
        let build_kind = arc_power_tauri::backend::native_system::build_kind(mock_mode);
        let native_boot_apply_owner =
            !mock_mode && arc_power_tauri::backend::arc_sleep_system::host_elevated();
        // Every packaged run writes the witness, including the unelevated one
        // that performs no apply: silently leaving an older file in place is
        // what made the last field report unreadable.
        if let Some(owner) = boot_diagnostic_owner(build_kind, mock_mode, native_boot_apply_owner) {
            start_boot_diagnostic(data_root.clone(), build_kind.as_str(), owner);
        }
        let native_store = Arc::new(arc_power_tauri::backend::native_store::NativeStore::new(data_root, mode)?);
        // Unclean-shutdown evidence is read BEFORE this session overwrites the
        // marker: a leftover file means the previous host never reached the
        // end of `shutdown`. Mock sessions neither read nor write it.
        let unclean_previous_session = if mock_mode { false } else {
            arc_power_tauri::backend::session_open::previous_session_unclean(native_store.root())
        };
        let recording_status_pill = if mock_mode { None } else {
            let settings = native_store.settings_store().load_settings();
            if let Err(error) = &settings {
                eprintln!("[recording-pill] saved preference could not be loaded; starting disabled: {error}");
            }
            match recording_status_pill::RecordingStatusPill::new(app.clone(), recording_pill_enabled(settings)) {
                Ok(pill) => Some(Arc::new(pill)),
                Err(error) => {
                    eprintln!("[recording-pill] native owner unavailable; continuing without the indicator: {error}");
                    None
                }
            }
        };
        let mut random = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut random);
        let session: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        // Written atomically at broker start. A failure is reported but never
        // blocks startup: the marker is evidence, not a gate.
        if !mock_mode {
            if let Err(error) = arc_power_tauri::backend::session_open::open_session(native_store.root(), &session) {
                eprintln!("[session] the unclean-shutdown marker could not be written: {error}");
            }
        }
        if unclean_previous_session {
            eprintln!("[session] the previous exit did not complete; boot recovery will report what it found");
        }
        let contract: Value = serde_json::from_str(CONTRACT).map_err(|e| e.to_string())?;
        let ready = readiness::Readiness::new();
        let (host_events, event_receiver) = mpsc::sync_channel(256);
        // Brokerless in every build: packaged runs were already native-only,
        // and Dev/mock no longer spawn the compatibility service either. A
        // channel with no native arm fails closed in `Broker::request`
        // instead of waiting on a broker that never starts.
        let mut channels = contract_set(&contract, "invokeChannels");
        channels.extend(contract_set(&contract, "eventChannels"));
        ready.publish(readiness::Phase::Services, channels);
        let mut session_identity: Option<arc_power_tauri::backend::postprocess_sharpening::IdentityGuard> = None;
        if !mock_mode {
            let emit_app = app.clone();
            let emit: arc_power_tauri::backend::postprocess_sharpening::EmitHook = Arc::new(move |channel: &str, payload: Value| {
                let args = arc_power_tauri::backend::wire::encode_json(&json!([payload]))
                    .unwrap_or_else(|_| json!({"t":"array","v":[]}));
                let _ = emit_app.emit_to("main", "arc-power:broker-event", json!({"channel":channel,"args":args}));
            });
            let reload: arc_power_tauri::backend::postprocess_sharpening::ReloadHook =
                Arc::new(host_shell::request_reload);
            let rtss_store = native_store.clone();
            let rtss_compatibility: arc_power_tauri::backend::postprocess_sharpening::RtssCompatibilityHook =
                Arc::new(move || rtss_store.rtss_profile().ensure_sharpening_compatibility_ok());
            // Native-only: the host is the only process, so there is no
            // compatibility broker to exclude from the foreground identity.
            let identity = arc_power_tauri::backend::postprocess_sharpening::IdentityGuard {
                host_pid: std::process::id(),
                broker_pid: None,
                host_exe: std::env::current_exe().ok().map(|path| path.to_string_lossy().into_owned()),
                broker_exe: None,
            };
            session_identity = Some(identity.clone());
            arc_power_tauri::backend::postprocess_sharpening::set_runtime_hooks(emit, identity, reload, rtss_compatibility)
                .map_err(|error| format!("Native screen post-processing hooks unavailable: {error}"))?;
            let graphics_emit: arc_power_tauri::backend::graphics::EmitHook =
                Arc::new(role_event_sink(app.clone()));
            arc_power_tauri::backend::graphics::set_runtime_emit(graphics_emit)
                .map_err(|error| format!("Native graphics hooks unavailable: {error}"))?;
        }
        telemetry::set_igcl_telemetry_enabled(!mock_mode);
        let telemetry = Arc::new(telemetry::TelemetryHub::new(host_events.clone()));
        if !mock_mode { host_shell::start(host_events.clone()); }
        let recording = arc_power_tauri::backend::recording_hub::RecordingHub::new(app.clone(), host_events.clone(), native_store.clone(), !mock_mode);
        let fan_resume = {
            let notify_app = app.clone();
            arc_power_tauri::backend::fan_resume::FanResumeHub::new(native_store.clone(), Box::new(move || {
                let args = arc_power_tauri::backend::wire::encode_json(&json!([]))
                    .unwrap_or_else(|_| json!({"t":"array","v":[]}));
                let _ = notify_app.emit("arc-power:broker-event",
                    json!({"channel":arc_power_tauri::backend::fan_resume::status_channel(),"args":args}));
            }))
        };
        let device_selection = {
            let emit_app = app.clone();
            Arc::new(arc_power_tauri::backend::device_selection::DeviceSelectionHub::new(native_store.clone(),
                Box::new(role_event_sink(emit_app))))
        };
        let rtss_osd = Arc::new(arc_power_tauri::backend::rtss_osd::RtssOsdHub::new());
        let fps_provider = Arc::new(arc_power_tauri::backend::fps_provider::FpsProviderHub::new(rtss_osd.clone()));
        let game_sessions = match (mock_mode, session_identity) {
            (false, Some(guard)) => Some(Arc::new(arc_power_tauri::backend::game_session_hub::GameSessionHub::new(
                native_store.clone(),
                Arc::new(NativeSessionEnvironment {
                    telemetry: telemetry.clone(),
                    fps: fps_provider.clone(),
                    store: native_store.clone(),
                    guard,
                    started: std::time::Instant::now(),
                    session_cache: std::sync::Mutex::new(
                        arc_power_tauri::backend::session_inputs::SessionInputsCache::new()),
                }),
            )?)),
            _ => None,
        };
        // Boot-time TDR policy record. Read-only against HKLM: the only write
        // is the assessment state file under the app data root, which keeps a
        // later per-run verdict reboot-aware. Mock runs leave it alone.
        if !mock_mode {
            let tdr = arc_power_tauri::backend::tdr_policy::launch_snapshot(native_store.root());
            if let Some(code) = tdr.code {
                eprintln!("[tdr] {code}: {}", tdr.detail);
            }
        }
        // The recovery owner is built before the Broker (the runtime is a
        // field of that Broker) and attached once the Arc exists. Until then
        // every admission and write method fails closed; boot recovery is
        // admitted right after attachment and a revert can only run after a
        // finished run, which is long after attachment.
        let recovery = native_tuning_safety::NativeRecovery::new();
        let stability = if mock_mode { None } else {
            use arc_power_tauri::backend::stability_runtime::{
                NativeReportSink, StabilityRuntime, StabilityRuntimeDeps, SystemRunClock,
                ThreadSleeper, ThreadSpawner,
            };
            use arc_power_tauri::backend::stability_sysman::{SysmanHealthMonitor, SysmanLane};
            use arc_power_tauri::backend::stability_whea::{PowerShellWheaReader, WheaMonitor};
            use arc_power_tauri::backend::stability_workload::D3d11Workload;
            let reports = NativeReportSink::new(native_store.root().to_path_buf())
                .map_err(|error| format!("Native Stability test storage unavailable: {error}"))?;
            let emit_app = app.clone();
            let sample_telemetry = telemetry.clone();
            let sample_fps = fps_provider.clone();
            let ensure_telemetry = telemetry.clone();
            let telemetry_app = app.clone();
            let telemetry_store = native_store.clone();
            Some(Arc::new(StabilityRuntime::new(StabilityRuntimeDeps {
                resolve_target: Box::new(native_stability_resolve),
                sample_target: Box::new(move |target| native_stability_sample(target, &sample_telemetry, &sample_fps)),
                // Diagnostic only: the run log names the engine families the
                // stressed adapter actually used, so a copy-bound workload is
                // visible without a debugger. PDH carries the driver's
                // `engtype_*` label; D3DKMT supplies the raw node ordinals that
                // the utilization metric is built from.
                engine_detail: {
                    let engines = Arc::new(std::sync::Mutex::new(
                        arc_power_tauri::backend::pdh_gpu_engine::PdhGpuEngine::new()));
                    let nodes = Arc::new(std::sync::Mutex::new(
                        arc_power_tauri::backend::d3dkmt_util::D3dkmtGpuUtil::new()));
                    Box::new(move |target| {
                        let Some(luid) = arc_power_tauri::backend::pdh_gpu_engine::luid_from_target(target) else {
                            return Value::Null;
                        };
                        let engines = engines.lock().ok()
                            .and_then(|mut reader| reader.as_mut().map(|reader| reader.sample_engines(luid)))
                            .unwrap_or_default();
                        let nodes = nodes.lock().ok().and_then(|mut reader| reader.sample_nodes(luid)).unwrap_or_default();
                        json!({
                            "engines": engines.into_iter()
                                .map(|(name, value)| json!({"name":name,"utilPct":value})).collect::<Vec<_>>(),
                            "nodes": nodes.into_iter()
                                .map(|(id, value)| json!({"node":id,"utilPct":value})).collect::<Vec<_>>(),
                        })
                    })
                },
                settings_snapshot: Box::new(native_stability_settings),
                ensure_telemetry: Box::new(move |target| {
                    let device_id = target.get("id").and_then(Value::as_u64)
                        .ok_or("selected device has no telemetry id")?;
                    ensure_telemetry.ensure_for_device(device_id, &telemetry_app, &telemetry_store)
                }),
                workload: Some(Box::new(D3d11Workload::new())),
                whea: Some(Box::new(WheaMonitor::new(Box::new(PowerShellWheaReader::system())))),
                // Read-only: zesDeviceGetState / zesMemoryGetState only.
                sysman: Some(Box::new(SysmanHealthMonitor::new()) as Box<dyn SysmanLane>),
                // Read-only TDR verdict, assessed once per run start. The launch
                // snapshot above already recorded this boot's policy; this source
                // reuses that record and never writes HKLM.
                tdr_policy: Some(Box::new(arc_power_tauri::backend::tdr_policy::TdrPolicy::system(
                    native_store.root()))),
                tuning: Some(Box::new(recovery.clone())),
                reports: Box::new(reports),
                emit: Box::new(move |status| {
                    let _ = emit_app.emit_to(stability_status_target(), "arc-power:broker-event",
                        stability_status_event(status));
                }),
                clock: Box::new(SystemRunClock),
                sleeper: Box::new(ThreadSleeper),
                spawner: Box::new(ThreadSpawner),
            })))
        };
        let arc_sleep = if native_boot_apply_owner {
            // Elevated non-mock Tauri runs own Arc Sleep natively. Electron's
            // controller stays stopped (single-owner rule).
            let controller = arc_power_tauri::backend::arc_sleep_system::system_controller(
                native_store.clone(),
                Arc::new(NativeSleepEnvironment { telemetry: telemetry.clone(), fps: fps_provider.clone() }),
            );
            match arc_power_tauri::backend::arc_sleep_system::install(controller.clone()) {
                Ok(()) => Some(controller),
                Err(error) => { eprintln!("[arc-sleep] {error}"); None }
            }
        } else { None };
        let advanced_overlay = {
            use arc_power_tauri::backend::advanced_overlay;
            let panel_app = app.clone();
            let display_app = app.clone();
            let settings_store = native_store.clone();
            let store_root = native_store.root().to_path_buf();
            let loader: advanced_overlay::LoadSettings = Box::new(move || {
                advanced_overlay::load_settings_snapshot(&settings_store)
            });
            let hotkey = advanced_overlay_hotkey_callback(mock_mode);
            let display: advanced_overlay::PrimaryDisplay =
                Box::new(move || crate::overlay_monitors::advanced_display_bounds(&display_app));
            Some(Arc::new(advanced_overlay::AdvancedOverlayHub::new(
                loader, hotkey, display,
                Box::new(NativeAdvancedOverlayWindows { app: panel_app, mock_mode, store_root }))))
        };
        let broker = Arc::new(Self {
            session, writer: Mutex::new(None),
            child: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            ready,
            permitted: contract_set(&contract, "invokeChannels"), events: contract_set(&contract, "eventChannels"),
            role_channels: contract["roleChannels"].as_object().map(|map| map.iter().map(|(role, channels)| {
                (role.clone(), channels.as_array().expect("generated role channels").iter().map(|channel| channel.as_str().unwrap().to_owned()).collect())
            }).collect()).unwrap_or_default(),
            role_events: contract["roleEvents"].as_object().map(|map| map.iter().map(|(role, channels)| {
                (role.clone(), channels.as_array().expect("generated role events").iter().map(|channel| channel.as_str().unwrap().to_owned()).collect())
            }).collect()).unwrap_or_default(),
            closing: std::sync::atomic::AtomicBool::new(false),
            allow_exit: std::sync::atomic::AtomicBool::new(false),
            failed: std::sync::atomic::AtomicBool::new(false),
            failure_close_requested: std::sync::atomic::AtomicBool::new(false),
            maintenance_pending: std::sync::atomic::AtomicBool::new(false),
            maintenance_boot_ready: std::sync::atomic::AtomicBool::new(true),
            maintenance_native_boot_ready: std::sync::atomic::AtomicBool::new(false),
            startup_reconcile_ready: std::sync::atomic::AtomicBool::new(mock_mode),
            weak_self: std::sync::OnceLock::new(),
            active_invocations: std::sync::atomic::AtomicUsize::new(0),
            host_events,
            tray_available: std::sync::atomic::AtomicBool::new(false),
            overlay_measured_devices: std::sync::atomic::AtomicUsize::new(0),
            telemetry,
            stability,
            recovery: recovery.clone(),
            recording,
            recording_status_pill,
            fan_resume,
            device_selection,
            rtss_osd,
            fps_provider,
            game_sessions,
            advanced_overlay,
            arc_sleep,
            native_store,
            apply_transactions: arc_power_tauri::backend::apply_transaction::process_lifetime(),
            startup_update: Arc::new(startup_update::StartupUpdateCoordinator::new()),
            startup_configuration_ready: std::sync::atomic::AtomicBool::new(false),
            startup_handoff_done: std::sync::atomic::AtomicBool::new(false),
            startup_handoff_lock: Mutex::new(()),
            startup_main_reveal_expected: std::sync::atomic::AtomicBool::new(false),
            startup_splash_expected: std::sync::atomic::AtomicBool::new(false),
            startup_splash_lifecycle: std::sync::atomic::AtomicU8::new(SPLASH_PENDING),
            startup_splash_timeout_elapsed: std::sync::atomic::AtomicBool::new(false),
            startup_main_ready: std::sync::atomic::AtomicBool::new(false),
            tuning_admissions: arc_power_tauri::backend::stability_runtime::process_tuning_admissions().clone(),
            build_kind, mock_mode, native_boot_apply_owner, unclean_previous_session,
        });
        let _ = broker.weak_self.set(Arc::downgrade(&broker));
        recovery.attach(broker.clone());
        if let Some(controller) = broker.arc_sleep.as_ref() {
            controller.start();
        }
        if !mock_mode {
            // Native driver downloads push progress directly to WebView2 and
            // quit the whole app after a successful installer handoff.
            let emit_app = app.clone();
            let emit = Arc::new(move |channel: &str, payload: Value| {
                let args = arc_power_tauri::backend::wire::encode_json(&json!([payload]))
                    .unwrap_or_else(|_| json!({"t":"array","v":[]}));
                let _ = emit_app.emit("arc-power:broker-event", json!({"channel":channel,"args":args}));
            });
            let quit_broker = broker.clone();
            let quit_app = app.clone();
            let quit = Arc::new(move || {
                let broker = quit_broker.clone();
                let app = quit_app.clone();
                std::thread::spawn(move || {
                    exit_log_write("driver-install-quit", 0);
                    broker.shutdown();
                    broker.allow_exit.store(true, std::sync::atomic::Ordering::SeqCst);
                    app.exit(0);
                });
            });
            arc_power_tauri::backend::intel_driver_download::set_runtime_hooks(emit, quit)
                .map_err(|error| format!("Native driver download hooks unavailable: {error}"))?;
        }
        let event_broker = Arc::downgrade(&broker);
        if !mock_mode {
            let store = broker.native_store.clone();
            let kind = broker.build_kind;
            let reconcile_broker = broker.clone();
            std::thread::spawn(move || {
                // Retire the Electron-era boot-apply task before the reconcile
                // reads the shared registration. A failure is reported once and
                // remembered as a hint; it must never block startup or delay
                // readiness.
                if arc_power_tauri::backend::startup::legacy_retirement_required(kind, mock_mode) {
                    let outcome = arc_power_tauri::backend::startup::retire_legacy_registrations();
                    arc_power_tauri::backend::startup::note_legacy_retirement(&outcome);
                    if let Err(error) = outcome {
                        eprintln!("[startup] legacy start-up registration could not be removed: {error}");
                    }
                }
                match arc_power_tauri::backend::startup::reconcile(&store, kind) {
                    Ok(outcome) => arc_power_tauri::backend::startup::note_registration_repossessed(&outcome),
                    Err(error) => eprintln!("[startup] saved startup intent could not be restored: {error}"),
                }
                // Maintenance waits for this one-shot startup repair before it
                // takes the registration snapshot or disables startup state.
                reconcile_broker.startup_reconcile_ready.store(true, std::sync::atomic::Ordering::SeqCst);
            });
        }
        // The early splash manifest/window operations can arrive immediately
        // after pipe connection, before setup regains control.
        if broker.native_boot_apply_owner {
            // Publish the report slot before the managed command state makes
            // bridge_invoke reachable from the main renderer.
            set_boot_apply_report(arc_power_tauri::backend::host_apply::BootApplyReport::new(
                arc_power_tauri::backend::host_apply::BootApplyStatus::Starting, false, "Native boot apply is starting"));
        }
        // ONE admission decision, taken BEFORE the managed state exposes IPC:
        // boot recovery and the Stability active slot share a single gate, so a
        // Stability start can no longer slip into a run while boot recovery is
        // reading or resetting the tuning. Admitted unconditionally (not only
        // when a journal is pending): a no-journal reconcile is one small read,
        // and nothing else can hold this gate this early.
        let boot_session = admit_recovery(&broker,
            arc_power_tauri::backend::stability_runtime::RecoveryOwner::BootRecovery).ok();
        app.manage(broker.clone());
        if broker.native_boot_apply_owner {
            // Native boot apply runs after the broker is connected. The
            // compatibility service was told to skip its own window-path apply.
            let boot_broker = broker.clone();
            let boot_app = app.clone();
            std::thread::spawn(move || {
                // The admitted session is MOVED into the recovery worker, so the
                // gate cannot be released before the action's decision is
                // durable. A pending Auto-OC journal means a live sweep may have
                // left an unverified offset on the GPU. Restore the pre-sweep
                // tuple before anything else; a failed restore keeps the journal
                // and the boot gate below.
                let authority = journal_authority(&boot_session);
                // Capture the record ONCE, before recovery consumes it: the
                // terminal report names what was found even after the store is
                // cleared. No pending record reports `none` and writes nothing.
                let inspected = arc_power_tauri::backend::auto_oc_journal::inspect_pending(
                    boot_broker.native_store.auto_oc_journal());
                let recovery_kind = boot_recovery_kind(&inspected);
                let recovery_target = boot_recovery_target(&inspected);
                // Decide on the COMBINED journal + retest + takeover evidence
                // under the boot admission BEFORE either recovery writes or
                // clears anything. A retest record that conflicts with a
                // pending journal is preserved and nothing is touched.
                let recovery = match native_checkpoint::reconcile_boot_retest(&boot_broker, boot_session.is_some()) {
                    Ok(native_checkpoint::BootRetestOutcome::Blocked(block)) => {
                        eprintln!("[retest] boot reconciliation is blocked: {}", block.as_str());
                        set_boot_apply_failure(
                            arc_power_tauri::backend::host_apply::BootApplyStatus::PreflightBlocked,
                            "Recovered-settings retest recovery is required; no recovery or profile apply ran.",
                        );
                        // Keep the boot gate: tuning stays blocked until the
                        // conflicting records are reconciled.
                        std::mem::forget(boot_session);
                        "blocked: retest recovery required".to_owned()
                    }
                    Err(error) => {
                        eprintln!("[retest] boot reconciliation failed: {error}");
                        set_boot_apply_failure(
                            arc_power_tauri::backend::host_apply::BootApplyStatus::PreflightBlocked,
                            "Recovered-settings retest recovery could not be verified; no recovery or profile apply ran.",
                        );
                        std::mem::forget(boot_session);
                        "blocked: retest recovery unverified".to_owned()
                    }
                    Ok(_) => {
                        // The recovery worker owns the session: a timeout keeps
                        // the gate until it finishes, and a still-pending journal
                        // keeps the boot apply blocked below. Only a durable
                        // decision gets here.
                        let recovery = recover_auto_oc_journal_bounded(&boot_broker, authority, boot_session);
                        eprintln!("[auto-oc] journal recovery at boot: {recovery}");
                        let journal_pending = boot_broker.native_store.auto_oc_journal().pending();
                        if journal_pending {
                            eprintln!("[auto-oc] pending sweep journal; skipping the boot profile apply");
                            set_boot_apply_failure(
                                arc_power_tauri::backend::host_apply::BootApplyStatus::PreflightBlocked,
                                "An Auto-OC sweep journal is pending; the saved profile was not applied.",
                            );
                        } else {
                            host_boot_apply(&boot_broker, &boot_app);
                        }
                        recovery
                    }
                };
                // Attach the recovery evidence to whatever terminal report the
                // boot path published. With no pending record this is `none`:
                // nothing was written and the saved tuning was left as-is.
                if boot_apply_report_store().snapshot().is_some_and(|report| report.is_terminal()) {
                    update_boot_apply_report(|report| {
                        report.recovery = Some(boot_recovery_evidence(
                            recovery_kind, recovery_target, &recovery,
                            boot_broker.unclean_previous_session));
                    });
                }
                if let Err(error) = arc_power_tauri::backend::services::restore_arc_sync_ranges(&boot_broker.native_store) {
                    eprintln!("[display] saved Arc Sync ranges could not be restored: {error}");
                }
                boot_broker.maintenance_native_boot_ready.store(true, std::sync::atomic::Ordering::SeqCst);
            });
        } else {
            // This branch runs no native boot profile apply, but it must not
            // skip an unresolved retest record: reconcile under the held boot
            // gate and keep the gate when the record is blocked or unverified.
            let boot_broker = broker.clone();
            std::thread::spawn(move || {
                let held = boot_session.is_some();
                match native_checkpoint::reconcile_boot_retest(&boot_broker, held) {
                    Ok(native_checkpoint::BootRetestOutcome::Blocked(block)) => {
                        eprintln!("[retest] boot reconciliation is blocked: {}", block.as_str());
                        std::mem::forget(boot_session);
                    }
                    Err(error) => {
                        eprintln!("[retest] boot reconciliation failed: {error}");
                        std::mem::forget(boot_session);
                    }
                    _ => drop(boot_session),
                }
                boot_broker.maintenance_native_boot_ready.store(true, std::sync::atomic::Ordering::SeqCst);
            });
        }
        if broker.recording_status_pill.is_some() {
            // The compatibility broker waits for this ownership signal before
            // it suppresses its Electron-style status-pill lifecycle.
            broker.host_event("recording-status-pill-owner-ready", json!({}));
        } else if !broker.mock_mode {
            broker.host_event("recording-status-pill-owner-unavailable", json!({}));
        }
        let mut last_recording_snapshot_reconcile: Option<Instant> = None;
        let mut native_previous_recording: Option<Value> = None;
        let tray_app = app.clone();
        std::thread::spawn(move || loop {
            let event = match event_receiver.recv_timeout(Duration::from_millis(250)) {
                Ok(event) => Some(event),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            let Some(broker) = event_broker.upgrade() else { break; };
            // One cadence driver for Arc Sleep: every host-loop wake offers a
            // tick, and the controller itself is a no-op until its slot is due.
            if let Some(controller) = broker.arc_sleep.as_ref() { controller.tick(); }
            if let Some(sessions) = broker.game_sessions.as_ref() { sessions.tick(); }
            if let Some(pill) = broker.recording_status_pill.as_ref() {
                // The host queue also carries high-rate telemetry. Reconcile
                // snapshots at most once per cadence even if that queue stays
                // busy, and do so without emitting a second recording event.
                let now = Instant::now();
                let snapshot_due = recording_snapshot_due(last_recording_snapshot_reconcile, now);
                if snapshot_due {
                    last_recording_snapshot_reconcile = Some(now);
                    publish_recording_pill_snapshot(&RECORDING_PILL_PUBLISH_LOCK,
                        || broker.native_store.settings_store().try_load_settings_sync(),
                        |settings| pill.set_enabled(recording_pill_enabled_value(&settings)));
                    if let Some(recording) = broker.recording.try_latest_state() {
                        pill.set_recording_state(recording);
                    }
                }
            }
            let Some((target, event, payload)) = event else { continue; };
            if event == "recording-state" {
                let _ = tray::set_recording_state(&payload);
                if let Some(pill) = broker.recording_status_pill.as_ref() {
                    // A bounded host event queue may contain an older state
                    // than the engine's current snapshot. Prefer the fresh
                    // nonblocking snapshot and use the event only on contention.
                    let recording = prefer_latest_recording_state(
                        broker.recording.try_latest_state(), payload.clone());
                    pill.set_recording_state(recording);
                }
            }
            if !broker.mock_mode && arc_power_tauri::backend::arc_sleep_system::host_elevated()
                && event == "recording-state" {
                let (was_video, was_replay) = native_previous_recording.as_ref()
                    .map(|state| recording_active_modes(state)).unwrap_or((false, false));
                let (is_video, is_replay) = recording_active_modes(&payload);
                for (mode, was, is) in [("video", was_video, is_video), ("replay", was_replay, is_replay)] {
                    if was == is { continue; }
                    let replay = mode == "replay";
                    let failed = was && !is && payload["error"].as_str()
                        .is_some_and(|message| !message.trim().is_empty());
                    let title = if failed {
                        if replay { "Instant Replay failed" } else { "Recording failed" }
                    } else if is {
                        if replay { "Instant Replay started" } else { "Recording started" }
                    } else if replay { "Instant Replay stopped" } else { "Recording stopped" };
                    let message = if failed {
                        payload["error"].as_str().unwrap_or("The recording stopped unexpectedly.")
                    } else if is {
                        if replay { "Recent gameplay is now being kept for Instant Replay." } else { "Video capture is now active." }
                    } else if replay { "Instant Replay is no longer active." } else { "Video capture has finished." };
                    native_recording_toast(&tray_app, &broker, json!({
                        "variant": if failed { "error" } else { "success" },
                        "title": title,
                        "message": message,
                    }));
                }
                native_previous_recording = Some(payload.clone());
            }
            if !broker.mock_mode && arc_power_tauri::backend::arc_sleep_system::host_elevated()
                && event == "recording-action-result" {
                let action = payload["action"].as_str().unwrap_or("");
                let ok = payload["ok"].as_bool() == Some(true);
                if action == "screenshot" {
                    native_recording_toast(&tray_app, &broker, json!({
                        "variant": if ok { "success" } else { "error" },
                        "title": if ok { "Screenshot saved" } else { "Screenshot failed" },
                        "message": if ok {
                            payload["outputPath"].as_str().unwrap_or("The screenshot was saved to your capture folder.")
                        } else {
                            payload["error"].as_str().unwrap_or("The recording action failed.")
                        },
                        "always": true,
                    }));
                } else if action == "saveClip" {
                    native_recording_toast(&tray_app, &broker, json!({
                        "variant": if ok { "success" } else { "error" },
                        "title": if ok { "Instant Replay saved" } else { "Save Instant Replay failed" },
                        "message": if ok {
                            "The latest moments were added to the clip library."
                        } else {
                            payload["error"].as_str().unwrap_or("The recording action failed.")
                        },
                    }));
                } else if !ok {
                    let mode = payload["requestedMode"].as_str()
                        .or_else(|| payload["preActionMode"].as_str());
                    let replay = mode == Some("replay");
                    let title = match (action, replay) {
                        ("start", true) => "Instant Replay failed",
                        ("start", false) => "Recording failed",
                        ("stop", true) => "Stop Instant Replay failed",
                        ("stop", false) => "Stop Recording failed",
                        _ => "Recording action failed",
                    };
                    native_recording_toast(&tray_app, &broker, json!({
                        "variant": "error",
                        "title": title,
                        "message": payload["error"].as_str().unwrap_or("The recording action failed."),
                    }));
                }
            }
            if !broker.mock_mode && event == "power" {
                broker.fan_resume.on_power(&payload);
                if let Some(controller) = broker.arc_sleep.as_ref() {
                    match payload["state"].as_str() {
                        // Hand the pre-run cap back before the machine sleeps and
                        // re-acquire after resume. A non-clean stop keeps the
                        // recovery journal, so report it instead of losing it.
                        Some("suspend") => {
                            if let Some(sessions) = broker.game_sessions.as_ref() { sessions.suspend(); }
                            match controller.stop() {
                                arc_power_tauri::backend::arc_sleep_controller::StopOutcome::Clean => {}
                                outcome => eprintln!("[arc-sleep] suspend left recovery pending: {outcome:?}"),
                            }
                        }
                        Some("resume") => { controller.start(); }
                        _ => {}
                    }
                }
                continue;
            }
            if !broker.mock_mode && event == "telemetry-sample" {
                broker.rtss_osd.publish(&payload);
                continue;
            }
            if !broker.mock_mode && event == "shortcut" && payload["action"].as_str() == Some("overlay") {
                // Native-only runs have no Electron service to show the HUD
                // window. Own the overlay WebView here as well as the RTSS OSD.
                if arc_power_tauri::backend::rtss_osd::RtssOsdHub::handles_overlay(&broker.native_store) {
                    let _ = broker.rtss_osd.toggle();
                } else {
                    native_overlay_toggle(&tray_app, &broker);
                }
                continue;
            }
            if !broker.mock_mode && event == "shortcut" && payload["action"].as_str() == Some("advanced-overlay") {
                if let Some(service) = broker.advanced_overlay.as_ref() {
                    if let Err(error) = service.toggle_from_shortcut() {
                        eprintln!("[advanced-overlay] shortcut toggle failed: {error}");
                    }
                }
                continue;
            }
            if !broker.mock_mode && event == "shortcut" && payload["action"].as_str() == Some("postprocess-scale") {
                arc_power_tauri::backend::postprocess_sharpening::toggle_scale_from_hotkey_shared(
                    broker.native_store.root());
                continue;
            }
            if !broker.mock_mode && event == "tray-action" {
                match payload["action"].as_str() {
                    Some("apply-profile") => { if host_tray_apply(&broker, &tray_app) { continue; } }
                    Some("apply-profile-id") => {
                        if let Some(id) = payload["profileId"].as_str().filter(|id| !id.is_empty()) {
                            if dispatch_tray_profile_apply(
                                id,
                                |profile_id| host_tray_apply_profile_id(&broker, &tray_app, profile_id),
                                || { let _ = tray::rebuild(&tray_app, &broker.native_store); },
                            ) { continue; }
                        }
                    }
                    Some("record-toggle") => { tray_toggle_recording(&broker, "video"); continue; }
                    Some("replay-toggle") => { tray_toggle_recording(&broker, "replay"); continue; }
                    Some("overlay-toggle") => {
                        if arc_power_tauri::backend::rtss_osd::RtssOsdHub::handles_overlay(&broker.native_store) {
                            let _ = broker.rtss_osd.toggle();
                        } else {
                            native_overlay_toggle(&tray_app, &broker);
                        }
                        continue;
                    }
                    _ => {}
                }
            }
            // Packaged native-only runs consume host events locally (tray,
            // pill, telemetry, native toasts); there is no broker pipe to
            // forward them to. Forwarding here would fail startup.
            if recovered_lock(&broker.writer).is_none() { continue; }
            if let Err(error) = broker.send(json!({"kind":"host-event","target":target,"event":event,"payload":payload})) {
                broker.fail(&error);
                break;
            }
        });
        if !mock_mode {
            // Settings saves update the shared native store; observe it so
            // panel changes from either native or delegated settings patches
            // reach the open Advanced Overlay within a couple of seconds.
            let polling = Arc::downgrade(&broker);
            let _ = std::thread::Builder::new().name("arc-advanced-overlay-poll".into()).spawn(move || loop {
                std::thread::sleep(Duration::from_secs(2));
                let Some(broker) = polling.upgrade() else { break; };
                if broker.closing.load(std::sync::atomic::Ordering::SeqCst) { break; }
                if let Some(service) = broker.advanced_overlay.as_ref() { service.poll(); }
            });
        }
        Ok(broker)
    }

    fn fail(&self, message: &str) {
        self.failed.store(true, std::sync::atomic::Ordering::SeqCst);
        self.apply_transactions.close_unknown();
        self.ready.fail(message);
        for (_, sender) in recovered_lock(&self.pending).drain() { let _ = sender.send(Err(message.into())); }
    }

    fn wait_channel_ready(&self, channel: &str) -> Result<(), String> {
        self.ready.wait_channel(channel, Duration::from_secs(120))
    }

    fn send(&self, mut message: Value) -> Result<(), String> {
        message["v"] = json!(1);
        message["session"] = json!(self.session);
        let mut bytes = protocol::PREFIX.as_bytes().to_vec();
        bytes.extend(serde_json::to_vec(&message).map_err(|e| e.to_string())?);
        if bytes.len() > protocol::MAX_FRAME { return Err("Broker request exceeds size limit".into()); }
        bytes.push(b'\n');
        let mut guard = recovered_lock(&self.writer);
        let writer = guard.as_mut().ok_or("Compatibility service is unavailable in native-only builds")?;
        writer.stdin.write_all(&bytes).and_then(|_| writer.stdin.flush()).map_err(|e| e.to_string())
    }

    fn request(&self, mut message: Value) -> Reply {
        let failed_channel = message["channel"].as_str().unwrap_or("unknown").to_owned();
        if recovered_lock(&self.writer).is_none() {
            eprintln!("[native-only] unexpected broker request: {failed_channel}");
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        let id;
        {
            // Allocate IDs and write under one lock: the broker rejects replay
            // and out-of-order request IDs across invoke and media requests.
            let mut guard = recovered_lock(&self.writer);
            let writer = guard.as_mut().ok_or_else(|| {
                format!("Compatibility service is unavailable in native-only builds (channel: {failed_channel})")
            })?;
            id = writer.next_id;
            writer.next_id += 1;
            message["v"] = json!(1); message["session"] = json!(self.session); message["id"] = json!(id);
            let mut bytes = protocol::PREFIX.as_bytes().to_vec();
            bytes.extend(serde_json::to_vec(&message).map_err(|e| e.to_string())?);
            if bytes.len() > protocol::MAX_FRAME { return Err("Broker request exceeds size limit".into()); }
            bytes.push(b'\n');
            {
                let mut pending = recovered_lock(&self.pending);
                if pending.len() >= 128 { return Err("Too many pending broker requests".into()); }
                pending.insert(id, sender);
            }
            if let Err(error) = writer.stdin.write_all(&bytes).and_then(|_| writer.stdin.flush()) {
                recovered_lock(&self.pending).remove(&id);
                return Err(error.to_string());
            }
        }
        let result = receiver.recv_timeout(Duration::from_secs(180)).map_err(|_| "Broker request timed out; operation was not retried".to_owned());
        recovered_lock(&self.pending).remove(&id);
        result?
    }

    fn host_event(&self, event: &str, payload: Value) {
        self.host_event_to("main", event, payload);
    }

    fn host_event_to(&self, target: &str, event: &str, payload: Value) {
        let _ = self.try_host_event_to(target, event, payload);
    }

    fn try_host_event_to(&self, target: &str, event: &str, payload: Value) -> bool {
        // Native/WebView callbacks must never wait for pipe I/O.
        match self.host_events.try_send((target.to_owned(), event.to_owned(), payload)) {
            Ok(()) => true,
            Err(_) => {
                self.failed.store(true, std::sync::atomic::Ordering::SeqCst);
                eprintln!("Compatibility host event queue unavailable; closing will drain the backend.");
                false
            }
        }
    }

    fn close_failed(self: &Arc<Self>, app: tauri::AppHandle) {
        if self.failure_close_requested.swap(true, std::sync::atomic::Ordering::SeqCst) { return; }
        let broker = self.clone();
        std::thread::spawn(move || {
            // Even after a transport/frontend failure, a live service owns GPU
            // cleanup. Request its existing drain before the bounded fallback.
            // Attributable first: the artifact must show the exit line before
            // the broker is killed.
            exit_log_write("close-failed", 0);
            // A close after a transport failure can still leave a live sweep
            // tuple behind; restore it before the process goes away. The
            // restore is admitted like every other recovery write.
            let session = admit_recovery(&broker,
                arc_power_tauri::backend::stability_runtime::RecoveryOwner::ShutdownRecovery).ok();
            let authority = journal_authority(&session);
            recover_auto_oc_journal_bounded(&broker, authority, session);
            broker.shutdown();
            broker.allow_exit.store(true, std::sync::atomic::Ordering::SeqCst);
            app.exit(0);
        });
    }

    fn shutdown(&self) {
        if self.closing.swap(true, std::sync::atomic::Ordering::SeqCst) { return; }
        self.apply_transactions.close_unknown();
        if let Some(pill) = self.recording_status_pill.as_ref() { pill.destroy(); }
        if let Some(overlay) = self.advanced_overlay.as_ref() { overlay.shutdown(); }
        if let Some(arc_sleep) = self.arc_sleep.as_ref() {
            // A non-clean stop keeps the recovery journal for the next start; log
            // it so a cap left behind is attributable instead of silent.
            use arc_power_tauri::backend::arc_sleep_controller::StopOutcome;
            match arc_sleep.stop() {
                StopOutcome::Clean => {}
                StopOutcome::ExternalChange => eprintln!(
                    "[arc-sleep] the FPS cap changed outside Arc Power during shutdown; recovery kept"
                ),
                StopOutcome::CleanupPending { status, message } => eprintln!(
                    "[arc-sleep] shutdown left recovery pending ({status}): {message}"
                ),
            }
        }
        if let Some(sessions) = self.game_sessions.as_ref() { sessions.finish(); }
        if let Some(stability) = self.stability.as_ref() { stability.shutdown(); }
        // The sweep is stopped; put the pre-sweep tuple back before the host
        // exits, so a crash-recovery journal does not outlive the process. A
        // refused admission means a run or another recovery still owns the GPU:
        // the journal is kept for the next boot instead of raced.
        if let Some(strong) = self.weak_self.get().and_then(|weak| weak.upgrade()) {
            let session = admit_recovery(&strong,
                arc_power_tauri::backend::stability_runtime::RecoveryOwner::ShutdownRecovery).ok();
            let authority = journal_authority(&session);
            recover_auto_oc_journal_bounded(&strong, authority, session);
        }
        // Bounded: a wedged write is detached, never waited out before exit.
        if !native_apply_shutdown(Duration::from_secs(3)) {
            append_diagnostic("auto-oc.log", &format!(
                "{} pid={} event=apply-worker-detached reason=shutdown",
                wall_clock_ms(), std::process::id(),
            ));
        }
        // Only now is the exit provably clean: journal recovery has run and the
        // apply worker has drained (or been reported detached). Removing the
        // marker before recovery would hide a still-pending manual lease from
        // the next boot.
        if !self.mock_mode {
            if let Err(error) = arc_power_tauri::backend::session_open::close_session(self.native_store.root()) {
                eprintln!("[session] the unclean-shutdown marker could not be removed: {error}");
            }
        }
        self.fps_provider.shutdown();
        self.rtss_osd.clear();
        // Monitoring log-to-file keeps up to one flush interval of samples in
        // memory; land them before the host exits.
        arc_power_tauri::backend::monitor_log::flush_now();
        arc_power_tauri::backend::postprocess_sharpening::shutdown_shared();
        self.recording.shutdown();
        let _ = self.send(json!({"kind":"shutdown"}));
        let mut guard = recovered_lock(&self.child);
        let Some(child) = guard.as_mut() else { return; };
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) { return; }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill(); let _ = child.wait();
    }
}

fn authorize(window: &tauri::WebviewWindow) -> Result<(), String> {
    if !roles::trusted_url(window.label(), &window.url().map_err(|e| e.to_string())?) {
        return Err("Command is restricted to its fixed local role document".into());
    }
    Ok(())
}

fn wire_field<'a>(value: &'a arc_power_tauri::backend::wire::WireValue, key: &str) -> Option<&'a arc_power_tauri::backend::wire::WireValue> {
    match value {
        arc_power_tauri::backend::wire::WireValue::Object(entries) => entries.iter().find_map(|(name, child)| (name == key).then_some(child)),
        _ => None,
    }
}

fn wire_text(value: &arc_power_tauri::backend::wire::WireValue) -> Option<&str> {
    match value { arc_power_tauri::backend::wire::WireValue::String(value) => Some(value), _ => None }
}

fn wire_uint(value: &arc_power_tauri::backend::wire::WireValue) -> Option<u64> {
    match value { arc_power_tauri::backend::wire::WireValue::Number(value) => value.as_u64(), _ => None }
}

fn wire_finite(value: &arc_power_tauri::backend::wire::WireValue) -> Option<f64> {
    match value { arc_power_tauri::backend::wire::WireValue::Number(value) => value.as_f64().filter(|number| number.is_finite()), _ => None }
}

fn wire_plain_json(value: &arc_power_tauri::backend::wire::WireValue) -> Result<Value, String> {
    match value {
        arc_power_tauri::backend::wire::WireValue::Object(entries) => {
            let mut object = serde_json::Map::new();
            for (key, child) in entries {
                if matches!(child, arc_power_tauri::backend::wire::WireValue::Undefined) { continue; }
                object.insert(key.clone(), wire_plain_json(child)?);
            }
            Ok(Value::Object(object))
        }
        arc_power_tauri::backend::wire::WireValue::Array(values) => values.iter()
            .map(wire_plain_json).collect::<Result<Vec<_>, _>>().map(Value::Array),
        _ => value.clone().into_json(),
    }
}

struct NativeLeaseEntry {
    request_id: String,
    token: String,
    sequence: u64,
    epoch: String,
    target: Value,
    ranges: Value,
    requested: Value,
    generation: u64,
    ceiling: Option<f64>,
    device_key: String,
}
static NATIVE_LEASES: std::sync::LazyLock<Mutex<HashMap<String, NativeLeaseEntry>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

fn random_hex(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buffer);
    buffer.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn native_transaction_request(broker: &Broker, method: &str, args: Value) -> Result<Value, String> {
    let encoded = arc_power_tauri::backend::wire::encode_json(&args)?;
    let reply = broker.apply_transactions.handle_native_store_request(method, &encoded)?;
    arc_power_tauri::backend::wire::decode(&reply)?.into_json()
}

fn native_temperature_lease_target(physical_target: &Value, device_id: u64, device_key: &str) -> Value {
    let mut target = physical_target.clone();
    if !target.is_object() { target = json!({}); }
    target["id"] = json!(device_id);
    target["electronOrdinal"] = json!(device_id);
    target["deviceKey"] = json!(device_key);
    target
}

fn native_temperature_lease_begin_snapshot(
    epoch: &str,
    sequence: u64,
    generation: u64,
    target: Value,
    range: Value,
    requested: Value,
    ceiling: Option<f64>,
    units: Value,
    caps: &Value,
) -> Value {
    json!({
        "type": "temperature-refusal-cache:begin",
        "schemaVersion": 1,
        "epoch": epoch,
        "transactionSequence": sequence,
        "cacheGeneration": generation,
        "target": target,
        "ranges": {"tempLimitC": range},
        "requestedSettings": requested,
        "cache": {
            "status": "available",
            "ceilings": {"tempLimitC": ceiling},
            "units": {"tempLimitC": units},
        },
        "ocMode": caps.get("ocMode").cloned().unwrap_or(Value::Null),
        "extendedControls": caps.get("extendedControls").cloned().unwrap_or(json!({})),
    })
}

fn native_temperature_lease_finish_reply(
    lease_id: &str,
    begin: &Value,
    generation: u64,
    ceiling: Option<f64>,
    publication: &str,
    attempted: Option<f64>,
    result: Value,
) -> Value {
    let attempted_settings = attempted.map(|value| json!({"tempLimitC":value})).unwrap_or_else(|| json!({}));
    let finish = json!({
        "type":"temperature-refusal-cache:finish",
        "schemaVersion":1,
        "epoch":begin["epoch"],
        "transactionSequence":begin["transactionSequence"],
        "cacheGeneration":generation,
        "target":begin["target"],
        "publication":publication,
        "attemptedSettings":attempted_settings,
        "ranges":begin["ranges"],
        "perControl":result.get("perControl").cloned().unwrap_or(json!({})),
        "cache":{"status":"available","ceilings":{"tempLimitC":ceiling}},
    });
    json!({"leaseId":lease_id,"result":result,"snapshot":finish})
}

fn activate_native_temperature_transaction(
    request_id: &str,
    token: &str,
    activate: impl FnOnce(&str, &str) -> Result<(), String>,
    cancel: impl FnOnce(&str) -> Result<(), String>,
) -> Result<(), String> {
    if let Err(error) = activate(request_id, token) {
        if let Err(cancel_error) = cancel(request_id) {
            return Err(format!("{error}; transaction cancellation also failed: {cancel_error}"));
        }
        return Err(error);
    }
    Ok(())
}

fn native_temperature_cancel_ack(
    request_id: &str,
    lease_id: Option<&str>,
    cancel: impl FnOnce(&str) -> Result<bool, String>,
) -> Result<Value, String> {
    let cancelled = cancel(request_id)?;
    Ok(json!({
        "requestId":request_id,
        "cancelled":cancelled,
        "leaseReleased":lease_id.is_some() && cancelled,
    }))
}

fn native_refusal_request(method: &str, args: Value) -> Result<Value, String> {
    let encoded = arc_power_tauri::backend::wire::encode_json(&args)?;
    let reply = arc_power_tauri::backend::services::handle_temperature_refusal_cache_request(method, &encoded)?;
    arc_power_tauri::backend::wire::decode(&reply)?.into_json()
}

fn poison_native_refusal(reason: &str) {
    let _ = native_refusal_request("temperature-refusal-cache-poison", json!([reason]));
}

/// Validate the two successful finish shapes used by the lease protocol.
/// `not-applied` is the expected result when native preflight declines before
/// a setter; it must release the FIFO without poisoning the refusal cache.
fn validate_native_temperature_finish(
    outcome: &str,
    attempted: Option<f64>,
    result: &Value,
) -> Result<bool, String> {
    let controls = result.get("perControl").and_then(Value::as_object)
        .ok_or("Native temperature lease finish payload is invalid")?;
    let temp = controls.get("tempLimitC").and_then(Value::as_object)
        .ok_or("Native temperature lease finish payload is invalid")?;
    let ok = temp.get("ok").and_then(Value::as_bool)
        .ok_or("Native temperature lease finish payload is invalid")?;
    let result_ok = result.get("ok").and_then(Value::as_bool)
        .ok_or("Native temperature lease finish payload is invalid")?;
    if controls.len() != 1 || result_ok != ok {
        return Err("Native temperature lease finish payload is invalid".into());
    }
    let code = temp.get("errorCode").and_then(Value::as_str);
    match outcome {
        "completed" => {
            if !ok && code.is_none() { return Err("Native temperature lease finish payload is invalid".into()); }
            if !ok && code == Some("out-of-range") && attempted.is_none()
                && !temp.get("capabilityCeiling").and_then(Value::as_f64).is_some_and(f64::is_finite) {
                return Err("Native temperature lease finish payload is invalid".into());
            }
        }
        "not-applied" => {
            if attempted.is_some() || ok || code.is_none() || code == Some("out-of-range") {
                return Err("Native temperature lease finish payload is invalid".into());
            }
        }
        _ => return Err("Native temperature lease finish payload is invalid".into()),
    }
    Ok(!ok && code == Some("out-of-range"))
}

/// Native replacement for Electron's `__native-temperature-apply-lease:*`
/// service. It holds the native apply FIFO, publishes refusal snapshots to the
/// native cache, and produces the same begin/finish envelopes the host's
/// fail-closed lease assertions already verify.
fn native_private_invoke(broker: &Broker, channel: &str, payload: &arc_power_tauri::backend::wire::WireValue) -> Reply {
    let payload = wire_plain_json(payload)?;
    match channel {
        "__native-temperature-apply-lease:begin" => {
            let request_id = payload["requestId"].as_str()
                .filter(|value| value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()))
                .ok_or("Native temperature lease request ID is invalid")?.to_owned();
            let device_key = payload["deviceKey"].as_str()
                .filter(|value| !value.is_empty())
                .ok_or("Native temperature lease requires a canonical GPU key")?.to_owned();
            let target = payload["physicalTarget"].clone();
            if !target.is_object() { return Err("Native temperature lease requires physical proof".into()); }

            let opened = native_transaction_request(broker, "apply-transaction-begin",
                json!([request_id, "native-temperature-apply-lease", Value::Null]))?;
            let Some(token) = opened["token"].as_str().map(str::to_owned) else {
                let _ = native_transaction_request(broker, "apply-transaction-cancel", json!([request_id]));
                return Err("Apply transaction token is missing".into());
            };
            let Some(sequence) = opened["sequence"].as_u64() else {
                let _ = native_transaction_request(broker, "apply-transaction-cancel", json!([request_id]));
                return Err("Apply transaction sequence is missing".into());
            };
            // begin has already reserved the FIFO slot. If activation is
            // rejected, release that reservation before returning so the
            // next apply cannot wait behind an orphaned lease.
            activate_native_temperature_transaction(
                &request_id,
                &token,
                |request, token| native_transaction_request(broker, "apply-transaction-activate", json!([request, token])).map(|_| ()),
                |request| native_transaction_request(broker, "apply-transaction-cancel", json!([request])).map(|_| ()),
            )?;

            let result = (|| -> Result<(String, Value, NativeLeaseEntry), String> {
                let cache = native_refusal_request("temperature-refusal-cache-read", json!([target.clone()]))?;
                if cache["status"].as_str() != Some("available") { return Err("The temperature refusal cache is unavailable".into()); }
                let args = arc_power_tauri::backend::wire::encode_json(&json!([payload["deviceId"]]))?;
                let caps_reply = arc_power_tauri::backend::services::invoke("get-capabilities", &args,
                    arc_power_tauri::backend::services::ServiceContext {
                        build_kind: broker.build_kind, mock_mode: broker.mock_mode, store: &broker.native_store,
                    }
                ).ok_or("Fresh native temperature range is unavailable")??;
                let caps = arc_power_tauri::backend::wire::decode(&caps_reply)?.into_json()?;
                if caps["deviceKey"].as_str() != Some(device_key.as_str()) { return Err("Native temperature apply target identity changed".into()); }
                let Some(range) = caps.get("ranges").and_then(|r| r.get("tempLimitC")) else {
                    return Err("Fresh native temperature range is unavailable".into());
                };
                let generation = cache["generation"].as_u64().ok_or("Refusal cache generation is missing")?;
                let ceiling = cache["ceilings"]["tempLimitC"].as_f64();
                let epoch = random_hex(16);
                let lease_id = random_hex(32);
                let requested = payload.get("requestedSettings").cloned().unwrap_or(json!({}));
                let target = native_temperature_lease_target(&target, payload["deviceId"].as_u64()
                    .ok_or("Native temperature lease ordinal is invalid")?, &device_key);
                let snapshot = native_temperature_lease_begin_snapshot(
                    &epoch, sequence, generation, target.clone(), range.clone(), requested.clone(),
                    ceiling, cache["units"]["tempLimitC"].clone(), &caps,
                );
                let entry = NativeLeaseEntry {
                    request_id: request_id.clone(), token, sequence, epoch, target: target.clone(),
                    ranges: json!({"tempLimitC": range.clone()}), requested,
                    generation, ceiling, device_key: device_key.clone(),
                };
                Ok((lease_id, snapshot, entry))
            })();
            match result {
                Ok((lease_id, snapshot, entry)) => {
                    if let Ok(mut leases) = NATIVE_LEASES.lock() { leases.insert(lease_id.clone(), entry); }
                    arc_power_tauri::backend::wire::encode_json(&json!({
                        "leaseId": lease_id, "requestId": request_id, "snapshot": snapshot,
                    }))
                }
                Err(error) => {
                    let _ = native_transaction_request(broker, "apply-transaction-cancel", json!([request_id]));
                    Err(error)
                }
            }
        }
        "__native-temperature-apply-lease:finish" => {
            let lease_id = payload["leaseId"].as_str()
                .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()))
                .ok_or("Native temperature lease ID is invalid")?.to_owned();
            let entry = NATIVE_LEASES.lock().ok()
                .and_then(|mut leases| leases.remove(&lease_id))
                .ok_or("Native temperature lease is missing or already finished")?;
            let outcome = payload["outcome"].as_str().unwrap_or("");
            if outcome == "unknown" {
                poison_native_refusal("native temperature apply outcome is unknown");
                let _ = native_transaction_request(broker, "apply-transaction-finish", json!([entry.request_id, entry.token]));
                return Err("Native temperature apply outcome is unknown; refresh before another apply".into());
            }
            let attempted = match payload.get("attemptedValue") {
                None => None,
                Some(value) => match value.as_f64().filter(|value| value.is_finite()) {
                    Some(value) => Some(value),
                    None => {
                        poison_native_refusal("malformed native temperature attempted value");
                        let _ = native_transaction_request(broker, "apply-transaction-finish", json!([entry.request_id, entry.token]));
                        return Err("Native temperature lease finish payload is invalid".into());
                    }
                },
            };
            let result = payload["result"].clone();
            let refused = match validate_native_temperature_finish(outcome, attempted, &result) {
                Ok(refused) => refused,
                Err(error) => {
                poison_native_refusal("malformed native temperature result");
                let _ = native_transaction_request(broker, "apply-transaction-finish", json!([entry.request_id, entry.token]));
                    return Err(error);
                }
            };
            let mut generation = entry.generation;
            let mut ceiling = entry.ceiling;
            let mut publication = "not-required";
            if attempted.is_some() && refused {
                let record = native_refusal_request("temperature-refusal-cache-record", json!([
                    entry.target.clone(),
                    {
                        "transactionSequence": entry.sequence,
                        "attemptedSettings": {"tempLimitC": attempted},
                        "ranges": entry.ranges.clone(),
                        "perControl": result.get("perControl").cloned(),
                    },
                ]));
                match record {
                    Ok(reply) => {
                        publication = "committed";
                        if let Some(value) = reply["generation"].as_u64() { generation = value; }
                        if let Some(value) = reply["ceiling"].as_f64() { ceiling = Some(value); }
                    }
                    Err(error) => {
                        poison_native_refusal(&error);
                        let _ = native_transaction_request(broker, "apply-transaction-finish", json!([entry.request_id, entry.token]));
                        return Err(error);
                    }
                }
            }
            native_transaction_request(broker, "apply-transaction-finish", json!([entry.request_id, entry.token]))?;
            let begin = json!({
                "epoch":entry.epoch,
                "transactionSequence":entry.sequence,
                "target":entry.target,
                "ranges":entry.ranges,
            });
            arc_power_tauri::backend::wire::encode_json(&native_temperature_lease_finish_reply(
                &lease_id, &begin, generation, ceiling, publication, attempted, result,
            ))
        }
        "__native-temperature-apply-lease:cancel" => {
            let request_id = payload["requestId"].as_str().unwrap_or("").to_owned();
            let lease_id = NATIVE_LEASES.lock().ok()
                .and_then(|leases| leases.iter().find(|(_, entry)| entry.request_id == request_id)
                    .map(|(id, _)| id.clone()));
            // The begin transaction can exist before NATIVE_LEASES receives an
            // entry (for example when activation or preflight fails). Always
            // ask the coordinator and only acknowledge a real cancellation.
            let ack = native_temperature_cancel_ack(&request_id, lease_id.as_deref(), |request| {
                let transaction = native_transaction_request(broker, "apply-transaction-cancel", json!([request]))?;
                transaction.get("cancelled").and_then(Value::as_bool)
                    .ok_or("Apply transaction cancel acknowledgement is invalid".to_owned())
            })?;
            let cancelled = ack["cancelled"].as_bool() == Some(true);
            if cancelled {
                if let Some(lease_id) = lease_id.as_ref() {
                    if let Ok(mut leases) = NATIVE_LEASES.lock() { leases.remove(lease_id); }
                }
            }
            arc_power_tauri::backend::wire::encode_json(&ack)
        }
        _ => Err(format!("Unknown native private channel: {channel}")),
    }
}

fn private_broker_request(broker: &Broker, channel: &str, payload: arc_power_tauri::backend::wire::WireValue) -> Reply {
    if channel.starts_with("__native-temperature-apply-lease:") {
        return native_private_invoke(broker, channel, &payload);
    }
    let args = arc_power_tauri::backend::wire::tagged(&arc_power_tauri::backend::wire::WireValue::Array(vec![payload]));
    broker.request(json!({"kind":"invoke","target":"main","channel":channel,"args":args}))
}

fn private_broker_request_json(broker: &Broker, channel: &str, payload: &Value) -> Reply {
    let encoded = arc_power_tauri::backend::wire::encode_json(payload)?;
    let payload = arc_power_tauri::backend::wire::decode(&encoded)?;
    private_broker_request(broker, channel, payload)
}

fn cancellation_acknowledged(broker: &Broker, request_id: &str) -> bool {
    let payload = json!({"requestId": request_id});
    let Ok(response) = private_broker_request_json(broker, "__native-temperature-apply-lease:cancel", &payload) else { return false; };
    let Ok(response) = arc_power_tauri::backend::wire::decode(&response) else { return false; };
    wire_text(wire_field(&response, "requestId").unwrap_or(&arc_power_tauri::backend::wire::WireValue::Undefined)) == Some(request_id)
        && wire_field(&response, "cancelled").is_some_and(|value| matches!(value, arc_power_tauri::backend::wire::WireValue::Bool(true)))
        && wire_field(&response, "leaseReleased").is_some_and(|value| matches!(value, arc_power_tauri::backend::wire::WireValue::Bool(_)))
}

fn begin_temperature_lease(response: &Value, request_id: &str) -> Result<(String, arc_power_tauri::backend::wire::WireValue), String> {
    let decoded = arc_power_tauri::backend::wire::decode(response)?;
    let lease_id = wire_text(wire_field(&decoded, "leaseId").ok_or("Native temperature lease ID is missing")?)
        .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()))
        .ok_or("Native temperature lease ID is invalid")?.to_owned();
    if wire_text(wire_field(&decoded, "requestId").ok_or("Native temperature lease request ID is missing")?) != Some(request_id) {
        return Err("Native temperature lease request ID did not match".into());
    }
    let snapshot = wire_field(&decoded, "snapshot").ok_or("Native temperature lease snapshot is missing")?.clone();
    Ok((lease_id, snapshot))
}

fn temperature_finish_ack_matches(
    response: &Value,
    lease_id: &str,
    begin: &arc_power_tauri::backend::wire::WireValue,
    result: &Value,
    attempted_value: Option<f64>,
) -> bool {
    let Ok(ack) = arc_power_tauri::backend::wire::decode(response) else { return false; };
    if wire_text(wire_field(&ack, "leaseId").unwrap_or(&arc_power_tauri::backend::wire::WireValue::Undefined)) != Some(lease_id) { return false; }
    let Some(finish) = wire_field(&ack, "snapshot") else { return false; };
    if wire_text(wire_field(finish, "type").unwrap_or(&arc_power_tauri::backend::wire::WireValue::Undefined)) != Some("temperature-refusal-cache:finish")
        || wire_uint(wire_field(finish, "schemaVersion").unwrap_or(&arc_power_tauri::backend::wire::WireValue::Undefined)) != Some(1)
        || wire_field(finish, "epoch") != wire_field(begin, "epoch")
        || wire_field(finish, "transactionSequence") != wire_field(begin, "transactionSequence")
        || wire_field(finish, "target") != wire_field(begin, "target")
        || wire_field(finish, "ranges") != wire_field(begin, "ranges") {
        return false;
    }
    let Some(begin_generation) = wire_uint(wire_field(begin, "cacheGeneration").unwrap_or(&arc_power_tauri::backend::wire::WireValue::Undefined)) else { return false; };
    let Some(finish_generation) = wire_uint(wire_field(finish, "cacheGeneration").unwrap_or(&arc_power_tauri::backend::wire::WireValue::Undefined)) else { return false; };
    if finish_generation < begin_generation { return false; }
    let Some(cache) = wire_field(finish, "cache") else { return false; };
    if wire_text(wire_field(cache, "status").unwrap_or(&arc_power_tauri::backend::wire::WireValue::Undefined)) != Some("available") { return false; }
    let Some(ceilings) = wire_field(cache, "ceilings") else { return false; };
    let Some(begin_cache) = wire_field(begin, "cache") else { return false; };
    let Some(begin_ceilings) = wire_field(begin_cache, "ceilings") else { return false; };
    let begin_ceiling = wire_field(begin_ceilings, "tempLimitC");
    let finish_ceiling = wire_field(ceilings, "tempLimitC");
    let ceiling_value = |value: Option<&arc_power_tauri::backend::wire::WireValue>| match value {
        Some(arc_power_tauri::backend::wire::WireValue::Undefined | arc_power_tauri::backend::wire::WireValue::Null) | None => Some(None),
        Some(value) => wire_finite(value).map(Some),
    };
    let (Some(begin_ceiling), Some(finish_ceiling)) = (ceiling_value(begin_ceiling), ceiling_value(finish_ceiling)) else { return false; };
    if begin_ceiling.is_some_and(|previous| finish_ceiling.is_some_and(|current| current > previous)) { return false; }
    let Some(per_control) = result.get("perControl") else { return false; };
    let Some(temp_result) = per_control.get("tempLimitC") else { return false; };
    let driver_refusal = temp_result.get("ok") == Some(&Value::Bool(false))
        && temp_result.get("errorCode").and_then(Value::as_str) == Some("out-of-range");
    let expected_publication = if driver_refusal && attempted_value.is_some() { "committed" } else { "not-required" };
    if wire_text(wire_field(finish, "publication").unwrap_or(&arc_power_tauri::backend::wire::WireValue::Undefined)) != Some(expected_publication) { return false; }
    if attempted_value.is_none() && finish_ceiling != begin_ceiling { return false; }
    if finish_ceiling != begin_ceiling && finish_generation <= begin_generation { return false; }
    let Some(attempted_settings) = wire_field(finish, "attemptedSettings") else { return false; };
    let ack_attempted = wire_field(attempted_settings, "tempLimitC");
    match attempted_value {
        Some(expected) if ack_attempted.and_then(wire_finite) == Some(expected) => {},
        None if matches!(ack_attempted, None | Some(arc_power_tauri::backend::wire::WireValue::Undefined)) => {},
        _ => return false,
    }
    let Some(ack_result) = wire_field(&ack, "result") else { return false; };
    let Ok(ack_result) = wire_plain_json(ack_result) else { return false; };
    if ack_result != *result { return false; }
    let Some(ack_per_control) = wire_field(finish, "perControl") else { return false; };
    wire_plain_json(ack_per_control).ok().as_ref() == Some(per_control)
}

fn finish_temperature_lease(
    broker: &Broker,
    lease_id: &str,
    begin: &arc_power_tauri::backend::wire::WireValue,
    outcome: &str,
    result: &Value,
    attempted_value: Option<f64>,
) -> Result<(), String> {
    let encoded_result = arc_power_tauri::backend::wire::encode_json(result)?;
    let result_wire = arc_power_tauri::backend::wire::decode(&encoded_result)?;
    let attempted = attempted_value.map(|value| serde_json::Number::from_f64(value)
        .map(arc_power_tauri::backend::wire::WireValue::Number)
        .ok_or("Native temperature setter value is non-finite"))
        .transpose()?
        .unwrap_or(arc_power_tauri::backend::wire::WireValue::Undefined);
    let payload = arc_power_tauri::backend::wire::WireValue::Object(vec![
        ("leaseId".into(), arc_power_tauri::backend::wire::WireValue::String(lease_id.to_owned())),
        ("outcome".into(), arc_power_tauri::backend::wire::WireValue::String(outcome.to_owned())),
        ("attemptedValue".into(), attempted),
        ("result".into(), result_wire),
    ]);
    let response = private_broker_request(broker, "__native-temperature-apply-lease:finish", payload)?;
    if !temperature_finish_ack_matches(&response, lease_id, begin, result, attempted_value) {
        return Err("Native temperature cache publication acknowledgement is invalid".into());
    }
    Ok(())
}

fn finish_unknown_temperature_lease(broker: &Broker, lease_id: &str, reason: &str) {
    let payload = json!({"leaseId":lease_id,"outcome":"unknown","reason":reason});
    let _ = private_broker_request_json(broker, "__native-temperature-apply-lease:finish", &payload);
}

fn ordinary_apply_fallback(broker: &Broker, target: &str, args: &Value) -> Reply {
    arc_power_tauri::backend::stability_runtime::with_tuning_writer(&broker.tuning_admissions, || {
        broker.wait_channel_ready("apply-settings")?;
        broker.request(json!({"kind":"invoke","target":target,"channel":"apply-settings","args":args}))
    })
}

fn compatibility_service_available(broker: &Broker) -> bool {
    recovered_lock(&broker.writer).is_some()
}

/// The lease finish contract accepts only a single-control temperature result
/// (`ok` mirrored on the entry, an `errorCode` on a refusal). A pre-setter
/// decline therefore finishes with this envelope and never with the mode-gate
/// shape (an `out-of-range` entry without an attempted setter value would be
/// rejected by the broker and would poison the process-wide refusal cache).
fn temperature_pre_setter_decline() -> Value {
    json!({"ok":false,"perControl":{"tempLimitC":{
        "ok":false,"errorCode":"unsupported","message":"Native temperature apply declined before the setter."
    }}})
}

/// How a leased temperature apply must finish. Every variant is reachable
/// without a broker, so the fail-closed rules are unit-testable.
enum TemperatureLeaseDecision {
    /// The native call panicked: finish unknown and fail closed.
    Panicked { reason: &'static str, error: &'static str },
    /// No native reply: finish not-applied and let the broker answer.
    NoReply,
    /// A pre-setter capability/mode refusal: finish not-applied, then broker
    /// when available; native-only hosts can return this known refusal directly.
    DeclineBeforeSetter { encoded_reply: Value },
    /// A native preflight gate declined with a concrete reason. Finish as
    /// not-applied and preserve broker fallback when it is available.
    PreflightDeclined { error: String },
    /// A publishable reply with the value the lease must publish.
    Publish { response: Value, attempted_value: Option<f64>, encoded_reply: Value },
    /// The outcome is unknown: finish unknown and never fall back.
    UnknownOutcome { reason: &'static str, error: String },
    /// The native call failed before any setter: finish not-applied, no fallback.
    KnownNotApplied { error: String },
}

/// Classify a finished leased temperature execution. Anything that may have
/// reached a setter (panic, after-setter error, malformed reply) fails closed
/// with an unknown outcome and must never be retried through the broker. Only a
/// pre-setter decline (or the absence of a native reply) falls back.
fn temperature_lease_decision(
    execution: &Result<Option<(Result<Value, String>, Option<f64>)>, ()>,
    panic_reason: &'static str,
) -> TemperatureLeaseDecision {
    let execution = match execution {
        Err(()) => return TemperatureLeaseDecision::Panicked {
            reason: panic_reason,
            error: "Native temperature apply outcome is unknown; refresh before another apply",
        },
        Ok(execution) => execution,
    };
    let Some((reply, attempted_value)) = execution else {
        return TemperatureLeaseDecision::NoReply;
    };
    let attempted_value = *attempted_value;
    let encoded_reply = match reply {
        Ok(encoded_reply) => encoded_reply,
        Err(error) if error.starts_with("native-temperature-preflight-declined:") && attempted_value.is_none() => {
            return TemperatureLeaseDecision::PreflightDeclined {
                error: error.trim_start_matches("native-temperature-preflight-declined:").trim().to_owned(),
            };
        }
        Err(error) if attempted_value.is_some() => return TemperatureLeaseDecision::UnknownOutcome {
            reason: "native temperature apply failed after a setter attempt",
            error: format!("Native temperature apply outcome is unknown after setter attempt: {error}"),
        },
        Err(error) => return TemperatureLeaseDecision::KnownNotApplied { error: error.clone() },
    };
    let response = match arc_power_tauri::backend::wire::decode(encoded_reply).and_then(|value| value.into_json()) {
        Ok(response) => response,
        Err(error) => return TemperatureLeaseDecision::UnknownOutcome {
            reason: "native temperature result was malformed",
            error: format!("Native temperature result was malformed: {error}"),
        },
    };
    let oc_mode_refused = response.get("ocModeRefused").and_then(Value::as_bool).unwrap_or(false);
    if arc_power_tauri::backend::apply_gates::is_pre_setter_refusal(
        response.get("result").unwrap_or(&Value::Null), attempted_value, oc_mode_refused,
    ) {
        return TemperatureLeaseDecision::DeclineBeforeSetter { encoded_reply: encoded_reply.clone() };
    }
    TemperatureLeaseDecision::Publish { response, attempted_value, encoded_reply: encoded_reply.clone() }
}

/// How one leased apply settles on the broker seam, before the caller applies
/// its own pre-setter-decline policy. Every variant leaves the lease settled.
enum NativeApplyRun {
    /// The native reply, wire-encoded.
    Replied(Value),
    /// The native call declined before any setter; the lease is not-applied and
    /// nothing was written.
    Declined,
    /// The outcome is unknown or the call failed; never retried through the
    /// compatibility broker.
    Failed(String),
}

/// Settle a leased temperature apply: perform the finish the decision requires
/// and report what the caller may do next. `finish` publishes a
/// `completed`/`not-applied` outcome, `finish_unknown` is the fail-closed path
/// that must never publish a pre-setter refusal as a driver refusal, and
/// `shape_finish` reduces a native reply to the single-control result the finish
/// contract accepts.
fn settle_leased_apply(
    decision: TemperatureLeaseDecision,
    compatibility_available: bool,
    finish: impl FnOnce(&str, &Value, Option<f64>) -> Result<(), String>,
    finish_unknown: impl FnOnce(&'static str),
    shape_finish: impl FnOnce(&Value) -> Result<Value, (&'static str, String)>,
) -> NativeApplyRun {
    match decision {
        TemperatureLeaseDecision::Panicked { reason, error } => {
            finish_unknown(reason);
            NativeApplyRun::Failed(error.into())
        }
        decision @ (TemperatureLeaseDecision::NoReply | TemperatureLeaseDecision::DeclineBeforeSetter { .. }
            | TemperatureLeaseDecision::PreflightDeclined { .. }) => {
            // Nothing reached a setter: finish not-applied. The caller decides
            // whether the compatibility broker answers from here.
            match finish("not-applied", &temperature_pre_setter_decline(), None) {
                Ok(()) => match decision {
                    TemperatureLeaseDecision::DeclineBeforeSetter { encoded_reply, .. } if !compatibility_available => {
                        NativeApplyRun::Replied(encoded_reply)
                    }
                    TemperatureLeaseDecision::PreflightDeclined { error } if !compatibility_available => {
                        NativeApplyRun::Failed(format!("Native temperature apply preflight declined: {error}"))
                    }
                    TemperatureLeaseDecision::NoReply if !compatibility_available => NativeApplyRun::Failed(
                        "Native temperature apply did not pass preflight; no GPU settings were changed. Check GPU support and retry.".into(),
                    ),
                    _ => NativeApplyRun::Declined,
                },
                Err(error) => NativeApplyRun::Failed(error),
            }
        }
        TemperatureLeaseDecision::UnknownOutcome { reason, error } => {
            finish_unknown(reason);
            NativeApplyRun::Failed(error)
        }
        TemperatureLeaseDecision::KnownNotApplied { error } => {
            let known_not_applied = json!({"ok":false,"perControl":{"tempLimitC":{
                "ok":false,"errorCode":"io-failed","message":error.clone()
            }}});
            match finish("not-applied", &known_not_applied, None) {
                Ok(()) => NativeApplyRun::Failed(error),
                Err(finish_error) => NativeApplyRun::Failed(finish_error),
            }
        }
        TemperatureLeaseDecision::Publish { response, attempted_value, encoded_reply } => {
            let result = match shape_finish(&response) {
                Ok(result) => result,
                Err((reason, error)) => {
                    finish_unknown(reason);
                    return NativeApplyRun::Failed(error);
                }
            };
            match finish("completed", &result, attempted_value) {
                Ok(()) => NativeApplyRun::Replied(encoded_reply),
                Err(error) => NativeApplyRun::Failed(error),
            }
        }
    }
}

/// Settle a leased temperature apply for a renderer. Both leased paths (a direct
/// temperature apply and a profile apply that carries a temperature) share this
/// wiring, so `not-applied`, `completed` and `unknown` and the single broker
/// fallback are decided in exactly one place.
fn settle_temperature_lease(
    decision: TemperatureLeaseDecision,
    compatibility_available: bool,
    finish: impl FnOnce(&str, &Value, Option<f64>) -> Result<(), String>,
    finish_unknown: impl FnOnce(&'static str),
    fallback: impl FnOnce() -> Reply,
    shape_finish: impl FnOnce(&Value) -> Result<Value, (&'static str, String)>,
) -> Reply {
    match settle_leased_apply(decision, compatibility_available, finish, finish_unknown, shape_finish) {
        NativeApplyRun::Replied(encoded) => Ok(encoded),
        NativeApplyRun::Declined => fallback(),
        NativeApplyRun::Failed(error) => Err(error),
    }
}

/// Everything a lease begin needs from a proven apply request. `args` is the
/// original wire payload: the native call and the renderer fallback both use it
/// unchanged.
struct LeaseBegin<'a> {
    device_id: u64,
    device_key: String,
    physical_target: Value,
    requested_settings: Value,
    args: &'a Value,
}

/// A lease that was begun and executed on the native seam, before any outcome
/// policy is applied.
enum LeaseRun {
    Executed {
        lease_id: String,
        begin_snapshot: arc_power_tauri::backend::wire::WireValue,
        execution: Result<Option<(Result<Value, String>, Option<f64>)>, ()>,
    },
    /// The begin failed and cancellation was acknowledged: nothing reached a
    /// setter, so the compatibility broker may answer.
    Declined,
    /// The begin failed and could not be proven cancelled. Terminal; never
    /// retried through the compatibility broker.
    Failed(String),
}

/// Begin the broker's temperature lease and run the native apply exactly once.
/// This is the only caller of `invoke_with_temperature_lease`, so the direct
/// renderer lease, the profile lease and the host executor share one risky
/// path.
fn run_leased_native_apply(broker: &Broker, begin: LeaseBegin<'_>) -> LeaseRun {
    let mut bytes = [0_u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    let request_id = bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let begin_payload = json!({
        "requestId": request_id,
        "deviceId": begin.device_id,
        "deviceKey": begin.device_key,
        "physicalTarget": begin.physical_target,
        "requestedSettings": begin.requested_settings,
    });
    let begin_response = match private_broker_request_json(broker, "__native-temperature-apply-lease:begin", &begin_payload) {
        Ok(response) => response,
        Err(error) => {
            return if cancellation_acknowledged(broker, &request_id) {
                LeaseRun::Declined
            } else {
                LeaseRun::Failed(format!("Could not safely cancel native temperature preflight: {error}"))
            };
        }
    };
    let (lease_id, begin_snapshot) = match begin_temperature_lease(&begin_response, &request_id) {
        Ok(value) => value,
        Err(error) => {
            return if cancellation_acknowledged(broker, &request_id) {
                LeaseRun::Declined
            } else {
                LeaseRun::Failed(format!("Native temperature lease response was invalid and could not be cancelled: {error}"))
            };
        }
    };
    let service_context = arc_power_tauri::backend::services::ServiceContext {
        build_kind: broker.build_kind,
        mock_mode: broker.mock_mode,
        store: &broker.native_store,
    };
    let execution = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        arc_power_tauri::backend::services::invoke_with_temperature_lease(
            "apply-settings", begin.args, service_context, &begin_snapshot,
        )
    })).map_err(|_| ());
    LeaseRun::Executed { lease_id, begin_snapshot, execution }
}

/// Reduce a direct temperature reply to the single-control result the lease
/// finish contract accepts.
fn direct_temperature_finish(response: &Value) -> Result<Value, (&'static str, String)> {
    let result = response.get("result").ok_or((
        "native temperature result omitted per-control outcome",
        "Native temperature result omitted its apply outcome".to_owned(),
    ))?;
    if result.get("perControl").and_then(|controls| controls.get("tempLimitC")).is_none() {
        return Err((
            "native temperature result omitted per-control outcome",
            "Native temperature result omitted its per-control outcome".to_owned(),
        ));
    }
    Ok(result.clone())
}

/// The finish contract is temperature-only for a profile apply: reduce the
/// profile reply to its tempLimitC slice (a plan refusal, a driver refusal, or
/// a success).
fn profile_temperature_finish(response: &Value) -> Result<Value, (&'static str, String)> {
    let temp_result = response.get("result")
        .and_then(|result| result.get("perControl"))
        .and_then(|per_control| per_control.get("tempLimitC"))
        .cloned()
        .filter(|entry| entry.is_object() && entry.get("ok").and_then(Value::as_bool).is_some());
    let Some(temp_result) = temp_result else {
        return Err((
            "native profile result omitted its temperature outcome",
            "Native temperature result omitted its per-control outcome".to_owned(),
        ));
    };
    Ok(json!({
        "ok": temp_result.get("ok").and_then(Value::as_bool).unwrap_or(false),
        "perControl": {"tempLimitC": temp_result},
    }))
}

/// Map a lease run into a renderer reply. Only a pre-setter decline falls back
/// to the compatibility broker, and it does so exactly once.
fn leased_renderer_reply(
    broker: &Broker,
    target: &str,
    args: &Value,
    begin: LeaseBegin<'_>,
    panic_reason: &'static str,
    shape_finish: fn(&Value) -> Result<Value, (&'static str, String)>,
) -> Reply {
    arc_power_tauri::backend::stability_runtime::with_tuning_writer(&broker.tuning_admissions, || {
    match run_leased_native_apply(broker, begin) {
        LeaseRun::Failed(error) => Err(error),
        LeaseRun::Declined => ordinary_apply_fallback(broker, target, args),
        LeaseRun::Executed { lease_id, begin_snapshot, execution } => settle_temperature_lease(
            temperature_lease_decision(&execution, panic_reason),
            compatibility_service_available(broker),
            |outcome, result, attempted| finish_temperature_lease(
                broker, &lease_id, &begin_snapshot, outcome, result, attempted,
            ),
            |reason| finish_unknown_temperature_lease(broker, &lease_id, reason),
            || ordinary_apply_fallback(broker, target, args),
            shape_finish,
        ),
    }
    })
}

fn execute_native_temperature_apply(
    broker: &Broker,
    target: &str,
    args: &Value,
    request: arc_power_tauri::backend::services::NativeTemperatureApplyRequest,
) -> Reply {
    leased_renderer_reply(
        broker,
        target,
        args,
        LeaseBegin {
            device_id: request.device_id,
            device_key: request.device_key,
            physical_target: request.physical_target,
            requested_settings: request.settings,
            args,
        },
        "native temperature apply panicked",
        direct_temperature_finish,
    )
}

/// A profile apply that carries a temperature must publish that temperature
/// through the broker's shared refusal-cache lease: the lease begin holds the
/// compatibility apply FIFO while the native body runs, and the finish
/// envelope is the temperature-only slice of the profile reply.
fn execute_native_profile_apply(
    broker: &Broker,
    target: &str,
    args: &Value,
    request: arc_power_tauri::backend::services::NativeProfileApplyRequest,
) -> Reply {
    let requested_temperature = request.requested_temperature
        .filter(|value| value.is_finite())
        .ok_or("Native profile apply requires a finite temperature")?;
    leased_renderer_reply(
        broker,
        target,
        args,
        LeaseBegin {
            device_id: request.device_id,
            device_key: request.device_key,
            physical_target: request.physical_target,
            requested_settings: json!({"tempLimitC": requested_temperature}),
            args,
        },
        "native profile apply panicked",
        profile_temperature_finish,
    )
}

/// A driver-level device loss surfaced by a native write. Matched on the
/// driver's own error text so a wedged or removed GPU is attributable.
fn is_device_lost_error(error: &str) -> bool {
    let text = error.to_ascii_lowercase();
    text.contains("device removed")
        || text.contains("device lost")
        || text.contains("device hung")
        || text.contains("dxgi_error_device")
        || text.contains("0x887a000")   // DXGI_ERROR_DEVICE_REMOVED/HUNG/RESET
        || text.contains("0x887a0020")  // DXGI_ERROR_DRIVER_INTERNAL_ERROR
}

/// How long a caller waits for a native write before giving up on the result.
/// Configurable for diagnostics; the default is the established 10 s.
fn native_apply_deadline() -> Duration {
    std::env::var("ARC_POWER_APPLY_DEADLINE_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|ms| (500..=120_000).contains(ms))
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(10))
}

/// The exact error a timed-out native write returns. The auto-OC runner treats
/// any apply error as fatal and restores; the `native-apply-deadline:` prefix
/// makes the cause greppable in the journal, `exit.log` and `auto-oc.log`.
fn native_apply_deadline_error(deadline: Duration) -> String {
    format!(
        "native-apply-deadline: the GPU write did not complete within {} ms; \
the write is still in flight and every later apply stays queued behind it",
        deadline.as_millis(),
    )
}

/// What one native apply produced, passed across the worker channel.
enum NativeApplyOutcome {
    Replied(Value),
    Declined,
    Failed(String),
}

struct NativeApplyJob {
    broker: Arc<Broker>,
    channel: String,
    args: Value,
}

/// The one thread on which every native GPU write runs.
///
/// An `InternalApplyGuard` is thread-bound (`PhantomData<Rc<()>>`) and must be
/// acquired and dropped on the same thread, so the guard's lifetime is the
/// worker's lifetime. Callers submit and wait with a deadline; a timed-out write
/// keeps running and later requests stay queued behind it, so no two writes can
/// ever overlap.
fn native_apply_worker() -> Option<&'static arc_power_tauri::backend::serial_apply::SerialWorker<NativeApplyJob, NativeApplyOutcome>> {
    use arc_power_tauri::backend::serial_apply::SerialWorker;
    static WORKER: std::sync::OnceLock<Option<SerialWorker<NativeApplyJob, NativeApplyOutcome>>> = std::sync::OnceLock::new();
    WORKER.get_or_init(|| {
        let started = SerialWorker::spawn("arc-native-apply", |job: NativeApplyJob| {
            let broker = &job.broker;
            let transaction = broker.apply_transactions.acquire_internal(&job.channel, None)?;
            // Runner admission: after a takeover closed admission no new write
            // may start, and this guard makes an already-running write visible
            // to the takeover's bounded drain.
            let admission = broker.tuning_admissions.admit().map_err(|refusal| format!(
                "{}: GPU tuning is blocked by a takeover", refusal.as_str()))?;
            let store = broker.native_store.clone();
            // Complete write mediation: the intent is durable BEFORE the setter
            // and the ledger is advanced even if the setter crashes the host.
            // A checkpointed run that cannot mediate the write refuses it, and
            // the runner lease the payload presents is checked against the
            // live lease book (a revoked generation never reaches the setter).
            let leases = broker.stability.as_ref()
                .map(|stability| stability.leases())
                .unwrap_or_default();
            let mediation = native_checkpoint::MediationTicket::begin(
                broker.native_store.tuning_checkpoint(), &leases, &job.channel, &job.args,
                wall_clock_ms() as u64,
            ).map_err(|error| format!("the GPU write could not be mediated: {error}"))?;
            // The lease route contains a panic in the setter the same way. A
            // panic may have run a setter, so it is terminal: never delegate
            // after one.
            let native = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                arc_power_tauri::backend::services::invoke(&job.channel, &job.args,
                    arc_power_tauri::backend::services::ServiceContext {
                        build_kind: broker.build_kind, mock_mode: broker.mock_mode, store: &store,
                    })
            }));
            drop(transaction);
            let outcome = match native {
                Ok(Some(Ok(reply))) => NativeApplyOutcome::Replied(reply),
                Ok(Some(Err(error))) => {
                    if is_device_lost_error(&error) {
                        arc_power_tauri::backend::stability_runtime::note_device_lost_during_apply();
                    }
                    NativeApplyOutcome::Failed(error)
                }
                Ok(None) => NativeApplyOutcome::Declined,
                Err(_) => NativeApplyOutcome::Failed("Native apply panicked before completion".into()),
            };
            if let Some(ticket) = mediation {
                use arc_power_tauri::backend::tuning_checkpoint::WriteOutcome;
                let (write_outcome, observed) = match &outcome {
                    NativeApplyOutcome::Replied(reply) =>
                        (WriteOutcome::Completed, native_checkpoint::observed_from_reply(reply)),
                    NativeApplyOutcome::Declined => (WriteOutcome::Abandoned, None),
                    NativeApplyOutcome::Failed(_) => (WriteOutcome::Failed, None),
                };
                ticket.complete(write_outcome, observed.as_ref(), wall_clock_ms() as u64);
            }
            admission.complete();
            Ok(outcome)
        });
        match started {
            Ok(worker) => Some(worker),
            Err(error) => {
                // No serialized write path: fail closed by running inline, which
                // at least preserves the old single-writer behaviour.
                eprintln!("[apply] {error}; native applies will run on the caller thread");
                None
            }
        }
    }).as_ref()
}

/// A timed-out write is still executing. Recovery must not read a tuple the
/// driver has not finished writing.
fn native_apply_write_stalled() -> bool {
    native_apply_worker().is_some_and(|worker| worker.in_flight())
}

/// Wait until nothing is queued (bounded). False means a write is still running.
fn native_apply_wait_idle(deadline: Duration) -> bool {
    native_apply_worker().is_none_or(|worker| worker.wait_idle(deadline))
}

/// Stop the apply thread, bounded. False means it was detached (a wedged write
/// keeps running) so `app.exit` is never blocked on it.
fn native_apply_shutdown(deadline: Duration) -> bool {
    native_apply_worker().is_none_or(|worker| worker.shutdown(deadline))
}

/// The pre-worker body: acquire the FIFO, run the setter on THIS thread, drop
/// the guard. Used when the worker thread calls back in (a nested submit would
/// wait on itself) or when the worker could not be started.
fn run_native_apply_inline(broker: &Arc<Broker>, channel: &str, args: &Value) -> NativeApplyRun {
    match arc_power_tauri::backend::stability_runtime::with_tuning_writer(&broker.tuning_admissions, || {
        Ok(run_native_apply_inline_admitted(broker, channel, args))
    }) {
        Ok(result) => result,
        Err(error) => NativeApplyRun::Failed(error),
    }
}

fn run_native_apply_inline_admitted(broker: &Arc<Broker>, channel: &str, args: &Value) -> NativeApplyRun {
    let transaction = match broker.apply_transactions.acquire_internal(channel, None) {
        Ok(transaction) => transaction,
        Err(error) => return NativeApplyRun::Failed(error),
    };
    let leases = broker.stability.as_ref().map(|stability| stability.leases()).unwrap_or_default();
    let mediation = match native_checkpoint::MediationTicket::begin(
        broker.native_store.tuning_checkpoint(), &leases, channel, args, wall_clock_ms() as u64) {
        Ok(ticket) => ticket,
        Err(error) => return NativeApplyRun::Failed(format!("the GPU write could not be mediated: {error}")),
    };
    let store = broker.native_store.clone();
    let native = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        arc_power_tauri::backend::services::invoke(channel, args,
            arc_power_tauri::backend::services::ServiceContext {
                build_kind: broker.build_kind, mock_mode: broker.mock_mode, store: &store,
            })
    }));
    drop(transaction);
    let outcome = match native {
        Ok(Some(Ok(reply))) => NativeApplyRun::Replied(reply),
        Ok(Some(Err(error))) => {
            if is_device_lost_error(&error) {
                arc_power_tauri::backend::stability_runtime::note_device_lost_during_apply();
            }
            NativeApplyRun::Failed(error)
        }
        Ok(None) => NativeApplyRun::Declined,
        Err(_) => NativeApplyRun::Failed("Native apply panicked before completion".into()),
    };
    if let Some(ticket) = mediation {
        use arc_power_tauri::backend::tuning_checkpoint::WriteOutcome;
        let (write_outcome, observed) = match &outcome {
            NativeApplyRun::Replied(reply) => (WriteOutcome::Completed, native_checkpoint::observed_from_reply(reply)),
            NativeApplyRun::Declined => (WriteOutcome::Abandoned, None),
            NativeApplyRun::Failed(_) => (WriteOutcome::Failed, None),
        };
        ticket.complete(write_outcome, observed.as_ref(), wall_clock_ms() as u64);
    }
    outcome
}

/// Run one native `apply-settings` on the single apply thread. This is the only
/// caller of `acquire_internal` in production, so the renderer FIFO branch and
/// the host executor take exactly the same turn ordering.
fn run_native_apply_fifo(broker: &Arc<Broker>, channel: &str, args: &Value) -> NativeApplyRun {
    use arc_power_tauri::backend::serial_apply::{is_worker_thread, Submit};
    if is_worker_thread() {
        return run_native_apply_inline(broker, channel, args);
    }
    let Some(worker) = native_apply_worker() else {
        return run_native_apply_inline(broker, channel, args);
    };
    let deadline = native_apply_deadline();
    let job = NativeApplyJob {
        broker: Arc::clone(broker), channel: channel.to_owned(), args: args.clone(),
    };
    match worker.submit(job, deadline) {
        Submit::Done(Ok(NativeApplyOutcome::Replied(reply))) => NativeApplyRun::Replied(reply),
        Submit::Done(Ok(NativeApplyOutcome::Declined)) => NativeApplyRun::Declined,
        Submit::Done(Ok(NativeApplyOutcome::Failed(error))) => NativeApplyRun::Failed(error),
        Submit::Done(Err(error)) => NativeApplyRun::Failed(error),
        // The write is NOT abandoned: it keeps the apply turn and the queue.
        Submit::Timeout => NativeApplyRun::Failed(native_apply_deadline_error(deadline)),
    }
}

/// Automatic recovery variant of `run_native_apply_fifo`. A `Submit::Timeout`
/// leaves the queued job running on the worker; this wrapper waits for the
/// worker to actually go idle so the caller's write fence spans the real write.
/// The caller is still bounded by its own timeout; this thread owns the fence.
fn wait_for_timed_out_worker<Req, Res>(
    worker: &arc_power_tauri::backend::serial_apply::SerialWorker<Req, Res>,
) {
    while !worker.wait_idle(Duration::from_secs(60)) {}
}

fn run_native_apply_tracked(broker: &Arc<Broker>, channel: &str, args: &Value) -> NativeApplyRun {
    use arc_power_tauri::backend::serial_apply::{is_worker_thread, Submit};
    if is_worker_thread() {
        return run_native_apply_inline(broker, channel, args);
    }
    let Some(worker) = native_apply_worker() else {
        return run_native_apply_inline(broker, channel, args);
    };
    let deadline = native_apply_deadline();
    let job = NativeApplyJob {
        broker: Arc::clone(broker), channel: channel.to_owned(), args: args.clone(),
    };
    match worker.submit(job, deadline) {
        Submit::Done(Ok(NativeApplyOutcome::Replied(reply))) => NativeApplyRun::Replied(reply),
        Submit::Done(Ok(NativeApplyOutcome::Declined)) => NativeApplyRun::Declined,
        Submit::Done(Ok(NativeApplyOutcome::Failed(error))) => NativeApplyRun::Failed(error),
        Submit::Done(Err(error)) => NativeApplyRun::Failed(error),
        Submit::Timeout => {
            // Keep the reset thread (and its write fence) alive until the
            // queued job actually stops. No timeout here: a wedged write must
            // keep starts refused rather than let a new run sample a card that
            // is still being written.
            wait_for_timed_out_worker(worker);
            NativeApplyRun::Failed(native_apply_deadline_error(deadline))
        }
    }
}

/// Which shared native apply route claims a proven profile payload. The
/// renderer's lease branch and the host executor both ask this one predicate,
/// so they cannot disagree about which route owns a profile.
enum ProfileApplyRoute {
    /// A profile that carries a temperature: the broker lease owns the FIFO.
    Lease(arc_power_tauri::backend::services::NativeProfileApplyRequest),
    /// A temperature-free profile: the native FIFO owns the turn.
    Fifo,
    /// Not a native-claimable profile payload.
    Unclaimed,
}

fn profile_apply_route(args: &Value) -> ProfileApplyRoute {
    match arc_power_tauri::backend::services::native_profile_apply_request(args) {
        Ok(Some(request)) if request.requested_temperature.is_some() => {
            ProfileApplyRoute::Lease(request)
        }
        Ok(Some(_)) if arc_power_tauri::backend::services::native_apply_transaction_candidate(args) => {
            ProfileApplyRoute::Fifo
        }
        _ => ProfileApplyRoute::Unclaimed,
    }
}

/// Which host a run is. Mock wins over elevation: a mock process must never
/// probe or apply a real device.
fn host_apply_host(mock_mode: bool, elevated: bool) -> arc_power_tauri::backend::host_apply::HostApplyHost {
    use arc_power_tauri::backend::host_apply::HostApplyHost;
    if mock_mode { HostApplyHost::Mock }
    else if elevated { HostApplyHost::ElevatedNative }
    else { HostApplyHost::Unelevated }
}

/// Read one zero-argument native store document through the same `NativeStore`
/// seam the renderer's load channels use.
fn native_store_json(
    store: &arc_power_tauri::backend::native_store::NativeStore,
    method: &str,
) -> Result<Value, String> {
    use arc_power_tauri::backend::wire;
    // `NativeStore::invoke` answers with a wire-tagged document. Decoding it
    // here keeps callers on plain JSON: the boot intent and the profile array
    // were invisible on the tagged envelope (`settings.get("ocOnBoot")` was
    // always `None`), which made every native boot apply report `Disabled`.
    let encoded = store.invoke(method, &wire::encode_json(&json!([]))?)?;
    wire::decode(&encoded)?.into_json()
}

/// Build the active-profile patch only for a complete native apply. A
/// delegation, refusal or partial execution must never change persisted active
/// state.
fn tray_profile_activation_patch(
    outcome: &arc_power_tauri::backend::host_apply::HostApplyOutcome,
    plan_had_refusals: bool,
    settings: &Value,
    profile_id: &str,
    device_key: &str,
) -> Option<Value> {
    if !tray_profile_activation_is_complete(outcome, plan_had_refusals) {
        return None;
    }
    arc_power_tauri::backend::profile_store::active_profile_settings_patch(
        settings, profile_id, device_key,
    )
}

fn tray_profile_activation_is_complete(
    outcome: &arc_power_tauri::backend::host_apply::HostApplyOutcome,
    plan_had_refusals: bool,
) -> bool {
    use arc_power_tauri::backend::host_apply::HostApplyOutcome;
    !plan_had_refusals
        && matches!(outcome, HostApplyOutcome::Applied { .. } | HostApplyOutcome::AlreadyApplied { .. })
}

fn save_tray_profile_activation(
    broker: &Broker,
    profile_id: &str,
    device_key: &str,
) -> Result<(), TrayProfileActivationError> {
    let result = arc_power_tauri::backend::settings_patch::save_profile_activation_with_status_under_save_queue(
        &broker.native_store, profile_id, device_key, broker.build_kind, broker.mock_mode,
    );
    // A packaged registration failure can be reported after the settings
    // write landed. Refresh the compatibility cache before propagating it.
    push_settings_cache(broker);
    if let Err(error) = result {
        return Err(TrayProfileActivationError {
            message: error.message,
            settings_committed: error.settings_committed,
        });
    }
    Ok(())
}

#[derive(Debug)]
struct TrayProfileActivationError {
    message: String,
    settings_committed: bool,
}

fn canonicalize_and_persist_tray_profile_activation(
    app: &tauri::AppHandle, broker: &Broker, profile_id: &str, device_key: &str,
) -> Result<(), String> {
    let mut rebuild_result = None;
    let result = canonicalize_and_persist_tray_profile_activation_with(
        &broker.native_store,
        profile_id,
        device_key,
        || save_tray_profile_activation(broker, profile_id, device_key),
        || { rebuild_result = Some(tray::rebuild(app, &broker.native_store)); },
    );
    // Rebuild after either the settings commit or conditional compensation so
    // the tray observes a coherent profile/key/active-map state.
    result?;
    rebuild_result.ok_or_else(|| "tray profile activation did not rebuild the tray".to_owned())?
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn canonicalize_and_persist_tray_profile_activation_with(
    store: &arc_power_tauri::backend::native_store::NativeStore,
    profile_id: &str,
    device_key: &str,
    persist: impl FnOnce() -> Result<(), TrayProfileActivationError>,
    after_resolution: impl FnOnce(),
) -> Result<(), String> {
    arc_power_tauri::backend::settings_patch::with_save_queue(|| {
        canonicalize_and_persist_tray_profile_activation_without_save_queue(
            store, profile_id, device_key, persist, after_resolution,
        )
    })
}

fn canonicalize_and_persist_tray_profile_activation_without_save_queue(
    store: &arc_power_tauri::backend::native_store::NativeStore,
    profile_id: &str,
    device_key: &str,
    persist: impl FnOnce() -> Result<(), TrayProfileActivationError>,
    after_resolution: impl FnOnce(),
) -> Result<(), String> {
    use arc_power_tauri::backend::profile_store::{is_valid_profile_id, normalize_profile_gpu_key};
    if !is_valid_profile_id(profile_id) {
        return Err("tray profile activation has an invalid profile id".into());
    }
    let device_key = normalize_profile_gpu_key(&json!(device_key))
        .ok_or_else(|| "tray profile activation has an invalid GPU key".to_owned())?;
    let previous = store.canonicalize_profile_device_key(profile_id, &device_key)?;
    let result = match persist() {
        Ok(()) => Ok(()),
        Err(error) if error.settings_committed => Err(error.message),
        Err(error) => {
            // Avoid a needless rewrite if the profile was already bound to
            // this key. Otherwise restore only while this row still carries
            // the value written above; the profile store mutates only that
            // field, never resurrecting deletes or replacing newer edits.
            let message = if previous.as_ref().and_then(Value::as_str) != Some(device_key.as_str()) {
                match store.restore_profile_device_key_if_current(
                    profile_id, &device_key, previous.as_ref(),
                ) {
                    Ok(true) => error.message,
                    Ok(false) => format!(
                        "{}; profile key compensation skipped because '{profile_id}' changed or was deleted",
                        error.message
                    ),
                    Err(compensation_error) => format!(
                        "{}; profile key compensation failed: {compensation_error}",
                        error.message
                    ),
                }
            } else { error.message };
            Err(message)
        }
    };
    after_resolution();
    result
}

/// Persist the selected profile after a successful compatibility-service
/// apply. This private host operation is sent by the broker only after its
/// single-profile apply reports full success.
fn persist_tray_profile_activation(
    app: &tauri::AppHandle,
    broker: &Broker,
    profile_id: &str,
    device_key: &str,
) -> Result<(), String> {
    canonicalize_and_persist_tray_profile_activation(app, broker, profile_id, device_key)
}

fn persist_tray_profile_activation_after_apply(
    app: &tauri::AppHandle,
    broker: &Broker,
    outcome: &arc_power_tauri::backend::host_apply::HostApplyOutcome,
    plan_had_refusals: bool,
    profile_id: &str,
    device_key: &str,
) -> Result<(), String> {
    if !tray_profile_activation_is_complete(outcome, plan_had_refusals) {
        return Err("profile apply did not complete successfully".into());
    }
    canonicalize_and_persist_tray_profile_activation(app, broker, profile_id, device_key)
}

/// Decode one native `apply-settings` reply into the host execution vocabulary.
fn decode_host_apply_reply(
    encoded: Value,
) -> Result<arc_power_tauri::backend::host_apply::HostApplyExecution, String> {
    let decoded = arc_power_tauri::backend::wire::decode(&encoded)?.into_json()?;
    Ok(arc_power_tauri::backend::host_apply::HostApplyExecution::Replied(decoded))
}

/// Pure composition of route selection with the two executors. Keeping this
/// separate from the broker-backed wrapper lets tests pin which route a host
/// plan takes without starting a compatibility service. An error means a setter
/// may have run, so it is terminal and never a broker fallback.
fn dispatch_host_profile_plan(
    plan: &arc_power_tauri::backend::host_apply::HostApplyPlan,
    lease: impl FnOnce(arc_power_tauri::backend::services::NativeProfileApplyRequest)
        -> Result<arc_power_tauri::backend::host_apply::HostApplyExecution, String>,
    fifo: impl FnOnce(&Value)
        -> Result<arc_power_tauri::backend::host_apply::HostApplyExecution, String>,
) -> Result<arc_power_tauri::backend::host_apply::HostApplyExecution, String> {
    use arc_power_tauri::backend::host_apply::HostApplyExecution;
    match profile_apply_route(&plan.payload) {
        ProfileApplyRoute::Lease(request) => lease(request),
        ProfileApplyRoute::Fifo => fifo(&plan.payload),
        // A proven host plan always lands on one of the two routes. Treat
        // anything else as "nothing written" so the caller may delegate.
        ProfileApplyRoute::Unclaimed => Ok(HostApplyExecution::Declined),
    }
}

/// Execute a host plan on the single shared native route.
fn run_host_profile_plan(
    broker: &Arc<Broker>,
    plan: &arc_power_tauri::backend::host_apply::HostApplyPlan,
) -> Result<arc_power_tauri::backend::host_apply::HostApplyExecution, String> {
    use arc_power_tauri::backend::host_apply::HostApplyExecution;
    dispatch_host_profile_plan(
        plan,
        |request| {
            arc_power_tauri::backend::stability_runtime::with_tuning_writer(&broker.tuning_admissions, || {
            let requested_temperature = request.requested_temperature
                .filter(|value| value.is_finite())
                .ok_or("Native profile apply requires a finite temperature")?;
            let run = run_leased_native_apply(broker, LeaseBegin {
                device_id: request.device_id,
                device_key: request.device_key,
                physical_target: request.physical_target,
                requested_settings: json!({"tempLimitC": requested_temperature}),
                args: &plan.payload,
            });
            match run {
                LeaseRun::Failed(error) => Err(error),
                LeaseRun::Declined => Ok(HostApplyExecution::Declined),
                LeaseRun::Executed { lease_id, begin_snapshot, execution } => {
                    match settle_leased_apply(
                        temperature_lease_decision(&execution, "native profile apply panicked"),
                        compatibility_service_available(broker),
                        |outcome, result, attempted| finish_temperature_lease(
                            broker, &lease_id, &begin_snapshot, outcome, result, attempted,
                        ),
                        |reason| finish_unknown_temperature_lease(broker, &lease_id, reason),
                        profile_temperature_finish,
                    ) {
                        NativeApplyRun::Replied(encoded) => decode_host_apply_reply(encoded),
                        NativeApplyRun::Declined => Ok(HostApplyExecution::Declined),
                        NativeApplyRun::Failed(error) => Err(error),
                    }
                }
            }
            })
        },
        |args| match run_native_apply_fifo(broker, "apply-settings", args) {
            NativeApplyRun::Replied(encoded) => decode_host_apply_reply(encoded),
            NativeApplyRun::Declined => Ok(HostApplyExecution::Declined),
            NativeApplyRun::Failed(error) => Err(error),
        },
    )
}

/// Resolve the renderer's selected ordinal to a recovery target. The ordinal
/// only picks the row: the target is built from that row's durable device key,
/// so a reordered inventory can never reset the wrong adapter and an ambiguous
/// or missing identity fails closed.
fn recovery_target_for_ordinal(
    rows: &[Value],
    device_id: u64,
) -> Result<arc_power_tauri::backend::tuning_recovery::RecoveryTarget, String> {
    let row = rows.iter()
        .find(|row| row.get("id").and_then(Value::as_u64) == Some(device_id))
        .ok_or_else(|| "reset-to-defaults: selected GPU is no longer available".to_owned())?;
    let key = row.get("deviceKey").and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .ok_or_else(|| "reset-to-defaults: the GPU has no stable device key".to_owned())?;
    arc_power_tauri::backend::tuning_recovery::RecoveryTarget::resolve_in(rows, key)
        .map_err(|error| format!("reset-to-defaults: {error}"))
}

/// Interactive `reset-to-defaults`. It resolves the selected adapter once and
/// drives it back to stock with the SAME `RecoveryHardware` arms every other
/// recovery uses: no policy, no identity resolution and no stock comparison of
/// its own. `restore_stock` proves the driver's own defaults, resets (or
/// patches), and proves the read-back again.
fn native_reset_to_defaults(
    broker: &Arc<Broker>,
    device_id: u64,
    session: &native_tuning_safety::RecoverySession,
) -> Result<Value, String> {
    use arc_power_tauri::backend::tuning_recovery::RecoveryHardware as _;
    let inventory = arc_power_tauri::backend::gpu_devices::list_devices_merged();
    let rows = inventory.as_array()
        .ok_or_else(|| "reset-to-defaults: the native GPU inventory is unavailable".to_owned())?;
    let reset_target = recovery_target_for_ordinal(rows, device_id)?;
    let hw = native_tuning_safety::BrokerHardware::new(broker);
    arc_power_tauri::backend::tuning_recovery::restore_stock(&hw, &reset_target)
        .map_err(|error| format!("reset-to-defaults: {error}"))?;
    // The driver is authoritative now: drop any A-series derived-frequency
    // guard so the next interactive read reports the driver's own value.
    arc_power_tauri::backend::services::forget_frequency_offset_guard(reset_target.device_key());
    append_diagnostic("auto-oc.log", &format!(
        "{} pid={} event=reset-to-defaults seq={} deviceKey={} outcome=stock",
        wall_clock_ms(), std::process::id(), session.sequence(), reset_target.device_key(),
    ));
    // The reset reply carries the RAW post-reset state, exactly the document
    // the recovery proof just judged.
    let state = hw.read_state(&reset_target)?;
    Ok(json!({"state": state}))
}

fn recording_active_modes(state: &Value) -> (bool, bool) {
    let active = |mode: &str| -> bool {
        state["activeModes"].as_object()
            .and_then(|modes| modes.get(mode))
            .and_then(Value::as_bool)
            .unwrap_or_else(|| {
                state["mode"].as_str() == Some(mode) && state["running"].as_bool() == Some(true)
            })
    };
    (active("video"), active("replay"))
}

const NATIVE_OVERLAY_LABEL: &str = "overlay-1000000";

/// Emit a renderer-facing broker-event envelope natively. The host event queue
/// is only a bridge to the compatibility service; native-only runs have no
/// writer, so window-state pushes must go straight to the WebView.
fn emit_native_window_event(app: &tauri::AppHandle, target: &str, channel: &str, payload: Value) {
    let args = arc_power_tauri::backend::wire::encode_json(&json!([payload]))
        .unwrap_or_else(|_| json!({"t":"array","v":[]}));
    let _ = app.emit_to(target, "arc-power:broker-event",
        json!({"channel": channel, "args": args}));
}

fn publish_native_overlay_settings(app: &tauri::AppHandle, broker: &Broker, target: &str) {
    let settings = broker.native_store.settings_store().load_settings_sync().ok().flatten()
        .unwrap_or_else(|| json!({}));
    let text = |key: &str, fallback: &str| settings.get(key).and_then(Value::as_str)
        .unwrap_or(fallback).to_owned();
    let payload = json!({
        "scale": settings.get("overlayScale").cloned().unwrap_or(json!(1.0)),
        "renderer": text("overlayRenderer", "rtss"),
        "softwareRenderer": false,
        "enabled": settings.get("overlayEnabled").cloned().unwrap_or(json!(false)),
        "color": text("overlayColor", "#ffffff"),
        "labelColor": text("overlayLabelColor", "#ffffff"),
        "valueColor": text("overlayValueColor", "#ffffff"),
        "temperatureUnit": text("overlayTemperatureUnit", "C"),
        "stats": settings.get("overlayStats").cloned().unwrap_or(json!([])),
        "position": text("overlayPosition", "top-left"),
        // The overlay renderer reads the fully-prefixed names; unprefixed keys
        // were silently ignored, so none of the appearance settings landed.
        "overlayBgEnabled": settings.get("overlayBgEnabled").cloned().unwrap_or(json!(false)),
        "overlayBgColor": text("overlayBgColor", "#000000"),
        "overlayBgOpacity": settings.get("overlayBgOpacity").cloned().unwrap_or(json!(0.5)),
        "overlayChipNames": settings.get("overlayChipNames").cloned().unwrap_or(json!(false)),
        "overlayPollMs": settings.get("overlayPollMs").cloned().unwrap_or(json!(600)),
        // Classic is the stock theme; a stored 'arc' is ignored at read time.
        "theme": "classic",
        "deviceKeys": settings.get("overlayDeviceKeys").cloned().unwrap_or(Value::Null),
        // Layout v2: the selected layout's rows reorder/position the fixed
        // HUD lines. Absent rows keep the legacy flat stack.
        "rows": broker.native_store.active_overlay_rows(),
    });
    if let Ok(args) = arc_power_tauri::backend::wire::encode_json(&json!([payload])) {
        let _ = app.emit_to(target, "arc-power:broker-event", json!({"channel":"overlay:settings","args":args}));
    }
}

fn refresh_native_overlay(app: &tauri::AppHandle, broker: &Broker, refresh_lanes: bool, reveal: bool) {
    if let Ok(Some(settings)) = broker.native_store.settings_store().load_settings_sync() {
        broker.rtss_osd.apply_settings(&settings, broker.native_store.active_overlay_rows());
        let uses_rtss = settings["overlayRenderer"].as_str() != Some("arcpower");
        let enabled = settings["overlayEnabled"].as_bool() == Some(true);
        let lanes = if uses_rtss && enabled {
            settings["overlayDeviceKeys"].as_array().cloned().unwrap_or_default()
        } else { Vec::new() };
        broker.telemetry.set_rtss_overlay_targets(app, &broker.native_store, lanes, refresh_lanes);
        if uses_rtss || !enabled {
            // Electron destroys the software HUD handle when the HUD is
            // disabled or RTSS owns the overlay, rather than keeping a hidden
            // WebView2 process tree resident.
            if let Some(window) = app.get_webview_window(NATIVE_OVERLAY_LABEL) { let _ = window.destroy(); }
        } else {
            // A live renderer/enable/layout change starts the software HUD.
            // Boot and renderer_ready keep it hidden until the explicit hotkey
            // toggle (M24), so a persisted master switch never pops it at start.
            let visible = app.get_webview_window(NATIVE_OVERLAY_LABEL)
                .is_some_and(|window| window.is_visible().unwrap_or(false));
            if reveal && !visible {
                native_overlay_toggle(app, broker);
            } else {
                native_overlay_apply_geometry(app, broker);
            }
        }
    }
    publish_native_overlay_settings(app, broker, "main");
    publish_native_overlay_settings(app, broker, NATIVE_OVERLAY_LABEL);
}

fn native_overlay_geometry(app: &tauri::AppHandle, broker: &Broker) -> (f64, f64, f64, f64) {
    let settings = broker.native_store.settings_store().load_settings_sync().ok().flatten()
        .unwrap_or_else(|| json!({}));
    let scale = settings.get("overlayScale").and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0).unwrap_or(1.0).clamp(0.5, 2.0);
    let position = settings.get("overlayPosition").and_then(Value::as_str).unwrap_or("top-left");
    let selection = crate::overlay_monitors::load();
    let monitor = crate::overlay_monitors::selected_monitor(app, selection.hud.as_deref())
        .or_else(|| app.get_webview_window("main")
            .and_then(|window| window.current_monitor().ok().flatten()))
        .or_else(|| app.primary_monitor().ok().flatten());
    let (origin_x, origin_y, area_w, area_h) = match monitor.as_ref() {
        Some(monitor) => {
            let work = monitor.work_area();
            (work.position.x as f64, work.position.y as f64, work.size.width as f64, work.size.height as f64)
        }
        None => (0.0, 0.0, 1920.0, 1080.0),
    };
    // The software HUD's grid was designed around the original 336 CSS px
    // surface. A 900 px window stretches its first column and pushes values
    // far away from their labels.
    let dpi = monitor.as_ref().map(|monitor| monitor.scale_factor()).unwrap_or(1.0);
    let configured = settings.get("overlayDeviceKeys").and_then(Value::as_array)
        .map(|keys| keys.len().max(1)).unwrap_or(1);
    let measured = broker.overlay_measured_devices.load(std::sync::atomic::Ordering::SeqCst);
    // The renderer reports the live monitored count after resolving the
    // inventory; stale or empty settings must not keep a multi-GPU HUD short.
    let gpu_count = if measured > 0 { measured.min(32) } else { configured };
    // The Arc Power panel sizes from the ordered section stack: section
    // heights (enabled stats + live GPU count) plus the row plan's gaps and
    // offsets. The renderer applies the same insets, so a reorder or a
    // translated row cannot clip.
    let rows = broker.native_store.active_overlay_rows();
    let (width_css, height_css) = arc_power_tauri::backend::overlay_layout::arcpower_window_size(
        settings.get("overlayStats"), rows.as_ref(), gpu_count, scale);
    let width = (width_css * dpi).min(area_w - 16.0).max(200.0);
    let height = (height_css * dpi).min(area_h - 16.0).max(120.0);
    let margin = 8.0 * dpi;
    let x = if position.ends_with("right") { origin_x + area_w - width - margin } else { origin_x + margin };
    let y = if position.starts_with("bottom") { origin_y + area_h - height - margin } else { origin_y + margin };
    (x, y, width, height)
}

/// Apply the persisted overlay geometry to a live overlay window.
fn native_overlay_apply_geometry(app: &tauri::AppHandle, broker: &Broker) {
    let Some(window) = app.get_webview_window(NATIVE_OVERLAY_LABEL) else {
        eprintln!("[overlay] geometry requested but no overlay window exists");
        return;
    };
    let (x, y, width, height) = native_overlay_geometry(app, broker);
    eprintln!("[overlay] applying geometry x={x} y={y} w={width} h={height}");
    let _ = window.set_position(tauri::Position::Physical(tauri::PhysicalPosition { x: x as i32, y: y as i32 }));
    let _ = window.set_size(tauri::Size::Physical(tauri::PhysicalSize { width: width as u32, height: height as u32 }));
}

/// Show/hide the host-owned Arc Power overlay window. The role document is the
/// same one Electron used, so the renderer contract is unchanged.
fn native_overlay_toggle(app: &tauri::AppHandle, broker: &Broker) {
    if !broker.native_store.settings_store().load_settings_sync().ok().flatten()
        .is_some_and(|settings| settings["overlayEnabled"].as_bool() == Some(true)) { return; }
    let (x, y, width, height) = native_overlay_geometry(app, broker);
    if let Some(window) = app.get_webview_window(NATIVE_OVERLAY_LABEL) {
        native_overlay_apply_geometry(app, broker);
        publish_native_overlay_settings(app, broker, NATIVE_OVERLAY_LABEL);
        if window.is_visible().unwrap_or(false) { let _ = window.hide(); }
        else { let _ = window.show(); }
        return;
    }
    if let Err(error) = create_auxiliary_window(app, NATIVE_OVERLAY_LABEL, "overlay", x, y, width, height, None) {
        eprintln!("[overlay] could not create native window: {error}");
        return;
    }
    if let Some(window) = app.get_webview_window(NATIVE_OVERLAY_LABEL) {
        native_overlay_apply_geometry(app, broker);
        let _ = window.show();
    }
}

const RECORDING_TOAST_LABEL: &str = "recording-toast-1000001";
static LAST_RECORDING_TOAST: Mutex<u64> = Mutex::new(0);
static PENDING_RECORDING_TOAST: Mutex<Option<Value>> = Mutex::new(None);

pub(crate) fn flush_pending_recording_toast(app: &tauri::AppHandle) {
    let pending = PENDING_RECORDING_TOAST.lock().ok().and_then(|mut value| value.take());
    if let Some(payload) = pending {
        if let Ok(args) = arc_power_tauri::backend::wire::encode_json(&json!([payload])) {
            let _ = app.emit_to(RECORDING_TOAST_LABEL, "arc-power:broker-event",
                json!({"channel":"recording:notification","args":args}));
            if let Some(window) = app.get_webview_window(RECORDING_TOAST_LABEL) { let _ = window.show(); }
        }
    }
}

/// Show one recording notification in a host-owned toast WebView. The window is
/// created lazily and destroyed after the notification expires so a single
/// toast does not leave a resident WebView process behind.
fn native_recording_toast(app: &tauri::AppHandle, broker: &Arc<Broker>, notification: Value) {
    if broker.mock_mode || !arc_power_tauri::backend::arc_sleep_system::host_elevated() { return; }
    let settings = broker.native_store.settings_store().load_settings_sync().ok().flatten();
    let enabled = settings.as_ref()
        .and_then(|value| value.get("recordingToastsEnabled"))
        .and_then(Value::as_bool) == Some(true);
    let always_show = notification["always"].as_bool() == Some(true);
    if !enabled && !always_show { return; }

    let variant = match notification["variant"].as_str() {
        Some("error") => "error", Some("info") => "info", _ => "success",
    };
    let title = notification["title"].as_str().unwrap_or("Arc Power").chars().take(120).collect::<String>();
    let message = notification["message"].as_str().unwrap_or("").chars().take(360).collect::<String>();
    let duration = notification["durationMs"].as_u64()
        .unwrap_or(4200).clamp(1600, 12000);
    let payload = json!({
        "variant": variant,
        "title": if title.trim().is_empty() { "Arc Power" } else { title.trim() },
        "message": message.trim(),
        "durationMs": duration,
    });

    let (x, y) = match app.primary_monitor() {
        Ok(Some(monitor)) => {
            let work = monitor.work_area();
            (work.position.x as f64 + work.size.width as f64 - 390.0 - 22.0,
             work.position.y as f64 + work.size.height as f64 - 88.0 - 22.0)
        }
        _ => (1600.0, 900.0),
    };
    if app.get_webview_window(RECORDING_TOAST_LABEL).is_none() {
        let theme = settings.as_ref().and_then(|value| value.get("theme")).and_then(Value::as_str);
        if let Err(error) = create_auxiliary_window(app, RECORDING_TOAST_LABEL, "recording-toast",
            x, y, 390.0, 88.0, theme) {
            eprintln!("[recording-toast] could not create window: {error}");
            return;
        }
    }
    let token = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_nanos() as u64).unwrap_or(0);
    if let Ok(mut last) = LAST_RECORDING_TOAST.lock() { *last = token; }
    // A newly created WebView is not listening yet. Keep the notification until
    // its renderer_ready flushes it, with a delayed emit as a second path.
    if let Ok(mut pending) = PENDING_RECORDING_TOAST.lock() { *pending = Some(payload.clone()); }

    // The WebView may still be loading; a short delayed emit covers both the
    // just-created and already-live window cases.
    let emit_app = app.clone();
    let emit_payload = payload.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(180));
        if let Ok(args) = arc_power_tauri::backend::wire::encode_json(&json!([emit_payload])) {
            let _ = emit_app.emit_to(RECORDING_TOAST_LABEL, "arc-power:broker-event",
                json!({"channel":"recording:notification","args":args}));
            if let Some(window) = emit_app.get_webview_window(RECORDING_TOAST_LABEL) { let _ = window.show(); }
        }
    });
    let hide_app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(duration));
        let current = LAST_RECORDING_TOAST.lock().map(|value| *value).unwrap_or(0);
        if current == token {
            if let Some(window) = hide_app.get_webview_window(RECORDING_TOAST_LABEL) {
                let _ = window.destroy();
            }
        }
    });
}

/// The persisted start-at-boot intent of a decoded settings document. Absent
/// or non-boolean values are "not enabled"; the boot path never applies on a
/// missing key.
fn boot_intent_enabled(settings: &Value) -> bool {
    settings.get("ocOnBoot").and_then(Value::as_bool) == Some(true)
}

/// The documents the native apply coordinator reads before it plans anything.
enum BootApplyDocuments {
    Ready { settings: Value, profiles: Vec<Value> },
    /// Boot intent forbids the apply; the `Disabled` report is published.
    Disabled,
    /// A document could not be read; the failure report is published.
    Failed,
}

/// Read the settings and profiles the coordinator applies from, and honour the
/// persisted `ocOnBoot` intent on the boot path. Both reads decode through
/// `native_store_json`; reading the wire envelope instead made the intent
/// invisible and every native boot apply report `Disabled`.
fn boot_apply_documents(
    store: &arc_power_tauri::backend::native_store::NativeStore,
    label: &str,
    require_oc_on_boot: bool,
) -> BootApplyDocuments {
    use arc_power_tauri::backend::host_apply::{BootApplyReport, BootApplyStatus};
    let settings = match native_store_json(store, "load-settings") {
        Ok(settings) => settings,
        Err(error) => {
            eprintln!("[{label}] settings unavailable: {error}");
            if require_oc_on_boot {
                set_boot_apply_failure(BootApplyStatus::StoreFailure, error);
            }
            return BootApplyDocuments::Failed;
        }
    };
    // The boot path only applies when the user configured start-at-boot. With
    // no intent there is nothing to write and the broker applies nothing either.
    if require_oc_on_boot && !boot_intent_enabled(&settings) {
        boot_diagnostic_phase("intent-disabled");
        set_boot_apply_report(BootApplyReport::new(
            BootApplyStatus::Disabled,
            true,
            "Overclocking on boot is disabled",
        ));
        return BootApplyDocuments::Disabled;
    }
    if require_oc_on_boot { boot_diagnostic_phase("intent-enabled"); }
    let profiles = match native_store_json(store, "load-profiles")
        .and_then(|value| value.as_array().cloned()
            .ok_or_else(|| "Profiles document is not an array".to_owned()))
    {
        Ok(profiles) => profiles,
        Err(error) => {
            eprintln!("[{label}] {error}");
            if require_oc_on_boot {
                set_boot_apply_failure(BootApplyStatus::StoreFailure, error);
            }
            return BootApplyDocuments::Failed;
        }
    };
    BootApplyDocuments::Ready { settings, profiles }
}

/// Native "Apply active profile" coordinator shared by the tray and boot paths.
/// Planning every entry before any setter is crucial: if one active GPU cannot
/// be proved natively, the WHOLE action stays broker-owned instead of applying
/// some profiles twice. Boot additionally honours the `ocOnBoot` intent.
/// Returns `true` only when the native host owned the complete action.
fn host_profile_apply(
    broker: &Arc<Broker>,
    app: &tauri::AppHandle,
    label: &str,
    require_oc_on_boot: bool,
    only: Option<&str>,
) -> bool {
    use arc_power_tauri::backend::host_apply::{
        boot_apply_entry_report, boot_inventory_with_retry, boot_targets_with_retry, boot_target_failure_report, boot_snapshot_unchanged, execute_host_apply_batch, execute_host_profile_apply, host_delegate_reason,
        plan_host_apply_batch, plan_host_profile, BootApplyEntryStatus, BootApplyStatus,
        HostApplyBatchRequest, HostApplyOutcome, HostApplyReads, HostCapabilities, HostTarget, BootInventoryFailure, BootTargetReadinessFailure,
    };
    let cancelled = || require_oc_on_boot && broker.closing.load(std::sync::atomic::Ordering::SeqCst);
    if cancelled() {
        set_boot_apply_report(arc_power_tauri::backend::host_apply::BootApplyReport::cancelled());
        return true;
    }
    let active_invocation = match begin_active_invocation(broker) {
        Ok(guard) => guard,
        // Another apply owns the shared route. Consume this click rather than
        // relaying it to the broker, whose Electron apply would race the owner.
        Err(error) => {
            eprintln!("[{label}] ignored while another apply is active: {error}");
            if require_oc_on_boot {
                set_boot_apply_failure(BootApplyStatus::Failed, error);
            }
            return true;
        }
    };
    let host = host_apply_host(
        broker.mock_mode,
        arc_power_tauri::backend::arc_sleep_system::host_elevated(),
    );
    if let Some(reason) = host_delegate_reason(host) {
        eprintln!("[{label}] delegated: {reason}");
        if require_oc_on_boot {
            set_boot_apply_failure(BootApplyStatus::Failed, reason);
        }
        return false;
    }
    let store = broker.native_store.clone();
    let (settings, profiles) = match boot_apply_documents(&store, label, require_oc_on_boot) {
        BootApplyDocuments::Ready { settings, profiles } => (settings, profiles),
        BootApplyDocuments::Disabled => return true,
        BootApplyDocuments::Failed => return false,
    };
    let entries: Vec<Value> = match only {
        Some(id) => match arc_power_tauri::backend::profile_store::profile_apply_entry(&settings, &profiles, id) {
            Some(entry) => vec![entry],
            None => {
                eprintln!("[{label}] profile '{id}' is no longer available");
                return true;
            }
        },
        None => arc_power_tauri::backend::profile_store::active_profile_entries(&settings, &profiles),
    };
    if entries.is_empty() {
        if require_oc_on_boot {
            set_boot_apply_report(arc_power_tauri::backend::host_apply::BootApplyReport::new(
                BootApplyStatus::NoActiveEntries,
                true,
                "No active profiles are configured for boot apply",
            ));
        }
        return true;
    }
    if require_oc_on_boot { boot_diagnostic_phase("active-targets-found"); }
    let requests: Vec<HostApplyBatchRequest> = entries.iter().map(|entry| {
        let device_key = entry["deviceKey"].as_str().unwrap_or_default();
        HostApplyBatchRequest {
            profile_id: entry["profileId"].as_str().unwrap_or_default().to_owned(),
            device_key: (!device_key.is_empty()).then(|| device_key.to_owned()),
        }
    }).collect();
    // Never repeat preflight after a capability read: native-only capability
    // fallback may run a reversible fan probe. Tray remains one-shot.
    let attempts = if require_oc_on_boot { 5 } else { 1 };
    let sleep = || {
            for _ in 0..10 {
                if cancelled() { break; }
                std::thread::sleep(Duration::from_millis(100));
            }
    };
    let inventory = if require_oc_on_boot {
        boot_targets_with_retry(&requests, &settings, &profiles, attempts,
            arc_power_tauri::backend::gpu_devices::list_devices_merged, sleep, cancelled)
    } else {
        boot_inventory_with_retry(attempts, arc_power_tauri::backend::gpu_devices::list_devices_merged, sleep, cancelled)
            .map_err(|error| match error {
                BootInventoryFailure::Cancelled => BootTargetReadinessFailure::Cancelled,
                BootInventoryFailure::Unavailable => BootTargetReadinessFailure::Unavailable,
            })
    };
    let inventory = match inventory {
        Ok(inventory) => inventory,
        Err(BootTargetReadinessFailure::Cancelled) => {
            set_boot_apply_report(arc_power_tauri::backend::host_apply::BootApplyReport::cancelled());
            return true;
        }
        Err(BootTargetReadinessFailure::Target { index, failure }) => {
            if require_oc_on_boot { boot_diagnostic_phase("target-blocked"); }
            eprintln!("[{label}] target readiness exhausted: {}", failure.reason());
            set_boot_apply_report(boot_target_failure_report(&requests, index, &failure));
            return false;
        }
        Err(BootTargetReadinessFailure::Unavailable) => {
        if require_oc_on_boot { boot_diagnostic_phase("targets-unavailable"); }
        let detail = format!("Native GPU inventory was empty or unavailable after {attempts} attempt(s)");
        eprintln!("[{label}] {detail}");
        if require_oc_on_boot {
            set_boot_apply_failure(BootApplyStatus::InventoryFailure, detail);
        }
        return false;
        }
    };
    if require_oc_on_boot { boot_diagnostic_phase("targets-ready"); }
    if cancelled() {
        set_boot_apply_report(arc_power_tauri::backend::host_apply::BootApplyReport::cancelled());
        return true;
    }
    if require_oc_on_boot {
        // Reload after the wait and before *any* capability/preflight work. Do
        // not delegate a stale or unreadable attempt to a second owner. These
        // reads are not atomic with independent later store writers.
        let current = native_store_json(&store, "load-settings").and_then(|current_settings| {
            native_store_json(&store, "load-profiles").and_then(|value| {
                value.as_array().cloned().map(|profiles| (current_settings, profiles))
                    .ok_or_else(|| "Profiles document is not an array".to_owned())
            })
        });
        match current {
            Ok((current_settings, current_profiles)) if boot_snapshot_unchanged(
                &settings, &profiles, &current_settings, &current_profiles,
            ) => {}
            Ok(_) => {
                boot_diagnostic_phase("snapshot-changed");
                set_boot_apply_failure(BootApplyStatus::PreflightBlocked,
                    "Boot settings or active profiles changed while waiting for GPU readiness; apply was skipped".to_owned());
                return true;
            }
            Err(error) => {
                set_boot_apply_failure(BootApplyStatus::StoreFailure,
                    format!("Could not revalidate boot settings and profiles: {error}"));
                return true;
            }
        }
    }
    let (legacy_power, legacy_temp) = arc_power_tauri::backend::legacy_igcl::capability();
    let capabilities = HostCapabilities {
        extended: legacy_power || legacy_temp,
        sysman_power_limits: arc_power_tauri::backend::sysman::SysmanSession::load().is_ok(),
    };
    let caps = |target: &HostTarget| -> Option<Value> {
        if cancelled() { return None; }
        let encoded = arc_power_tauri::backend::wire::encode_json(&json!([target.device_id])).ok()?;
        let result = arc_power_tauri::backend::services::invoke(
            "get-capabilities", &encoded,
            arc_power_tauri::backend::services::ServiceContext {
                build_kind: broker.build_kind,
                mock_mode: broker.mock_mode,
                store: &store,
            },
        )?.ok()?;
        arc_power_tauri::backend::wire::decode(&result).ok()?.into_json().ok()
    };

    if require_oc_on_boot { boot_diagnostic_phase("preflight-started"); }
    let diagnostic_index = std::cell::Cell::new(0usize);
    let batch = plan_host_apply_batch(&requests, |request| {
        let reads = HostApplyReads {
            settings: &|| Ok(settings.clone()),
            profiles: &|| Ok(profiles.clone()),
            inventory: &|| inventory.clone(),
            caps: &caps,
            capabilities,
        };
        let outcome = plan_host_profile(host, &request.profile_id, request.device_key.as_deref(), &reads);
        if require_oc_on_boot {
            let index = diagnostic_index.get();
            diagnostic_index.set(index + 1);
            match &outcome {
                HostApplyOutcome::Planned(plan) => boot_diagnostic_controls(index, &plan.refused_per_control),
                HostApplyOutcome::Refused { per_control, .. } => boot_diagnostic_controls(index, per_control),
                _ => {}
            }
        }
        outcome
    });
    if cancelled() {
        let mut report = batch.report;
        report.cancel();
        set_boot_apply_report(report);
        return true;
    }
    if batch.report.status == BootApplyStatus::PreflightBlocked {
        if let Some(blocker) = batch.report.blocker.as_ref() {
            eprintln!(
                "[{label}] profile '{}' was not preflighted: {}",
                blocker.profile_id, blocker.reason
            );
        }
        if require_oc_on_boot {
            set_boot_apply_report(batch.report);
        }
        return false;
    }
    if batch.report.status != BootApplyStatus::Applying {
        if require_oc_on_boot {
            set_boot_apply_report(batch.report);
        }
        return true;
    }
    if require_oc_on_boot {
        set_boot_apply_report(batch.report.clone());
    }

    // Execute off the host event loop: capability reads and GPU writes are slow,
    // and the loop still has to tick Arc Sleep and route telemetry. The active
    // invocation guard moves into the worker so it stays owned until the last
    // profile finishes.
    let exec_broker = broker.clone();
    let exec_app = app.clone();
    let mark_selected_active = only.is_some();
    let thread_name = format!("arc-{label}");
    let log_label = label.to_owned();
    let spawned = std::thread::Builder::new().name(thread_name).spawn(move || {
        let mut report_guard = require_oc_on_boot.then(BootApplyReportWorkerGuard::new);
        let _active_invocation = active_invocation;
        let skipped = std::cell::Cell::new(false);
        let all_planned = execute_host_apply_batch(
            &batch,
            |index, _entry| {
                skipped.set(require_oc_on_boot && exec_broker.closing.load(std::sync::atomic::Ordering::SeqCst));
                if skipped.get() {
                    return HostApplyOutcome::delegate("Native boot apply cancelled during shutdown");
                }
                if require_oc_on_boot {
                    update_boot_apply_report(|report| {
                        if let Some(entry) = report.entries.get_mut(index) {
                            entry.status = BootApplyEntryStatus::Applying;
                            entry.category = Some("applying".into());
                            entry.reason = None;
                        }
                    });
                }
                execute_host_profile_apply(
                    _entry.outcome.clone(),
                    |plan| {
                        let execution = run_host_profile_plan(&exec_broker, plan);
                        if require_oc_on_boot {
                            if let Ok(arc_power_tauri::backend::host_apply::HostApplyExecution::Replied(reply)) = &execution {
                                if let Some(result) = reply.get("result") { boot_diagnostic_result(index, result); }
                            }
                        }
                        execution
                    },
                )
            },
            |index, entry, outcome| {
                if require_oc_on_boot {
                    if skipped.get() { return; }
                    let entry_report = boot_apply_entry_report(entry, outcome);
                    update_boot_apply_report(|report| {
                        if let Some(item) = report.entries.get_mut(index) {
                            *item = entry_report;
                        }
                    });
                }

                let (device_id, device_key, plan_had_refusals) = match &entry.outcome {
                    HostApplyOutcome::Planned(plan) => (
                        plan.target.device_id,
                        plan.target.device_key.clone(),
                        plan.refused_per_control.as_object().is_some_and(|map| !map.is_empty()),
                    ),
                    _ => (0, String::new(), false),
                };
                match outcome {
                    HostApplyOutcome::Applied { state, .. }
                    | HostApplyOutcome::AlreadyApplied { state, .. } => {
                        if mark_selected_active {
                            if let Err(error) = persist_tray_profile_activation_after_apply(
                                &exec_app,
                                &exec_broker,
                                outcome,
                                plan_had_refusals,
                                &entry.profile_id,
                                &device_key,
                            ) {
                                eprintln!("[{log_label}] profile applied but active status could not be saved: {error}");
                            }
                        }
                        // The renderer bridge only listens on this envelope and
                        // decodes `args` through the tagged wire codec; a raw array
                        // makes decodeWire throw before onStateUpdated runs.
                        let args = arc_power_tauri::backend::wire::encode_json(&json!([{
                            "deviceId": device_id, "deviceKey": device_key, "state": state,
                        }])).unwrap_or_else(|_| json!({"t":"array","v":[]}));
                        let _ = exec_app.emit_to("main", "arc-power:broker-event", json!({
                            "channel": "device:state-updated",
                            "args": args,
                        }));
                    }
                    other => {
                        eprintln!(
                            "[{log_label}] profile '{}' did not apply: {other:?}",
                            entry.profile_id
                        );
                    }
                }
            },
        );
        if require_oc_on_boot {
            update_boot_apply_report(|report| {
                if exec_broker.closing.load(std::sync::atomic::Ordering::SeqCst) {
                    report.cancel();
                } else {
                    report.finish_execution(all_planned);
                }
            });
        }
        if let Some(guard) = report_guard.as_mut() {
            guard.disarm();
        }
    });
    match spawned {
        Ok(_) => true,
        Err(error) => {
            eprintln!("[{label}] executor could not start: {error}");
            if require_oc_on_boot {
                update_boot_apply_report(|report| {
                    report.status = BootApplyStatus::Failed;
                    report.ok = false;
                    report.detail = format!("Native boot apply executor could not start: {error}");
                    for entry in &mut report.entries {
                        entry.status = BootApplyEntryStatus::NotAttempted;
                        entry.category = None;
                        entry.reason = None;
                    }
                });
            }
            false
        }
    }
}

/// Run one tray profile-apply dispatch and always re-derive the tray from the
/// persisted store afterwards, whichever way the dispatch ended: applied,
/// refused, ignored while another apply owns the route, or delegated to the
/// broker. Windows `CheckMenuItem` flips its own check when the item is
/// activated - `muda` toggles the state before it emits `MenuEvent` - so the
/// gutter is optimistic and cannot be trusted after a click. Rebuilding from
/// settings is what makes a refused apply restore the checkmark: none of the
/// synchronous refusal paths persist a new active set, so they leave the store
/// describing the previous state. The apply itself may finish later on its
/// worker thread, which rebuilds again after it persists.
fn dispatch_tray_profile_apply(
    profile_id: &str,
    apply: impl FnOnce(&str) -> bool,
    refresh: impl FnOnce(),
) -> bool {
    let owned = apply(profile_id);
    // Refresh after the dispatch returns, so the rebuild observes whatever the
    // apply persisted rather than the widget's click-time guess.
    refresh();
    owned
}

/// Tray "Apply active profile" - always applies every active entry.
fn host_tray_apply(broker: &Arc<Broker>, app: &tauri::AppHandle) -> bool {
    host_profile_apply(broker, app, "tray-apply", false, None)
}

/// Tray "Apply <profile>" - applies exactly one saved profile.
fn host_tray_apply_profile_id(broker: &Arc<Broker>, app: &tauri::AppHandle, profile_id: &str) -> bool {
    host_profile_apply(broker, app, "tray-apply-profile", false, Some(profile_id))
}

/// Tray recording / Instant Replay toggles route through the native recording
/// hub so a hidden main window is never required.
fn tray_toggle_recording(broker: &Arc<Broker>, mode: &str) {
    use arc_power_tauri::backend::wire;
    let Some(state) = broker.recording.try_latest_state() else {
        eprintln!("[tray] skipped {mode} toggle because recording state is busy");
        return;
    };
    let Some(active) = tray::recording_mode_active(&state, mode) else {
        eprintln!("[tray] skipped {mode} toggle because recording state is incomplete");
        return;
    };
    let (channel, args) = if active {
        ("recording-stop", json!([mode]))
    } else {
        (if mode == "replay" { "recording-replay-start" } else { "recording-start" }, json!([]))
    };
    let encoded = match wire::encode_json(&args) {
        Ok(encoded) => encoded,
        Err(error) => {
            eprintln!("[tray] could not encode {mode} toggle: {error}");
            return;
        }
    };
    match broker.recording.handle(channel, &encoded) {
        Some(Ok(_)) => {}
        Some(Err(error)) => eprintln!("[tray] {mode} toggle failed: {error}"),
        None => eprintln!("[tray] recording service declined {mode} toggle"),
    }
}

/// Boot apply - honours `ocOnBoot`, uses the same exactly-once coordinator as
/// the tray, and owns the whole action or none of it.
fn host_boot_apply(broker: &Arc<Broker>, app: &tauri::AppHandle) -> bool {
    let mut report_guard = BootApplyReportWorkerGuard::new();
    if let Err(error) = broker.wait_channel_ready("apply-settings") {
        eprintln!("[boot-apply] broker apply channel unavailable: {error}");
        set_boot_apply_failure(
            arc_power_tauri::backend::host_apply::BootApplyStatus::Failed,
            format!("Broker apply channel unavailable: {error}"),
        );
        report_guard.disarm();
        return false;
    }
    boot_diagnostic_phase("broker-ready");
    let result = host_profile_apply(broker, app, "boot-apply", true, None);
    // The apply worker owns the report after it has been launched.
    report_guard.disarm();
    result
}

fn handle_native_tray_rebuild(
    channel: &str,
    mock_mode: bool,
    rebuild: impl FnOnce() -> Result<Value, String>,
) -> Option<Result<Value, String>> {
    if channel != "tray-rebuild" { return None; }
    if mock_mode {
        // No tray is created in mock runs, so a rebuild is an explicit no-op
        // success instead of touching tray state that does not exist.
        return Some(Ok(json!({"ok":true})));
    }
    Some(rebuild())
}

/// In a native-only build an apply shape no native seam claimed has no
/// compatibility handler to take it. Name the refusal instead of leaking the
/// broker transport error; a build with a broker keeps the existing route.
fn unclaimed_apply_refusal(channel: &str, role: &str, has_compatibility_writer: bool) -> Option<&'static str> {
    (role == "main" && channel == "apply-settings" && !has_compatibility_writer)
        .then_some("This control is not supported by this build; no GPU settings were written.")
}

#[tauri::command]
async fn bridge_invoke(window: tauri::WebviewWindow, state: tauri::State<'_, Arc<Broker>>, channel: String, args: Value) -> Reply {
    authorize(&window)?;
    let broker = state.inner().clone();
    let target = window.label().to_owned();
    let role = roles::role(&target).ok_or("Unknown native window role")?;
    let allowed = if role == "main" { broker.permitted.contains(&channel) }
        else { broker.role_channels.get(role).is_some_and(|channels| channels.contains(&channel)) };
    if !allowed { return Err("Channel is not authorized for this window role".into()); }
    if channel == "tray-menu-command" {
        // Role channels already forbid main window access in practice; this
        // explicit guard keeps the menu's private surface private even if a
        // future role gains the channel name.
        if role != "tray-menu" {
            return Err("Tray menu commands are restricted to the tray menu window".into());
        }
        let payload = match arc_power_tauri::backend::wire::decode(&args)? {
            arc_power_tauri::backend::wire::WireValue::Array(mut items) => items.drain(..)
                .next().ok_or("tray-menu-command expects one payload")?.into_json()?,
            _ => return Err("tray-menu-command expects one payload".into()),
        };
        return tray_menu::command(window.app_handle(), &broker, &payload)
            .and_then(|value| arc_power_tauri::backend::wire::encode_json(&value));
    }
    if role == "main" && channel == "profiles-activate-snapshot" {
        // This channel is always native-owned, including refusal. Never hand an
        // unchecked activation to the compatibility broker.
        let broker = broker.clone();
        let app = window.app_handle().clone();
        return tauri::async_runtime::spawn_blocking(move || {
            use arc_power_tauri::backend::{settings_patch, wire};
            let input = wire::decode(&args)?.into_json()?;
            let items = input.as_array().filter(|items| items.len() == 3)
                .ok_or("profiles-activate-snapshot expects snapshot, device id and key")?;
            let id = items[1].as_u64().ok_or("invalid device id")?;
            let key = items[2].as_str().ok_or("invalid device key")?;
            // The activation mapping is native-owned. The profile snapshot,
            // its device key and the canonical inventory are validated below.
            // A compatibility writer may still apply other channels, but its
            // presence does not make a valid snapshot mapping unsupported.
            let unsupported = broker.mock_mode
                || !arc_power_tauri::backend::arc_sleep_system::host_elevated();
            let inventory = if unsupported { Value::Null } else {
                arc_power_tauri::backend::gpu_devices::list_devices_merged()
            };
            let rows = inventory.as_array().map(Vec::as_slice).unwrap_or(&[]);
            // The divergence guard needs the live curve and the selected
            // device's VF frequency step, not the renderer's apply reply; read
            // both natively before any active-map write.
            let activation = if unsupported { None } else {
                arc_power_tauri::backend::services::vf_activation_snapshot_for_key(key)
            };
            let live = activation.as_ref().map(|snapshot| snapshot.live.clone()).unwrap_or(Value::Null);
            let step_mhz = activation.as_ref().and_then(|snapshot| snapshot.step_mhz).unwrap_or(10.0);
            let reply = settings_patch::snapshot_activation_reply(&broker.native_store, &items[0], id, key,
                broker.build_kind, unsupported, rows, &live, step_mhz);
            // The activation has released SAVE_QUEUE and profile mutation by
            // this point. A committed registration failure still needs the
            // cache and tray to observe the persisted active mapping.
            settings_patch::publish_snapshot_activation_commit(&reply,
                || push_settings_cache(&broker),
                || { let _ = tray::rebuild(&app, &broker.native_store); });
            wire::encode_json(&reply)
        }).await.map_err(|error| error.to_string())?;
    }
    if role == "main" && channel == "boot-apply-outcome" {
        match boot_apply_outcome_route(broker.native_boot_apply_owner, broker.mock_mode) {
            BootApplyOutcomeRoute::NativeReport => {
                // The report store is put into `starting` before the detached
                // boot worker is launched. Wait off the async runtime thread so
                // the one-shot renderer fetch reliably receives a terminal
                // report rather than racing an in-progress snapshot.
                let report = tauri::async_runtime::spawn_blocking(|| {
                    boot_apply_report_store()
                        .wait_for_terminal()
                        .and_then(|report| serde_json::to_value(report).ok())
                        .unwrap_or(Value::Null)
                })
                .await
                .map_err(|error| error.to_string())?;
                return arc_power_tauri::backend::wire::encode_json(&report);
            }
            BootApplyOutcomeRoute::NoReport => {
                return arc_power_tauri::backend::wire::encode_json(&Value::Null);
            }
        }
    }
    if role == "splash" && !broker.mock_mode
        && matches!(channel.as_str(), "splash:update-choice" | "splash:update-now") {
        let app = window.app_handle().clone();
        let broker = broker.clone();
        return tauri::async_runtime::spawn_blocking(move || {
            apply_native_startup_update_choice(&app, &broker, &channel, &args)
        }).await.map_err(|error| error.to_string())?;
    }
    if role == "main" && !broker.mock_mode && channel == "app:clear-cache-restart" {
        let app = window.app_handle().clone();
        let broker = broker.clone();
        return tauri::async_runtime::spawn_blocking(move || clear_cache_and_relaunch(&app, &broker, &args))
            .await.map_err(|error| error.to_string())?;
    }
    if role == "main" && !broker.mock_mode && channel == "app:maintenance-restart" {
        let app = window.app_handle().clone();
        let broker = broker.clone();
        return tauri::async_runtime::spawn_blocking(move || maintenance_and_relaunch(&app, &broker, &args))
            .await.map_err(|error| error.to_string())?;
    }
    if role == "main" && !broker.mock_mode && channel == "monitors:list" {
        return arc_power_tauri::backend::wire::encode_json(
            &crate::overlay_monitors::monitor_rows(window.app_handle()));
    }
    if role == "main" && !broker.mock_mode && channel == "overlay-monitors:get" {
        return arc_power_tauri::backend::wire::encode_json(&json!(crate::overlay_monitors::load()));
    }
    if role == "main" && !broker.mock_mode && channel == "overlay-monitors:set" {
        let value = match arc_power_tauri::backend::wire::decode(&args)? {
            arc_power_tauri::backend::wire::WireValue::Array(items) => items.into_iter().next()
                .ok_or("overlay-monitors:set expects one selection")?.into_json()?,
            _ => return Err("overlay-monitors:set expects one selection".into()),
        };
        let selection: crate::overlay_monitors::MonitorSelection = serde_json::from_value(value)
            .map_err(|error| format!("Invalid overlay monitor selection: {error}"))?;
        crate::overlay_monitors::save(&selection)?;
        if window.app_handle().get_webview_window(NATIVE_OVERLAY_LABEL).is_some() {
            native_overlay_apply_geometry(window.app_handle(), &broker);
        }
        if let Some(hub) = broker.advanced_overlay.as_ref() { hub.reposition(); }
        return arc_power_tauri::backend::wire::encode_json(&json!({"ok": true}));
    }
    let active_invocation = if broker.mock_mode { None } else {
        Some(begin_active_invocation(&broker)?)
    };
    let broker_target = broker_forward_target(role, &target, broker.mock_mode);
    if native_fps_poll_owned(&role, &channel, broker.mock_mode) {
        // The native provider chain (RTSS -> PresentMon sidecar -> null) owns
        // the foreground FPS/frametime rows for the main window and the
        // software HUD. The poll runs on the blocking pool so a lazy sidecar
        // spawn never sits on the async runtime thread.
        let provider = broker.fps_provider.clone();
        return tauri::async_runtime::spawn_blocking(move || {
            arc_power_tauri::backend::wire::encode_json(&provider.foreground_metrics())
        }).await.map_err(|error| error.to_string())?;
    }
    if role == "main" && channel == "tuning-recovery-transaction" {
        // Native-owned INCLUDING refusal: this channel never falls through to
        // the compatibility broker, in mock mode or on any malformed request.
        use arc_power_tauri::backend::recovery_transaction as transaction;
        let args_json = arc_power_tauri::backend::wire::decode(&args)?.into_json()?;
        let items = args_json
            .as_array()
            .filter(|items| items.len() == 2)
            .ok_or("tuning-recovery-transaction expects a device id and a request")?;
        let device_id = items[0]
            .as_u64()
            .ok_or("tuning-recovery-transaction: invalid device id")?;
        let parsed = transaction::RecoveryRequest::parse(&items[1]);
        if broker.mock_mode {
            // Refuse before any inventory read or GPU access.
            let reply = match parsed {
                Ok(_) => transaction::RecoveryReply::refused(
                    Some(transaction::RecoveryCode::Mock),
                    "The recovery transaction is not available in mock mode.",
                ),
                Err(error) => transaction::RecoveryReply::refused(None, error),
            };
            return arc_power_tauri::backend::wire::encode_json(&reply.to_json());
        }
        let request = parsed.map_err(|error| format!("tuning-recovery-transaction: {error}"))?;
        let broker = broker.clone();
        let app = window.app_handle().clone();
        let active_invocation = active_invocation;
        return tauri::async_runtime::spawn_blocking(move || {
            let session = match admit_recovery(
                &broker,
                arc_power_tauri::backend::stability_runtime::RecoveryOwner::InteractiveReset,
            ) {
                Ok(session) => session,
                Err(error) => {
                    return arc_power_tauri::backend::wire::encode_json(
                        &transaction::RecoveryReply::refused(
                            Some(transaction::RecoveryCode::Busy),
                            format!("tuning-recovery-transaction: {error}"),
                        )
                        .to_json(),
                    );
                }
            };
            let worker_broker = broker.clone();
            let worker_app = app.clone();
            let reply = transaction::run_bounded(
                Duration::from_millis(transaction::RECOVERY_TRANSACTION_DEADLINE_MS),
                move || {
                    // The invocation guard lives with the worker, not the
                    // caller: a timed-out recovery still owns it until its
                    // decision is durable, so maintenance cannot restart the
                    // host under a live GPU write.
                    let _active_invocation = active_invocation;
                    execute_recovery_transaction(
                        &worker_broker,
                        &worker_app,
                        device_id,
                        &request,
                        session,
                    )
                },
            );
            arc_power_tauri::backend::wire::encode_json(&reply.to_json())
        })
        .await
        .map_err(|error| error.to_string())?;
    }
    if role == "main" && !broker.mock_mode && channel == "reset-to-defaults" {
        let args_json = arc_power_tauri::backend::wire::decode(&args)?.into_json()?;
        let device_id = args_json.as_array()
            .and_then(|items| items.first())
            .and_then(Value::as_u64)
            .ok_or("reset-to-defaults expects one device id")?;
        // One admission: a refused admit means a run or another recovery owns
        // the GPU. Nothing is written and the button reports busy.
        let result = match admit_recovery(&broker,
            arc_power_tauri::backend::stability_runtime::RecoveryOwner::InteractiveReset) {
            Ok(session) => native_reset_to_defaults(&broker, device_id, &session),
            Err(error) => Err(format!("reset-to-defaults: {error}")),
        };
        return result.and_then(|value| arc_power_tauri::backend::wire::encode_json(&value));
    }
    if role == "main" && !broker.mock_mode && channel == "apply-settings"
        && arc_power_tauri::backend::arc_sleep_system::host_elevated() {
        if let Ok(Some(request)) = arc_power_tauri::backend::services::native_temperature_apply_candidate(&args) {
            // The private broker lease holds the compatibility apply FIFO and
            // supplies the fresh range/refusal-cache snapshot. Only a strict,
            // single-temperature request with explicit physical target proof
            // can enter the native setter path; profile and mixed-control
            // payloads continue through their existing broker route.
            let broker = broker.clone();
            let target = broker_target.clone();
            let args = args.clone();
            let active_invocation = active_invocation.clone();
            return tauri::async_runtime::spawn_blocking(move || {
                let _active_invocation = active_invocation;
                // Durable manual-apply lease BEFORE the setter, exactly as
                // the plain FIFO branch does. It self-gates on
                // stressTest === true, so an apply-only Tuning write
                // (stressTest false/absent) records nothing.
                record_manual_apply_lease(&broker, &args);
                execute_native_temperature_apply(&broker, &target, &args, request)
            }).await.map_err(|error| error.to_string())?;
        }
        // A proven profile apply that carries a temperature routes through
        // the same shared lease (the lease begin owns the apply FIFO); a
        // temperature-free profile keeps the plain native FIFO branch below.
        if let ProfileApplyRoute::Lease(request) = profile_apply_route(&args) {
            let broker = broker.clone();
            let target = broker_target.clone();
            let args = args.clone();
            let active_invocation = active_invocation.clone();
            return tauri::async_runtime::spawn_blocking(move || {
                let _active_invocation = active_invocation;
                execute_native_profile_apply(&broker, &target, &args, request)
            }).await.map_err(|error| error.to_string())?;
        }
    }
    if role == "main" && !broker.mock_mode
        && matches!(channel.as_str(), "update:check" | "update:download" | "update:install") {
        if channel == "update:check" && update_hub::check_intent(&args)? == "startup" {
            if let Some(result) = broker.startup_update.cached_startup_result() {
                return result.and_then(|value| arc_power_tauri::backend::wire::encode_json(&value));
            }
        }
        let app = window.app_handle().clone();
        let target = target.clone();
        let build_kind = broker.build_kind;
        let active_invocation = active_invocation.clone();
        return tauri::async_runtime::spawn_blocking(move || {
            let _active_invocation = active_invocation;
            update_hub::handle(&app, &target, &channel, &args, build_kind)
        }).await.map_err(|error| error.to_string())?;
    }
    if let Some(reply) = native_window_close_request(&channel, role, &args,
        || { handle_native_main_close(&window.app_handle(), &window, &broker); true },
        || broker.close_failed(window.app_handle().clone()))? {
        return Ok(reply);
    }
    if channel == "window-minimize" {
        let arc_power_tauri::backend::wire::WireValue::Array(payloads) =
            arc_power_tauri::backend::wire::decode(&args)? else {
                return Err("Expected argument array".into());
            };
        if !payloads.is_empty() { return Err("window-minimize takes no payload".into()); }
        window.minimize().map_err(|error| error.to_string())?;
        broker.host_event_to(&target, "minimize", json!({}));
        return Ok(json!({"t":"undefined"}));
    }
    if channel == "window-maximize-toggle" {
        let arc_power_tauri::backend::wire::WireValue::Array(payloads) =
            arc_power_tauri::backend::wire::decode(&args)? else {
                return Err("Expected argument array".into());
            };
        if !payloads.is_empty() { return Err("window-maximize-toggle takes no payload".into()); }
        if window.is_maximized().map_err(|error| error.to_string())? {
            window.unmaximize().map_err(|error| error.to_string())?;
        } else {
            window.maximize().map_err(|error| error.to_string())?;
        }
        // The existing Tauri window-event path publishes maximized-changed and
        // bounds-changed to the compatibility proxy after the state transition.
        return Ok(json!({"t":"undefined"}));
    }
    if let Some(result) = handle_native_tray_rebuild(&channel, broker.mock_mode, || {
        tray::rebuild(&window.app_handle(), &broker.native_store)
    }) {
        return result
            .and_then(|value| arc_power_tauri::backend::wire::encode_json(&value));
    }
    if arc_power_tauri::backend::advanced_overlay::AdvancedOverlayHub::should_handle(&channel, broker.mock_mode) {
        let Some(service) = broker.advanced_overlay.as_ref() else {
            return Err("Advanced overlay service is unavailable".into());
        };
        return service.handle(&channel, &args)
            .unwrap_or_else(|| Err("Advanced overlay service is unavailable".into()));
    }
    if !broker.mock_mode {
        let app = window.app_handle().clone();
        if let Some(result) = broker.telemetry.handle(&channel, &args, &app, &broker.native_store) {
            return result;
        }
    }
    if arc_power_tauri::backend::stability_runtime::StabilityRuntime::should_handle(&channel, broker.mock_mode) {
        let Some(service) = broker.stability.clone() else { return Err("Stability test is unavailable".into()); };
        let admissions = broker.tuning_admissions.clone();
        let channel = channel.clone();
        let args = args.clone();
        let active_invocation = active_invocation.clone();
        return tauri::async_runtime::spawn_blocking(move || {
            let _active_invocation = active_invocation;
            let _admission = if channel == "stability-run-cancel" {
                Some(admissions.admit().map_err(|_| "stale-run:takeover-in-progress runId=unknown".to_owned())?)
            } else { None };
            service.handle(&channel, &args)
                .and_then(|value| arc_power_tauri::backend::wire::encode_json(&value))
        }).await.map_err(|error| error.to_string())?;
    }
    if !broker.mock_mode && arc_power_tauri::backend::recording_hub::RecordingHub::handles(&channel) {
        let broker = broker.clone();
        let channel = channel.clone();
        let args = args.clone();
        let active_invocation = active_invocation.clone();
        return tauri::async_runtime::spawn_blocking(move || {
            let _active_invocation = active_invocation;
            broker.recording.handle(&channel, &args)
                .unwrap_or_else(|| Err("Recording service is unavailable".into()))
        }).await.map_err(|error| error.to_string())?;
    }
    if !broker.mock_mode && arc_power_tauri::backend::fan_resume::FanResumeHub::handles(&channel) {
        let broker = broker.clone();
        let channel = channel.clone();
        let args = args.clone();
        let active_invocation = active_invocation.clone();
        return tauri::async_runtime::spawn_blocking(move || {
            let _active_invocation = active_invocation;
            broker.fan_resume.handle(&channel, &args)
                .and_then(|value| arc_power_tauri::backend::wire::encode_json(&value))
        }).await.map_err(|error| error.to_string())?;
    }
    if !broker.mock_mode && arc_power_tauri::backend::device_selection::DeviceSelectionHub::handles(&channel) {
        let broker = broker.clone();
        let channel = channel.clone();
        let args = args.clone();
        let active_invocation = active_invocation.clone();
        return tauri::async_runtime::spawn_blocking(move || {
            let _active_invocation = active_invocation;
            broker.device_selection.handle(&channel, &args)
                .unwrap_or_else(|| Err("Device selection service is unavailable".into()))
        }).await.map_err(|error| error.to_string())?;
    }
    if matches!(channel.as_str(), "overlay:get-state" | "overlay:toggle" | "overlay-resize") {
        let result = if arc_power_tauri::backend::rtss_osd::RtssOsdHub::handles_overlay(&broker.native_store) {
            match channel.as_str() {
            "overlay:get-state" => broker.rtss_osd.state(),
            "overlay:toggle" => broker.rtss_osd.toggle(),
            _ => Value::Null,
            }
        } else {
            let app = window.app_handle();
            if channel == "overlay:toggle" { native_overlay_toggle(app, &broker); }
            if channel == "overlay-resize" {
                // Electron's resize(deviceCount) sizes the HUD for the live
                // monitored set, not only the persisted key list.
                let decoded = arc_power_tauri::backend::wire::decode(&args).ok()
                    .and_then(|value| value.into_json().ok());
                if let Some(count) = decoded.as_ref().and_then(Value::as_array)
                    .and_then(|items| items.first()).and_then(Value::as_u64) {
                    broker.overlay_measured_devices.store(
                        count.clamp(1, 32) as usize, std::sync::atomic::Ordering::SeqCst);
                }
                native_overlay_apply_geometry(app, &broker);
            }
            let settings = broker.native_store.settings_store().load_settings_sync().ok().flatten()
                .unwrap_or_else(|| json!({}));
            let overlay = app.get_webview_window(NATIVE_OVERLAY_LABEL);
            let (x, y, width, height) = native_overlay_geometry(app, &broker);
            let text = |key: &str, fallback: &str| settings.get(key).and_then(Value::as_str)
                .unwrap_or(fallback).to_owned();
            let hotkey = text("overlayHotkeyLetter", "");
            json!({
                "provider": "electron",
                "available": true,
                "exists": overlay.is_some(),
                "visible": overlay.as_ref().is_some_and(|window| window.is_visible().unwrap_or(false)),
                "bounds": {"x": x, "y": y, "width": width, "height": height},
                "position": text("overlayPosition", "top-left"),
                "scale": settings.get("overlayScale").and_then(Value::as_f64)
                    .filter(|value| value.is_finite() && *value > 0.0).unwrap_or(1.0),
                "enabled": settings.get("overlayEnabled").and_then(Value::as_bool) == Some(true),
                "hotkeyRegistered": !hotkey.is_empty() && hotkey != "None",
                "renderer": text("overlayRenderer", "rtss"),
            })
        };
        return arc_power_tauri::backend::wire::encode_json(&result);
    }
    if native_invoke_uses_blocking_pool(&channel, broker.mock_mode) {
        // Long-running native work runs on the blocking pool: driver
        // transfers/installs can hold a worker for the 30-minute budget, and
        // registry helper calls and screen post-processing selection waits
        // are synchronous but bounded. This keeps the UI responsive.
        let broker = broker.clone();
        let channel = channel.clone();
        let args = args.clone();
        let target = broker_target.clone();
        let active_invocation = active_invocation.clone();
        return tauri::async_runtime::spawn_blocking(move || {
            let _active_invocation = active_invocation;
            let store = broker.native_store.clone();
            if let Some(result) = arc_power_tauri::backend::services::invoke(&channel, &args,
                arc_power_tauri::backend::services::ServiceContext { build_kind: broker.build_kind, mock_mode: broker.mock_mode, store: &store }) {
                return result;
            }
            if channel == "registry-apply" && !broker.mock_mode {
                // Both elevated and unelevated non-mock Tauri use the fixed
                // Rust helper with native registry calls. It never falls back
                // to Electron after helper launch may have begun.
                return registry_apply_helper::launch(&args);
            }
            broker.wait_channel_ready(&channel)?;
            broker.request(json!({"kind":"invoke","target":target,"channel":channel,"args":args}))
        }).await.map_err(|error| error.to_string())?;
    }
    if role == "main" && !broker.mock_mode && channel == "apply-settings"
        && arc_power_tauri::backend::arc_sleep_system::host_elevated()
        && arc_power_tauri::backend::services::native_apply_transaction_candidate(&args) {
        let broker = broker.clone();
        let channel = channel.clone();
        let target = broker_target.clone();
        let args = args.clone();
        let active_invocation = active_invocation.clone();
        return tauri::async_runtime::spawn_blocking(move || {
            let _active_invocation = active_invocation;
            // Durable manual-apply lease BEFORE the setter: a crash inside the
            // write leaves evidence the next boot restores, and a clean
            // shutdown can still find it. Every skip is logged; a skip never
            // blocks the apply.
            record_manual_apply_lease(&broker, &args);
            match run_native_apply_fifo(&broker, &channel, &args) {
                NativeApplyRun::Replied(reply) => Ok(reply),
                NativeApplyRun::Declined => {
                    // A native-only build has no compatibility handler to take
                    // the declined shape. Say no GPU settings were written
                    // instead of leaking the transport error.
                    if recovered_lock(&broker.writer).is_none() {
                        return Err("This control is not supported by this build; no GPU settings were written.".into());
                    }
                    // Native preflight declined before a setter. Release the
                    // logical turn before the compatibility operation acquires
                    // it through the same native FIFO adapter.
                    ordinary_apply_fallback(&broker, &target, &args)
                }
                NativeApplyRun::Failed(error) => Err(error),
            }
        }).await.map_err(|error| error.to_string())?;
    }
    if role == "main" && !broker.mock_mode && channel == "changelog:latest" {
        // The non-mock fetch is a blocking HTTP call (15s timeout); keep it
        // off the async runtime workers like sysinfo:get below. Mock mode
        // falls through to the synchronous services arm (fixture or null).
        let store = broker.native_store.clone();
        let build_kind = broker.build_kind;
        let task_channel = channel.clone();
        let task_args = args.clone();
        let native = tauri::async_runtime::spawn_blocking(move || {
            arc_power_tauri::backend::services::invoke(&task_channel, &task_args,
                arc_power_tauri::backend::services::ServiceContext {
                    build_kind, mock_mode: false, store: &store,
                })
        }).await.map_err(|error| error.to_string())?;
        if let Some(result) = native { return result; }
    }
    if channel == "pcie:check-link" {
        // Explicit one-shot read-only PCIe state check. The blocking pool
        // waits off the async runtime thread; the driver call itself runs on
        // a fresh dedicated OS thread inside pci_state_query. It is never
        // wired through tuning admission, a write guard or an apply worker.
        let store = broker.native_store.clone();
        let build_kind = broker.build_kind;
        let mock_mode = broker.mock_mode;
        let task_channel = channel.clone();
        let task_args = args.clone();
        let native = tauri::async_runtime::spawn_blocking(move || {
            arc_power_tauri::backend::services::invoke(&task_channel, &task_args,
                arc_power_tauri::backend::services::ServiceContext {
                    build_kind, mock_mode, store: &store,
                })
        }).await.map_err(|error| error.to_string())?;
        return match native {
            Some(result) => result,
            None => Err("pcie:check-link is unavailable".into()),
        };
    }
    if !broker.mock_mode && channel == "sysinfo:get" {
        // The first CIM collection can take seconds (and now has a hard 10 s
        // process deadline). Keep it off the async runtime workers so other
        // commands and the WebView stay responsive while it runs.
        let store = broker.native_store.clone();
        let build_kind = broker.build_kind;
        let task_channel = channel.clone();
        let task_args = args.clone();
        let native = tauri::async_runtime::spawn_blocking(move || {
            arc_power_tauri::backend::services::invoke(&task_channel, &task_args,
                arc_power_tauri::backend::services::ServiceContext {
                    build_kind, mock_mode: false, store: &store,
                })
        }).await.map_err(|error| error.to_string())?;
        if let Some(result) = native { return result; }
    }
    if !broker.mock_mode && channel == "auto-oc-journal-write" {
        // A completed Tuning apply can leave a same-device zero/None manual
        // lease pending. Resolve it through the recovery owner before the
        // sweep record is written, so Auto Tuning cannot be blocked forever
        // and a crash during the sweep still restores stock.
        let broker = broker.clone();
        let args = args.clone();
        let active_invocation = active_invocation.clone();
        return tauri::async_runtime::spawn_blocking(move || {
            let _active_invocation = active_invocation;
            // A journal update admitted before takeover must finish before
            // recovery inspects whether the record is settled.
            let _admission = broker.tuning_admissions.admit()
                .map_err(|_| "stale-run:takeover-in-progress runId=unknown".to_owned())?;
            let record = match arc_power_tauri::backend::wire::decode(&args)? {
                arc_power_tauri::backend::wire::WireValue::Array(items) if items.len() == 1 =>
                    items[0].clone().into_json()?,
                arc_power_tauri::backend::wire::WireValue::Array(_) =>
                    return Err("auto-oc-journal-write expects one journal record".into()),
                _ => return Err("Expected argument array".into()),
            };
            // The journal is the runner's run state and its recovery
            // evidence: a revoked generation may not move it. A run that was
            // never leased keeps the legacy behavior.
            if let Some(stability) = broker.stability.as_ref() {
                if let Some(run_id) = record.get("runId").and_then(Value::as_str) {
                    stability.leases().validate_active(run_id, None)
                        .map_err(|error| error.to_string())?;
                }
            }
            // Capture the complete baseline BEFORE the first sweep write; a
            // read failure refuses the sweep (it would need native recovery).
            native_checkpoint::capture_pre_sweep_for_sweep(&broker, &record)?;
            let written = broker.recovery.write_sweep_journal(&record)?;
            arc_power_tauri::backend::wire::encode_json(&written)
        }).await.map_err(|error| error.to_string())?;
    }
    if !broker.mock_mode && channel == "auto-oc-journal-clear" {
        // Clearing is a runner action on recovery evidence: a revoked or
        // takeover-owned generation may not erase it, and an unresolved
        // takeover owns it until it settles.
        return native_checkpoint::clear_sweep_journal_for_runner(&broker, &args)
            .and_then(|value| arc_power_tauri::backend::wire::encode_json(&value));
    }
    // Both retest commands are owned by the native fail-closed Phase 1 seam;
    // they never fall through to a compatibility or hardware implementation.
    if matches!(channel.as_str(), "recovered-retest-status" | "recovered-retest-start") {
        return native_checkpoint::recovered_retest_host(&broker, &channel, &args);
    }
    if let Some(result) = arc_power_tauri::backend::services::invoke(&channel, &args,
        arc_power_tauri::backend::services::ServiceContext { build_kind: broker.build_kind, mock_mode: broker.mock_mode, store: &broker.native_store }) {
        if !broker.mock_mode && result.is_ok() {
            if channel == "profiles-settings-save" {
                // The save already landed; the cache push is best effort and
                // must never turn a successful save into a failure.
                push_settings_cache(broker.as_ref());
                publish_recording_pill_settings(window.app_handle(), broker.as_ref());
                let _ = arc_power_tauri::backend::postprocess_sharpening::reload_host_registration(
                    Duration::from_millis(750));
                if let Some(service) = broker.advanced_overlay.as_ref() { service.poll(); }
                // Overlay appearance/geometry saves must reach the live HUD
                // window immediately, not only on the next renderer_ready.
                let patch = arc_power_tauri::backend::wire::decode(&args).ok()
                    .and_then(|value| value.into_json().ok())
                    .and_then(|value| value.as_array().and_then(|items| items.first()).cloned());
                let overlay_changed = patch.as_ref().and_then(Value::as_object).is_some_and(|fields| {
                    fields.keys().any(|key| key.starts_with("overlay"))
                });
                if overlay_changed {
                    let refresh_lanes = patch.as_ref().is_some_and(|patch| patch.get("overlayPollMs").is_some());
                    // A renderer switch (to the Arc Power Overlay) or a master
                    // enable starts the software HUD; boot and renderer_ready stay
                    // hidden until the explicit hotkey toggle (M24).
                    let reveal = patch.as_ref().is_some_and(|patch| {
                        patch.get("overlayRenderer").is_some() || patch.get("overlayEnabled").is_some()
                    });
                    refresh_native_overlay(window.app_handle(), &broker, refresh_lanes, reveal);
                }
            } else if channel == "oc-mode-set" {
                // Electron's oc-mode-set wrapper broadcasts the fresh caps/state
                // to the main window and the Advanced Overlay; the initiating
                // renderer already refreshes itself. Keep the readback off this
                // reply's critical path, but publish the same keyed envelope.
                let result_value = result.as_ref().ok().cloned().unwrap_or(Value::Null);
                let device_id = arc_power_tauri::backend::wire::decode(&args).ok()
                    .and_then(|value| value.into_json().ok())
                    .and_then(|value| value.as_array().and_then(|items| items.get(1)).and_then(Value::as_u64));
                if let Some(device_id) = device_id {
                    let app = window.app_handle().clone();
                    let store = broker.native_store.clone();
                    let build_kind = broker.build_kind;
                    std::thread::spawn(move || {
                        let Ok(id_args) = arc_power_tauri::backend::wire::encode_json(&json!([device_id])) else { return; };
                        let read = |channel: &str| {
                            arc_power_tauri::backend::services::invoke(channel, &id_args,
                                arc_power_tauri::backend::services::ServiceContext {
                                    build_kind, mock_mode: false, store: &store,
                                })
                                .and_then(|reply| reply.ok())
                                .and_then(|encoded| arc_power_tauri::backend::wire::decode(&encoded).ok())
                                .and_then(|value| value.into_json().ok())
                        };
                        let caps = read("get-capabilities");
                        let state = read("get-current-settings");
                        let payload = json!({
                            "deviceId": device_id,
                            "deviceKey": result_value.get("deviceKey").cloned().unwrap_or(Value::Null),
                            "ocMode": result_value.get("ocMode").cloned().unwrap_or(Value::Null),
                            "caps": caps,
                            "state": state,
                            "revision": OC_MODE_REVISION.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1,
                        });
                        let args = arc_power_tauri::backend::wire::encode_json(&json!([payload]))
                            .unwrap_or_else(|_| json!({"t":"array","v":[]}));
                        for (label, _) in app.webview_windows() {
                            if matches!(roles::role(&label), Some("main" | "advanced-overlay")) {
                                let _ = app.emit_to(label, "arc-power:broker-event",
                                    json!({"channel":"oc-mode:updated","args":args.clone()}));
                            }
                        }
                    });
                }
            } else if arc_power_tauri::backend::overlay_layout_channels::handles(&channel) {
                publish_layout_reaction(window.app_handle(), broker.as_ref(), &channel);
            }
        }
        return result;
    }
    if broker.mock_mode {
        // Wave 2 (TD1): the native mock is the only backend a mock run may
        // use. A channel it does not serve fails closed here instead of
        // waiting on a compatibility broker that mock no longer spawns.
        return Err(format!("{channel} is not available in mock mode"));
    }
    if let Some(refusal) = unclaimed_apply_refusal(&channel, role,
        recovered_lock(&broker.writer).is_some()) {
        return Err(refusal.into());
    }
    let active_invocation = active_invocation.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _active_invocation = active_invocation;
        let invoke_channel = channel.clone();
        let invoke_target = broker_target.clone();
        let invoke_args = args.clone();
        // Readiness must not be awaited while holding SAVE_QUEUE: compatibility
        // boot can need that queue to finish its atomic settings patch before
        // the broker publishes the ready phase.
        broker.wait_channel_ready(&invoke_channel)?;
        let invoke = || {
            let result = broker.request(json!({"kind":"invoke","target":invoke_target,"channel":invoke_channel,"args":invoke_args}));
            refresh_after_settings_save(&invoke_channel, broker.mock_mode, &result,
                || {
                    let _ = arc_power_tauri::backend::postprocess_sharpening::reload_host_registration(
                        Duration::from_millis(750));
                },
                || {
                    if let Some(service) = broker.advanced_overlay.as_ref() { service.poll(); }
                });
            result
        };
        if !broker.mock_mode && (matches!(channel.as_str(),
            "profiles-settings-save" | "device-set" | "waiver-accept")
            || arc_power_tauri::backend::overlay_layout_channels::handles(&channel)) {
            // Native declines for settings/layout handlers fall back to the
            // compatibility service, whose callbacks mutate the same native
            // settings file. Hold the shared queue across that round trip;
            // nested native-store callbacks deliberately do not acquire it.
            arc_power_tauri::backend::settings_patch::with_save_queue(invoke)
        } else if channel == "apply-settings" {
            arc_power_tauri::backend::stability_runtime::with_tuning_writer(&broker.tuning_admissions, invoke)
        } else {
            invoke()
        }
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn renderer_ready(window: tauri::WebviewWindow, state: tauri::State<'_, Arc<Broker>>) -> Result<(), String> {
    authorize(&window)?;
    let broker = state.inner().clone();
    let target = window.label().to_owned();
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let role = roles::role(&target);
        if role == Some("tray-menu") {
            crate::tray_menu::renderer_ready(&app, &target);
        }
        let native_recording_pill = role == Some("recording-status-pill")
            && broker.recording_status_pill.is_some();
        // Mock runs have no startup splash and no update prompt (TD6), so a
        // splash role never waits on `splash:update-choice` here.
        if wait_for_device_manifest_before_renderer_ready(role, native_recording_pill) {
            broker.wait_channel_ready("list-devices")?;
        }
        if native_recording_pill {
            if let Some(pill) = broker.recording_status_pill.as_ref() { pill.renderer_ready(&target); }
        }
        if roles::role(&target) == Some("recording-toast") {
            flush_pending_recording_toast(&app);
        }
        if role == Some("main") {
            // The rebuilt renderer is listening now (renderer_ready runs after
            // its subscriptions register): hand off any pending restart
            // notice instead of relying on the delayed backstop alone.
            flush_pending_restart_notice(&app, &target);
        }
        if roles::role(&target) == Some("overlay") {
            publish_native_overlay_settings(&app, &broker, &target);
        }
        if role == Some("main") && !broker.mock_mode {
            // Renderer readiness is a boot/setup refresh. Keep the HUD hidden
            // even when the persisted master switch is enabled; only the
            // explicit overlay:toggle action may reveal it for this session.
            refresh_native_overlay(&app, &broker, false, false);
            if recovered_lock(&broker.writer).is_none() {
                if let Some(window) = app.get_webview_window("main") {
                    emit_native_window_event(&app, "main", "window:maximized-changed",
                        json!({"maximized": window.is_maximized().unwrap_or(false)}));
                }
            }
        }
        if roles::role(&target) == Some("advanced-overlay") {
            if let Some(service) = broker.advanced_overlay.as_ref() { service.publish_settings(); }
        }
        broker.host_event_to(&target, "did-finish-load", json!({}));
        broker.host_event_to(&target, "ready", json!({}));
        // In a native-only run there is no Electron service to send the
        // `startup-splash-dismiss` host operation. Once the main renderer is
        // ready, hand off from the splash ourselves.
        if role == Some("main") && !broker.mock_mode {
            broker.startup_main_ready.store(true, std::sync::atomic::Ordering::SeqCst);
            fail_timed_out_splash_when_main_is_ready(&app, broker.as_ref());
            dismiss_startup_splash_when_renderers_ready(&app, broker.as_ref());
        }
        if role == Some("splash") && !broker.mock_mode {
            if !claim_splash_ready(&broker.startup_splash_lifecycle) { return Ok(()); }
            let status = broker.startup_update.latest();
            publish_startup_update_status(&app, &target, &status);
            present_startup_splash(&app, &target, &status);
            dismiss_startup_splash_when_renderers_ready(&app, broker.as_ref());
        }
        Ok(())
    })
        .await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn renderer_failed(window: tauri::WebviewWindow, state: tauri::State<'_, Arc<Broker>>) -> Result<(), String> {
    authorize(&window)?;
    if window.label() != "main" {
        if roles::role(window.label()) == Some("tray-menu") {
            crate::tray_menu::renderer_failed(window.app_handle());
            return window.destroy().map_err(|e| e.to_string());
        }
        if roles::role(window.label()) == Some("splash") && !state.mock_mode {
            let transition = state.startup_update.fatal();
            publish_startup_update_transition(&window.app_handle(), state.inner().as_ref(), transition);
            let _ = window.destroy();
            dismiss_startup_splash_when_renderers_ready(&window.app_handle(), state.inner());
            return Ok(());
        }
        state.host_event_to(window.label(), "render-process-gone", json!({"reason":"Renderer initialization failed"}));
        return window.destroy().map_err(|e| e.to_string());
    }
    state.failed.store(true, std::sync::atomic::Ordering::SeqCst);
    window.show().map_err(|e| e.to_string())?;
    if !state.mock_mode {
        state.startup_main_ready.store(true, std::sync::atomic::Ordering::SeqCst);
        reconcile_failed_main_startup(&window.app_handle(), state.inner());
    }
    Ok(())
}

fn reconcile_failed_main_startup(app: &tauri::AppHandle, broker: &Broker) {
    use std::sync::atomic::Ordering::SeqCst;
    if !broker.startup_configuration_ready.load(SeqCst) || !broker.failed.load(SeqCst)
        || !broker.startup_splash_expected.load(SeqCst) { return; }
    let Ok(guard) = broker.startup_handoff_lock.lock() else { return; };
    if broker.startup_handoff_done.load(SeqCst) { return; }
    let transition = broker.startup_update.fatal();
    drop(guard);
    publish_startup_update_transition(app, broker, transition);
    if let Some(splash) = app.get_webview_window("splash-1000000") { let _ = splash.destroy(); }
    dismiss_startup_splash_when_renderers_ready(app, broker);
}

#[tauri::command]
async fn renderer_log(window: tauri::WebviewWindow, state: tauri::State<'_, Arc<Broker>>, level: u8, message: String) -> Result<(), String> {
    authorize(&window)?;
    if level > 3 || message.len() > 16384 { return Err("Invalid renderer log".into()); }
    state.host_event_to(window.label(), "console-message", json!({"level":level,"message":message}));
    Ok(())
}

// Every WebView using ArcPowerTauriCache must receive identical browser arguments;
// the source-level test below guards both builders against divergent overrides.
// Wry 0.57.1 webview2/mod.rs:308-335: defaults include autoplay and no proxy.
fn webview_browser_args(port: Option<u16>) -> String {
    let mut args = String::from("--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required --disable-background-timer-throttling --disable-backgrounding-occluded-windows --disable-renderer-backgrounding");
    if let Some(port) = port {
        args.push_str(&format!(" --remote-debugging-port={port} --remote-debugging-address=127.0.0.1"));
    }
    args
}

pub(crate) fn create_auxiliary_window(app: &tauri::AppHandle, target: &str, role: &str,
    x: f64, y: f64, width: f64, height: f64, theme: Option<&str>) -> Result<tauri::WebviewWindow, String> {
    if role == "main" || roles::role(target) != Some(role) { return Err("Invalid auxiliary role label".into()); }
    if app.get_webview_window(target).is_some() { return Err("Auxiliary target already exists".into()); }
    let document = roles::document(role).ok_or("Unknown auxiliary role")?;
    let (red, green, blue) = roles::theme_background(theme.unwrap_or(DEFAULT_THEME)).ok_or("Invalid auxiliary theme")?;
    let mut url = url::Url::parse(&format!("tauri://localhost/{document}")).map_err(|e| e.to_string())?;
    if let Some(theme) = theme {
        url.query_pairs_mut().append_pair("theme", theme);
    }
    let navigation_app = app.clone();
    let navigation_target = target.to_owned();
    let passive = roles::passive(role);
    let splash = role == "splash";
    // The tray menu is a clickable, focusable transparent popup: CSS owns the
    // rounded panel and the window area outside the panels stays clear.
    let transparent_window = passive || role == "tray-menu";
    let mut builder = tauri::WebviewWindowBuilder::new(app, target, tauri::WebviewUrl::CustomProtocol(url))
        .title("Arc Power").position(x, y).inner_size(if splash { 500.0 } else { width }, if splash { 500.0 } else { height })
        .decorations(false).visible(false).resizable(false).minimizable(false).maximizable(false)
        .transparent(transparent_window).background_color(if transparent_window { tauri::webview::Color(0, 0, 0, 0) }
            else if splash { tauri::webview::Color(9, 11, 18, 255) } else { tauri::webview::Color(red, green, blue, 255) })
        .always_on_top(!splash).skip_taskbar(true).shadow(role == "advanced-overlay").focused(false).focusable(!passive)
        .on_navigation(move |url| {
            let allowed = roles::trusted_url(&navigation_target, url);
            if allowed {
                if let Some(broker) = navigation_app.try_state::<Arc<Broker>>() { broker.host_event_to(&navigation_target, "will-navigate", json!({})); }
            }
            allowed
        })
        .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
        .on_page_load(|window, payload| {
            if matches!(payload.event(), tauri::webview::PageLoadEvent::Started) {
                if let Some(broker) = window.app_handle().try_state::<Arc<Broker>>() { broker.host_event_to(window.label(), "did-start-loading", json!({})); }
            }
        });
    let port = lifecycle::ui_test_port(&std::env::args().skip(1).collect::<Vec<_>>())?.or_else(lifecycle::debug_port);
    builder = builder.additional_browser_args(&webview_browser_args(port));
    if let Some(port) = port {
        eprintln!("[dev] WebView2 remote debugging on 127.0.0.1:{port}");
        builder = builder.devtools(true);
    }
    if let Ok(app_data) = std::env::var("APPDATA") { builder = builder.data_directory(PathBuf::from(app_data).join("ArcPowerTauriCache")); }
    if splash { builder = builder.center(); }
    let window = builder.build().map_err(|e| e.to_string())?;
    if passive {
        let configured = window.set_ignore_cursor_events(true).map_err(|error| error.to_string());
        cleanup_auxiliary_after_setup_failure(configured, || { let _ = window.destroy(); })?;
    }
    #[cfg(windows)]
    {
        let configured = install_process_failure_handler(&window).map_err(|error| error.to_string());
        cleanup_auxiliary_after_setup_failure(configured, || { let _ = window.destroy(); })?;
    }
    Ok(window)
}

fn cleanup_auxiliary_after_setup_failure<T>(result: Result<T, String>, cleanup: impl FnOnce()) -> Result<T, String> {
    if result.is_err() { cleanup(); }
    result
}

fn create_auxiliary(app: &tauri::AppHandle, args: &Value) -> Result<(), String> {
    let target = args["target"].as_str().ok_or("Missing auxiliary target")?;
    let role = args["role"].as_str().ok_or("Missing auxiliary role")?;
    if role == "main" || roles::role(target) != Some(role) { return Err("Invalid auxiliary role label".into()); }
    if app.get_webview_window(target).is_some() { return Err("Auxiliary target already exists".into()); }
    let (x, y, width, height) = roles::bounds(role, &args["bounds"])?;
    create_auxiliary_window(app, target, role, x, y, width, height, args["theme"].as_str())?;
    Ok(())
}

fn show_inactive(window: &tauri::WebviewWindow) -> Result<(), String> {
    #[cfg(windows)] {
        let handle = window.hwnd().map_err(|e| e.to_string())?;
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow(handle.0.cast(), windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE); }
        Ok(())
    }
    #[cfg(not(windows))] { window.show().map_err(|e| e.to_string()) }
}

#[tauri::command]
fn window_drag(window: tauri::WebviewWindow, maximize: bool) -> Result<(), String> {
    authorize(&window)?;
    if !matches!(roles::role(window.label()), Some("main" | "advanced-overlay" | "splash")) { return Err("This role cannot drag a window".into()); }
    if maximize && window.label() != "main" { return Err("Only the main window can maximize".into()); }
    if maximize { if window.is_maximized().map_err(|e| e.to_string())? { window.unmaximize() } else { window.maximize() } }
    else { window.start_dragging() }.map_err(|e| e.to_string())
}

fn publish_startup_update_transition(
    app: &tauri::AppHandle,
    broker: &Broker,
    transition: startup_update::Transition,
) {
    if let Some(status) = transition.status {
        for (label, _window) in app.webview_windows() {
            if roles::role(&label) == Some("splash") && !broker.mock_mode {
                publish_startup_update_status(app, &label, &status);
                if broker.startup_splash_lifecycle.load(std::sync::atomic::Ordering::SeqCst) == SPLASH_READY {
                    present_startup_splash(app, &label, &status);
                }
            }
        }
    }
    if let Some(action) = transition.decision {
        broker.host_event_to("main", "startup-update-decision", json!({"action":action}));
    }
}

fn publish_startup_update_status(app: &tauri::AppHandle, target: &str, status: &Value) {
    let args = arc_power_tauri::backend::wire::encode_json(&json!([status]))
        .unwrap_or_else(|_| json!({"t":"array","v":[]}));
    let _ = app.emit_to(target, "arc-power:broker-event", json!({"channel":"splash:update-status","args":args}));
}

fn present_startup_splash(app: &tauri::AppHandle, target: &str, status: &Value) {
    let Some(window) = app.get_webview_window(target) else { return; };
    if status.get("state").and_then(Value::as_str) == Some("available") {
        let _ = window.set_skip_taskbar(false);
        let _ = window.show();
        let _ = window.set_focus();
    } else if !window.is_visible().unwrap_or(false) {
        let _ = show_inactive(&window);
    }
}

fn dismiss_native_startup_splash(app: &tauri::AppHandle, broker: &Broker) -> Result<(), String> {
    let Some(window) = app.get_webview_window("splash-1000000") else { return Ok(()); };
    let (allowed, transition) = broker.startup_update.close();
    publish_startup_update_transition(app, broker, transition);
    if !allowed { return Err("Startup update prompt is still active".into()); }
    window.destroy().map_err(|error| error.to_string())
}

fn should_start_native_startup_update(broker: &Broker, launch_args: &[String]) -> bool {
    !broker.mock_mode
        && matches!(broker.build_kind, arc_power_tauri::backend::native_system::BuildKind::Installed
            | arc_power_tauri::backend::native_system::BuildKind::Portable)
        && std::env::var("ARC_POWER_PROFILE_BOOT").as_deref() != Ok("1")
        && !launch_args.iter().any(|arg| matches!(arg.as_str(), "--profile-boot" | "--clear-cache")
            || arg.starts_with("--arc-power-maintenance="))
}

fn startup_check_result(app: &tauri::AppHandle, kind: arc_power_tauri::backend::native_system::BuildKind) -> Result<Value, String> {
    let args = arc_power_tauri::backend::wire::encode_json(&json!([{"intent":"startup"}]))?;
    let encoded = update_hub::handle(app, "main", "update:check", &args, kind)?;
    arc_power_tauri::backend::wire::decode(&encoded)?.into_json()
}

fn start_native_startup_update(app: &tauri::AppHandle, broker: &Arc<Broker>) {
    let Some(initial) = broker.startup_update.start() else { return; };
    publish_startup_update_transition(app, broker, initial);
    let worker_app = app.clone();
    let worker_broker = broker.clone();
    let kind = broker.build_kind;
    let spawned = std::thread::Builder::new().name("arc-startup-update-check".into()).spawn(move || {
        let app = worker_app;
        let broker = worker_broker;
        let (sender, receiver) = mpsc::channel();
        let check_app = app.clone();
        let check = std::thread::Builder::new().name("arc-update-check-request".into()).spawn(move || {
            let _ = sender.send(startup_check_result(&check_app, kind));
        });
        if let Err(error) = check {
            let transition = broker.startup_update.finish_startup(Err(format!("Could not start native update check: {error}")));
            publish_startup_update_transition(&app, &broker, transition);
            dismiss_startup_splash_when_renderers_ready(&app, &broker);
            return;
        }
        let transition = match receiver.recv_timeout(startup_update::STARTUP_CHECK_TIMEOUT) {
            Ok(result) => broker.startup_update.finish_startup(result),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                update_hub::settle_startup_check_timeout();
                broker.startup_update.timeout()
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => broker.startup_update.finish_startup(Err("Native update check stopped".into())),
        };
        publish_startup_update_transition(&app, &broker, transition);
        dismiss_startup_splash_when_renderers_ready(&app, &broker);
    });
    if let Err(error) = spawned {
        let transition = broker.startup_update.finish_startup(Err(format!("Could not start native update check: {error}")));
        publish_startup_update_transition(app, broker, transition);
        dismiss_startup_splash_when_renderers_ready(app, broker);
    }
}

fn apply_native_startup_update_choice(app: &tauri::AppHandle, broker: &Arc<Broker>, channel: &str, args: &Value) -> Reply {
    let decoded = arc_power_tauri::backend::wire::decode(args)?;
    if channel == "splash:update-choice" {
        let arc_power_tauri::backend::wire::WireValue::Array(values) = decoded else { return Err("Expected argument array".into()); };
        if values.len() != 1 || wire_text(&values[0]) != Some("skip") {
            return Err("startup update choice must be skip".into());
        }
        let transition = broker.startup_update.choose_skip()?;
        publish_startup_update_transition(app, broker, transition);
        // Keep the status window visible until the main renderer can take over.
        dismiss_startup_splash_when_renderers_ready(app, broker);
        return Ok(json!({"ok":true,"action":"continue"}));
    }
    let arc_power_tauri::backend::wire::WireValue::Array(values) = decoded else { return Err("Expected argument array".into()); };
    if !values.is_empty() { return Err("splash:update-now does not accept a payload".into()); }
    let (asset_url, _known_size, transition) = broker.startup_update.begin_update()?;
    publish_startup_update_transition(app, broker, transition);
    let download_args = arc_power_tauri::backend::wire::encode_json(&json!([asset_url]))?;
    let result = (|| {
        let receipt = update_hub::handle(app, "main", "update:download", &download_args, broker.build_kind)?;
        let receipt = arc_power_tauri::backend::wire::decode(&receipt)?.into_json()?;
        let token = receipt.get("token").and_then(Value::as_str).ok_or("Native update download omitted its receipt")?;
        if !broker.startup_update.may_start_install() { return Err("Startup update was aborted".into()); }
        publish_startup_update_transition(app, broker, broker.startup_update.installing());
        let install_args = arc_power_tauri::backend::wire::encode_json(&json!([token]))?;
        update_hub::handle(app, "main", "update:install", &install_args, broker.build_kind)?;
        let handoff = broker.startup_update.start_handoff();
        // The native updater owns process exit. The latest status is already
        // published before install starts, so no event is needed after exit.
        drop(handoff);
        Ok(json!({"ok":true}))
    })();
    match result {
        Ok(value) => Ok(value),
        Err(error) => {
            let transition = broker.startup_update.update_failed();
            publish_startup_update_transition(app, broker, transition);
            Err(error)
        }
    }
}

fn apply_host_operation(app: &tauri::AppHandle, frame: &Value) -> Result<(), String> {
    let operation = frame["operation"].as_str().ok_or("Invalid host operation")?;
    if operation == "tray-profile-activated" {
        let args = frame["args"].as_object().ok_or("Invalid tray profile activation")?;
        if args.len() != 2 || !args.contains_key("profileId") || !args.contains_key("deviceKey") {
            return Err("Invalid tray profile activation".into());
        }
        let profile_id = args["profileId"].as_str().ok_or("Invalid tray profile id")?;
        let device_key = args["deviceKey"].as_str().ok_or("Invalid tray GPU key")?;
        let broker = app.state::<Arc<Broker>>();
        persist_tray_profile_activation(app, broker.inner().as_ref(), profile_id, device_key)?;
        return Ok(());
    }
    if operation == "startup-splash-dismiss" {
        if !frame["args"].as_object().is_some_and(|args| args.is_empty()) { return Err("Invalid startup splash dismissal".into()); }
        let broker = app.state::<Arc<Broker>>();
        if broker.mock_mode { return Err("Native startup splash is unavailable in mock mode".into()); }
        dismiss_native_startup_splash(app, broker.inner())?;
        return Ok(());
    }
    if operation == "maintenance-drained" {
        if !frame["args"].as_object().is_some_and(|args| args.is_empty()) {
            return Err("Invalid maintenance drain notification".into());
        }
        app.state::<Arc<Broker>>().maintenance_boot_ready.store(
            true,
            std::sync::atomic::Ordering::SeqCst,
        );
        return Ok(());
    }
    if operation == "host-exit" {
        request_controlled_host_exit(app, app.state::<Arc<Broker>>().inner().as_ref());
        return Ok(());
    }
    if operation == "host-relaunch" {
        let args = frame["args"]["args"].as_array().ok_or("Missing relaunch arguments")?.iter()
            .map(|arg| arg.as_str().map(str::to_owned).ok_or("Invalid relaunch argument"))
            .collect::<Result<Vec<_>, _>>()?;
        lifecycle::spawn_relaunch_waiter(args)?;
        app.state::<Arc<Broker>>().allow_exit.store(true, std::sync::atomic::Ordering::SeqCst);
        exit_log_write("host-relaunch", 0);
        app.exit(0);
        return Ok(());
    }
    if operation == "recording-pill-settings" {
        let args = frame["args"].as_object().ok_or("Invalid recording pill settings")?;
        if args.len() != 1 || !args.contains_key("enabled") {
            return Err("Invalid recording pill settings".into());
        }
        let enabled = args["enabled"].as_bool().ok_or("Invalid recording pill preference")?;
        let broker = app.state::<Arc<Broker>>();
        let Some(pill) = broker.recording_status_pill.as_ref() else {
            return Err("Native recording pill is unavailable".into());
        };
        publish_recording_pill_snapshot(&RECORDING_PILL_PUBLISH_LOCK,
            || Some(broker.native_store.settings_store().load_settings_sync().ok().flatten()
                .unwrap_or_else(|| json!({"overlayRecordingPill": enabled}))),
            |settings| pill.set_enabled(recording_pill_enabled_value(&settings)));
        return Ok(());
    }
    if operation != "window" { return Err("Unknown native operation".into()); }
    let args = &frame["args"];
    if args["action"] == "create" { return create_auxiliary(app, args); }
    let target = args["target"].as_str().unwrap_or("main");
    let role = roles::role(target).ok_or("Invalid native operation target")?;
    let Some(window) = app.get_webview_window(target) else { return Ok(()); };
    let result = match args["action"].as_str() {
        Some("show") => window.show(), Some("hide") => window.hide(), Some("focus") => window.set_focus(),
        Some("showInactive") => { show_inactive(&window)?; Ok(()) },
        Some("setAlwaysOnTop") => window.set_always_on_top(args["value"].as_bool().ok_or("Invalid always-on-top value")?),
        Some("setIgnoreMouseEvents") => window.set_ignore_cursor_events(args["value"].as_bool().ok_or("Invalid cursor value")?),
        Some("setSkipTaskbar") => window.set_skip_taskbar(args["value"].as_bool().ok_or("Invalid taskbar value")?),
        Some("setBackgroundColor") => {
            let value = args["color"].as_str().ok_or("Invalid background color")?;
            let hex = value.strip_prefix('#').ok_or("Invalid background color")?;
            if !matches!(hex.len(), 6 | 8) || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) { return Err("Invalid background color".into()); }
            let byte = |i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap();
            window.set_background_color(Some(tauri::webview::Color(byte(0), byte(2), byte(4), if hex.len() == 8 { byte(6) } else { 255 })))
        },
        Some("minimize") => window.minimize(), Some("maximize") => window.maximize(),
        Some("unmaximize") => window.unmaximize(), Some("restore") => window.unminimize(),
        Some("close") | Some("destroy") => window.destroy(),
        Some("setTitle") => window.set_title(args["title"].as_str().ok_or("Invalid title")?),
        Some("setBounds") => {
            let bounds = args.get("bounds").unwrap_or(args);
            if let (Some(width), Some(height)) = (bounds["width"].as_f64(), bounds["height"].as_f64()) {
                let minimum = if role == "main" { (980.0, 640.0) } else { (1.0, 1.0) };
                if !(minimum.0..=16384.0).contains(&width) || !(minimum.1..=16384.0).contains(&height) { return Err("Invalid window size".into()); }
                window.set_size(tauri::LogicalSize::new(width, height)).map_err(|e| e.to_string())?;
            }
            if let (Some(x), Some(y)) = (bounds["x"].as_f64(), bounds["y"].as_f64()) {
                if !x.is_finite() || !y.is_finite() || x.abs() > 100000.0 || y.abs() > 100000.0 { return Err("Invalid window position".into()); }
                window.set_position(tauri::LogicalPosition::new(x, y)).map_err(|e| e.to_string())?;
            }
            Ok(())
        }
        Some("setProgress") => {
            let progress = args["progress"].as_f64().unwrap_or(-1.0);
            let status = if progress < 0.0 { tauri::window::ProgressBarStatus::None } else { tauri::window::ProgressBarStatus::Normal };
            window.set_progress_bar(tauri::window::ProgressBarState { status: Some(status), progress: Some((progress.clamp(0.0, 1.0) * 100.0) as u64) })
        }
        _ => return Err("Unknown window operation".into()),
    };
    result.map_err(|e| e.to_string())?;
    if args["action"] == "showInactive" { app.state::<Arc<Broker>>().host_event_to(target, "show", json!({})); }
    if let Some(action @ ("show" | "hide" | "focus" | "minimize" | "restore")) = args["action"].as_str() {
        app.state::<Arc<Broker>>().host_event_to(target, action, json!({}));
    }
    Ok(())
}

/// The native executor for a pending Auto-OC journal: read the live tuple,
/// apply the pre-sweep patch, and clear the journal only after the read-back
/// proves the tuple is back. It carries the admitted recovery session, so a
/// journal write can only happen under the one owner that admitted it.
struct NativeJournalRecovery<'a> {
    broker: &'a Arc<Broker>,
    session: &'a native_tuning_safety::RecoverySession,
}

impl NativeJournalRecovery<'_> {
    fn hardware(&self) -> native_tuning_safety::BrokerHardware<'_> {
        native_tuning_safety::BrokerHardware::new(self.broker)
    }

    /// Resolve the record's durable alias ONCE per step. The alias may be
    /// stored under its `pnp:` form (and vice versa); ambiguity fails closed,
    /// and every later read/write keeps the resolved physical identity.
    fn target(&self, journal: &arc_power_tauri::backend::auto_oc::Journal)
        -> Result<arc_power_tauri::backend::tuning_recovery::RecoveryTarget, String> {
        arc_power_tauri::backend::tuning_recovery::RecoveryTarget::resolve(&journal.device_key)
            .map_err(|error| format!("the journal's GPU cannot be bound: {error}"))
    }
}

/// The live curve participates when EITHER curve field is present: a sweep
/// uses `vf.restoreCurve`, a manual revert lease uses `stockVfCurve`.
fn journal_needs_live_curve(journal: &arc_power_tauri::backend::auto_oc::Journal) -> bool {
    journal.vf.is_some() || journal.stock_vf_curve.is_some()
}

/// Shape one RAW identity-bound state read into the tuple the journal decision
/// compares. The read comes from `BrokerHardware::read_state`, which bypasses
/// the renderer's accepted-temperature and frequency-offset adjustments.
fn journal_live_state(
    state: &Value,
    journal: &arc_power_tauri::backend::auto_oc::Journal,
) -> arc_power_tauri::backend::auto_oc_journal::OwnedLiveRecovery {
    // The curve participates whenever the record carries one: a sweep uses
    // `vf.restoreCurve`, and a manual revert lease uses `stockVfCurve`. A v1
    // journal has no curve contract and must not be failed by an unreadable
    // one.
    let curve = if journal_needs_live_curve(journal) {
        state.get("vfCurve").cloned().and_then(|curve| serde_json::from_value(curve).ok())
    } else {
        None
    };
    arc_power_tauri::backend::auto_oc_journal::OwnedLiveRecovery {
        core_offset_mhz: state.get("gpuFreqOffsetMhz").and_then(Value::as_f64).map(|value| value.round() as i64),
        power_limit_raw: state.get("powerLimitW").and_then(Value::as_f64),
        volt_offset_raw: state.get("gpuVoltOffsetV").and_then(Value::as_f64),
        vram_freq_offset_mhz: state.get("vramFreqOffsetGts").and_then(Value::as_f64),
        vf_curve: curve,
    }
}

impl arc_power_tauri::backend::auto_oc_journal::JournalRecoveryIo for NativeJournalRecovery<'_> {
    fn read_live(&self, journal: &arc_power_tauri::backend::auto_oc::Journal)
        -> Result<arc_power_tauri::backend::auto_oc_journal::OwnedLiveRecovery, String> {
        use arc_power_tauri::backend::tuning_recovery::RecoveryHardware as _;
        let target = self.target(journal)?;
        let state = self.hardware().read_state(&target)?;
        Ok(journal_live_state(&state, journal))
    }

    fn apply_restore(&self, journal: &arc_power_tauri::backend::auto_oc::Journal) -> Result<(), String> {
        use arc_power_tauri::backend::tuning_recovery::RecoveryHardware as _;
        let target = self.target(journal)?;
        append_diagnostic("auto-oc.log", &format!(
            "{} pid={} event=journal-restore seq={} owner={} runId={} deviceKey={}",
            wall_clock_ms(), std::process::id(), self.session.sequence(), self.session.reason(),
            journal.run_id, journal.device_key,
        ));
        // A zero/None manual lease is a whole-device stock reset, not a scalar
        // patch: its recorded tuple cannot express PL/VRAM/curve/fan. A manual
        // record that records a tuple (a later LKG lease) keeps the recorded
        // restore patch.
        if arc_power_tauri::backend::auto_oc::manual_zero_stock_lease(journal) {
            // Boot recovery owns the same write fence as the in-process
            // finalizer; it stays held until the direct reset actually stops
            // even when the bounded recovery caller has already returned.
            let _fence = native_tuning_safety::acquire_write_fence()?;
            arc_power_tauri::backend::tuning_recovery::restore_stock(&self.hardware(), &target)?;
            return Ok(());
        }
        let settings = arc_power_tauri::backend::auto_oc_journal::journal_restore_settings(journal);
        // The temperature limit is isolated first (the apply channel declines
        // a mixed temp patch before any write), then the remaining recorded
        // settings as one patch. Each patch is verified against its own
        // apply's read-back here; the recovery driver re-reads the live tuple
        // after this returns and only then clears the journal, so a partial
        // failure keeps the journal for an idempotent retry.
        arc_power_tauri::backend::auto_oc_journal::apply_journal_restore(&settings, &|patch| {
            self.hardware().patch_reset(&target, patch)
        }, &|patch| {
            // The temperature leg never rides the direct patch lane: it is
            // declined there for every shape. patch_temperature runs the
            // real broker-leased temperature apply under this target's
            // canonical identity (and skips the write when an identity-
            // bound read already proves the recorded value).
            self.hardware().patch_temperature(&target, patch)
        }, &|| {
            self.hardware().read_state(&target)
        })
    }

    fn clear(&self, journal: &arc_power_tauri::backend::auto_oc::Journal) -> Result<(), String> {
        let store = self.broker.native_store.auto_oc_journal();
        if journal.stage.as_deref() == Some("manual") {
            store.complete_manual_lease(&journal.run_id, &journal.device_key)
        } else {
            store.clear_if_matches(journal)
        }
    }

    fn whole_stock_matches(&self, journal: &arc_power_tauri::backend::auto_oc::Journal)
        -> Result<Option<bool>, String> {
        if !arc_power_tauri::backend::auto_oc::manual_zero_stock_lease(journal) { return Ok(None); }
        // The driver's own defaults against one RAW identity-bound read, never
        // a probe and never the journal's scalar tuple.
        let target = self.target(journal)?;
        let verdict = arc_power_tauri::backend::tuning_recovery::prove_stock(
            &self.hardware(), &target)?;
        Ok(Some(verdict == arc_power_tauri::backend::tuning_recovery::StockVerdict::Stock))
    }
}

/// The production journal seam for the Auto Tuning recovery transaction.
/// `inspect` is the store's one read; `clear_if_matches` is its exact-record
/// conditional removal, so a record replaced between the two is kept.
struct HostJournalIo<'a> {
    store: &'a arc_power_tauri::backend::auto_oc_journal::AutoOcJournalStore,
}

impl arc_power_tauri::backend::recovery_transaction::RecoveryJournalIo for HostJournalIo<'_> {
    fn inspect(&self) -> arc_power_tauri::backend::auto_oc_journal::PendingJournal {
        arc_power_tauri::backend::auto_oc_journal::inspect_pending(self.store)
    }

    fn clear_if_matches(
        &self,
        expected: &arc_power_tauri::backend::auto_oc::Journal,
    ) -> Result<bool, String> {
        match self.store.clear_if_matches(expected) {
            Ok(()) => Ok(true),
            // The record is no longer the one inspected (replaced by a sweep
            // or a manual lease): it is kept, never consumed by a stale
            // decision.
            Err(error) if error.contains("changed") || error.contains("pending") => Ok(false),
            Err(error) => Err(error),
        }
    }
}

/// The production settings seam. Every read/write runs while the gate owns
/// `SAVE_QUEUE`; the save uses the under-queue variant (the mutex is not
/// reentrant). The tray/cache publication runs after the gates are released.
struct HostSettingsIo<'a> {
    broker: &'a Arc<Broker>,
    app: &'a tauri::AppHandle,
}

impl arc_power_tauri::backend::recovery_transaction::RecoverySettingsIo
    for HostSettingsIo<'_>
{
    fn load(&self) -> Result<arc_power_tauri::backend::recovery_transaction::SettingsDocuments, String> {
        let settings = self.broker.native_store.settings_store().load_settings()?;
        let profiles = native_store_json(&self.broker.native_store, "load-profiles")?;
        let profiles = profiles
            .as_array()
            .cloned()
            .ok_or_else(|| "the profiles document is not an array".to_owned())?;
        Ok(arc_power_tauri::backend::recovery_transaction::SettingsDocuments {
            settings,
            profiles,
        })
    }

    fn save_deactivation(
        &self,
        patch: &Value,
    ) -> Result<Value, arc_power_tauri::backend::recovery_transaction::SettingsSaveFailure> {
        arc_power_tauri::backend::settings_patch::save_under_save_queue(
            &self.broker.native_store,
            patch,
            self.broker.build_kind,
        )
        .map_err(|error| arc_power_tauri::backend::recovery_transaction::SettingsSaveFailure {
            message: error.message,
            committed: error.committed,
        })
    }

    fn publish_commit(&self, _settings: &Value) {
        push_settings_cache(self.broker);
        let _ = tray::rebuild(self.app, &self.broker.native_store);
    }
}

/// Run one admitted Auto Tuning recovery transaction on its worker thread.
/// The session is dropped only after the decision is durable: a caller that
/// timed out no longer holds it, but the worker does.
fn execute_recovery_transaction(
    broker: &Arc<Broker>,
    app: &tauri::AppHandle,
    device_id: u64,
    request: &arc_power_tauri::backend::recovery_transaction::RecoveryRequest,
    session: native_tuning_safety::RecoverySession,
) -> arc_power_tauri::backend::recovery_transaction::RecoveryReply {
    use arc_power_tauri::backend::recovery_transaction as transaction;
    let hardware = native_tuning_safety::BrokerHardware::new(broker);
    let journal = HostJournalIo { store: broker.native_store.auto_oc_journal() };
    let settings = HostSettingsIo { broker, app };
    let gates = native_tuning_safety::HostWriteGates { broker };
    let context = transaction::RecoveryContext {
        device_id,
        mock: broker.mock_mode,
        hardware: &hardware,
        journal: &journal,
        settings: &settings,
        gates: &gates,
    };
    let reply = transaction::run_recovery_transaction(request, &context);
    drop(session);
    reply
}

/// Admit one recovery through the single owner, logging a refusal. A refusal
/// means a Stability run or another recovery still owns the GPU: the caller
/// must skip its action rather than run it alongside that owner.
fn admit_recovery(
    broker: &Arc<Broker>,
    owner: arc_power_tauri::backend::stability_runtime::RecoveryOwner,
) -> Result<native_tuning_safety::RecoverySession, String> {
    let label = native_tuning_safety::recovery_owner_label(&owner);
    match broker.recovery.admit(owner) {
        Ok(session) => Ok(session),
        Err(error) => {
            append_diagnostic("auto-oc.log", &format!(
                "{} pid={} event=recovery-refused owner={label} error={error}",
                wall_clock_ms(), std::process::id(),
            ));
            eprintln!("[recovery] {label} admission refused: {error}");
            Err(error)
        }
    }
}

/// The journal authority an admitted session may consume under. Without a
/// session the recovery is skipped before any journal IO, so the fallback only
/// has to be the non-consuming one.
fn journal_authority(
    session: &Option<native_tuning_safety::RecoverySession>,
) -> arc_power_tauri::backend::auto_oc_journal::RecoveryAuthority {
    session.as_ref().map_or(
        arc_power_tauri::backend::auto_oc_journal::RecoveryAuthority::NonBoot,
        native_tuning_safety::RecoverySession::authority,
    )
}

/// The physical target a manual Tuning-page apply names, or the reason no
/// lease is written. A profile apply is excluded: its own activation owns
/// durability, and a payload without physical proof cannot bind a restore.
fn manual_apply_lease_target(args: &Value) -> Result<(String, Value), &'static str> {
    let decoded = arc_power_tauri::backend::wire::decode(args)
        .and_then(|value| value.into_json())
        .map_err(|_| "undecodable-args")?;
    let items = decoded.as_array().ok_or("undecodable-args")?;
    let Some(options) = items.get(2).and_then(Value::as_object) else {
        return Err("no-physical-target");
    };
    if options.get("profileApply").and_then(Value::as_bool) == Some(true) {
        return Err("profile-apply");
    }
    // The lease exists only for a supervised stress test. An ordinary
    // apply-only Tuning write must never leave a manual lease behind: it would
    // block Auto Tuning and cause an unwanted boot restore.
    if options.get("stressTest").and_then(Value::as_bool) != Some(true) {
        return Err("apply-only");
    }
    let Some(expected) = options.get("expectedTarget").and_then(Value::as_object) else {
        return Err("no-physical-target");
    };
    let Some(device_key) = expected.get("deviceKey").and_then(Value::as_str) else {
        return Err("no-physical-target");
    };
    let Some(physical) = expected.get("physicalTarget") else {
        return Err("no-physical-target");
    };
    Ok((device_key.to_owned(), physical.clone()))
}

/// The manual-apply lease hook. Claimed on the blocking pool immediately
/// before the setter so the write window is covered; `write_manual_lease` is
/// atomic, so a pending sweep/manual record is never replaced.
fn record_manual_apply_lease(broker: &Arc<Broker>, args: &Value) {
    if broker.mock_mode { return; }
    let (device_key, physical) = match manual_apply_lease_target(args) {
        Ok(target) => target,
        Err(reason) => {
            append_diagnostic("auto-oc.log", &format!(
                "{} pid={} event=manual-lease outcome=skipped reason={reason}",
                wall_clock_ms(), std::process::id(),
            ));
            return;
        }
    };
    match broker.recovery.claim_manual_apply_lease(&physical, &device_key) {
        Ok(()) => append_diagnostic("auto-oc.log", &format!(
            "{} pid={} event=manual-lease outcome=claimed deviceKey={device_key}",
            wall_clock_ms(), std::process::id(),
        )),
        Err(error) => append_diagnostic("auto-oc.log", &format!(
            "{} pid={} event=manual-lease outcome=skipped deviceKey={device_key} error={error}",
            wall_clock_ms(), std::process::id(),
        )),
    }
}

/// The recovery kind a boot report names. A pending `stage:"manual"` lease is
/// the tuning restore; any other pending record is a sweep restore.
fn boot_recovery_kind(
    pending: &arc_power_tauri::backend::auto_oc_journal::PendingJournal,
) -> &'static str {
    use arc_power_tauri::backend::auto_oc_journal::PendingJournal;
    match pending {
        PendingJournal::Exact(journal)
            if arc_power_tauri::backend::auto_oc::journal_pending(journal) =>
            if journal.stage.as_deref() == Some("manual") { "tuning-restored" } else { "sweep-restored" },
        _ => "none",
    }
}

/// The record's durable device key, when a pending record was inspected.
fn boot_recovery_target(
    pending: &arc_power_tauri::backend::auto_oc_journal::PendingJournal,
) -> Option<String> {
    use arc_power_tauri::backend::auto_oc_journal::PendingJournal;
    match pending {
        PendingJournal::Exact(journal)
            if arc_power_tauri::backend::auto_oc::journal_pending(journal) => Some(journal.device_key.clone()),
        _ => None,
    }
}

/// Split the recovery's one-line code into (`outcome`, `error`). A detail after
/// ": " is the failure reason; a clean code has none.
fn boot_recovery_evidence(
    kind: &'static str,
    target: Option<String>,
    recovery: &str,
    unclean: bool,
) -> arc_power_tauri::backend::host_apply::BootRecoveryEvidence {
    let (outcome, error) = match recovery.split_once(": ") {
        Some((code, detail)) => (code.trim().to_owned(), Some(detail.trim().to_owned())),
        None => (recovery.trim().to_owned(), None),
    };
    arc_power_tauri::backend::host_apply::BootRecoveryEvidence {
        kind: kind.to_owned(),
        target,
        outcome,
        error,
        unclean,
    }
}

/// A recovery whose read or write never returns must not hold boot, close or
/// shutdown forever. The worker keeps its FIFO turn; the caller reports the
/// timeout and the journal stays pending for the next start.
///
/// The admitted `session` is MOVED into the worker, so the gate outlives a
/// timed-out caller: it is released only when the recovery's decision is
/// durable. `None` (a refused admission) skips the recovery entirely rather
/// than touching the journal under an owner that is still working.
fn recover_auto_oc_journal_bounded(
    broker: &Arc<Broker>,
    authority: arc_power_tauri::backend::auto_oc_journal::RecoveryAuthority,
    session: Option<native_tuning_safety::RecoverySession>,
) -> String {
    let Some(session) = session else {
        append_diagnostic("auto-oc.log", &format!(
            "{} pid={} event=journal-recovery outcome=skipped-admission-refused",
            wall_clock_ms(), std::process::id(),
        ));
        return "skipped: recovery admission was refused; the journal is kept".into();
    };
    let reason = session.reason();
    let task_broker = broker.clone();
    // The session is shared, so the gate is released when the LAST holder
    // drops it: a timed-out caller keeps none of it, and the worker keeps it
    // until the card is no longer being read or written.
    let session = std::sync::Arc::new(session);
    let worker_session = session.clone();
    let (sender, receiver) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name("arc-journal-recovery".into()).spawn(move || {
        let _ = sender.send(recover_auto_oc_journal(&task_broker, reason, authority, worker_session));
    });
    if spawned.is_err() { return recover_auto_oc_journal(broker, reason, authority, session); }
    // A manual whole-stock reset is bounded at 20 s by its owner; boot must
    // give it room. A clean shutdown DOES consume a manual lease and accepts
    // the 8 s bound here: a timeout keeps the journal, and the next boot owns
    // the retry. Only a non-boot, non-shutdown owner skips a manual lease
    // before this wait.
    let timeout = if reason == "boot" { Duration::from_secs(35) } else { Duration::from_secs(8) };
    match receiver.recv_timeout(timeout) {
        Ok(outcome) => outcome,
        Err(_) => {
            append_diagnostic("auto-oc.log", &format!(
                "{} pid={} event=journal-recovery reason={reason} outcome=timeout-after-{}s",
                wall_clock_ms(), std::process::id(), timeout.as_secs(),
            ));
            "timeout".into()
        }
    }
}

/// Boot, shutdown and device-loss recovery all enter here. Returns the outcome
/// code so the caller can log and report it.
///
/// The journal is inspected ONCE. A document that cannot be read is reported
/// immediately: nothing is assumed about it and no write guard or GPU IO is
/// attempted on evidence that does not exist. Otherwise only the EXACT record
/// inspected here is reconciled, and only by an authority that owns it. The
/// admitted session travels with the executor, so the action is attributable
/// and the gate is held for its whole lifetime.
fn recover_auto_oc_journal(
    broker: &Arc<Broker>,
    reason: &str,
    authority: arc_power_tauri::backend::auto_oc_journal::RecoveryAuthority,
    session: std::sync::Arc<native_tuning_safety::RecoverySession>,
) -> String {
    use arc_power_tauri::backend::auto_oc_journal::{
        inspect_pending, reconcile_pending_journal_checked, PendingJournal,
    };
    if broker.mock_mode { return "skipped-mock".into(); }
    let store = broker.native_store.auto_oc_journal();
    let journal = match inspect_pending(&store) {
        // Fail closed: the record cannot be read, so nothing is inferred from
        // it and no GPU IO is performed.
        PendingJournal::Unreadable(error) => {
            append_diagnostic("auto-oc.log", &format!(
                "{} pid={} event=journal-recovery reason={reason} outcome=unreadable error={error}",
                wall_clock_ms(), std::process::id(),
            ));
            return format!("unreadable: {error}");
        }
        PendingJournal::None => return "no-journal".into(),
        PendingJournal::Exact(journal) => journal,
    };
    if !arc_power_tauri::backend::auto_oc::journal_pending(&journal) { return "no-journal".into(); }
    // A native takeover owns the recovery evidence of its run until it settles.
    // Consuming the journal here would race its restore and could clear what it
    // still needs; an unresolved record deliberately blocks the next start too.
    match broker.native_store.tuning_checkpoint().takeover() {
        Ok(Some(takeover)) if takeover.blocks_tuning() => {
            append_diagnostic("auto-oc.log", &format!(
                "{} pid={} event=journal-recovery reason={reason} outcome=takeover-pending takeoverId={} phase={}",
                wall_clock_ms(), std::process::id(), takeover.takeover_id, takeover.phase.as_str(),
            ));
            return format!("skipped: native takeover {} is unresolved ({})",
                takeover.takeover_id, takeover.phase.as_str());
        }
        Ok(_) => {}
        Err(error) => {
            // An unreadable checkpoint grants no authority and is never
            // repaired by recovery; the journal is kept.
            append_diagnostic("auto-oc.log", &format!(
                "{} pid={} event=journal-recovery reason={reason} outcome=checkpoint-unreadable error={error}",
                wall_clock_ms(), std::process::id(),
            ));
            return "skipped: the tuning checkpoint is unreadable".into();
        }
    }
    // A manual lease belongs to the Stability revert finalizer. The decision
    // comes from the inspected record, before any write guard or GPU IO, so a
    // non-boot recovery cannot clear or re-restore a live revert.
    if !authority.may_consume(&journal) {
        append_diagnostic("auto-oc.log", &format!(
            "{} pid={} event=journal-recovery reason={reason} outcome=manual-lease-owned-by-finalizer",
            wall_clock_ms(), std::process::id(),
        ));
        return "skipped: the manual tuning-revert lease is owned by the stability finalizer".into();
    }
    // The dedicated reset thread is not the apply worker. Check it before any
    // read/restore; a timed-out reset can still be writing.
    if native_tuning_safety::write_in_flight() {
        append_diagnostic("auto-oc.log", &format!(
            "{} pid={} event=journal-recovery reason={reason} outcome=tuning-revert-writing",
            wall_clock_ms(), std::process::id(),
        ));
        return "writeStalled: a tuning revert is still writing; the journal is kept".into();
    }
    // A timed-out write may still be running. Reading the tuple now would verify
    // against a half-applied state and could clear the journal wrongly, so wait
    // for the queue to drain (bounded) and otherwise report `writeStalled`.
    if !native_apply_wait_idle(Duration::from_secs(3)) {
        let stalled = native_apply_write_stalled();
        append_diagnostic("auto-oc.log", &format!(
            "{} pid={} event=journal-recovery reason={reason} outcome=write-stalled stalled={stalled}",
            wall_clock_ms(), std::process::id(),
        ));
        return "writeStalled: a GPU write is still in flight; the journal is kept".into();
    }
    // The same apply route as every other write: another apply owns it or the
    // lock is closed, and the journal must be kept rather than raced.
    let _guard = match begin_active_invocation(broker) {
        Ok(guard) => guard,
        Err(error) => return format!("skipped: {error}"),
    };
    let io = NativeJournalRecovery { broker, session: session.as_ref() };
    // Reconcile only the exact record inspected above, under this call site's
    // authority. A sweep replaced by a newly claimed manual lease between the
    // read and this call is refused instead of consumed.
    let outcome = reconcile_pending_journal_checked(&store, &io, &journal, authority);
    let code = outcome.code();
    append_diagnostic("auto-oc.log", &format!(
        "{} pid={} event=journal-recovery reason={reason} outcome={code}",
        wall_clock_ms(), std::process::id(),
    ));
    code
}

#[cfg(windows)]
/// What a WebView2 process failure means for the whole app.
///
/// Only the browser and the main renderer take the UI with them. A GPU-process
/// exit, a utility/sandbox-helper exit or an unresponsive renderer is
/// recoverable: WebView2 rebuilds the process, so the app must settle its GPU
/// work and reload the view instead of killing itself. A driver-level device
/// loss surfaces here, and shutting down is how the app used to die mid-sweep.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ProcessFailureOutcome { ShutDown, Survive }

#[cfg(windows)]
fn process_failure_outcome(kind: i32) -> ProcessFailureOutcome {
    use webview2_com::Microsoft::Web::WebView2::Win32::*;
    if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED.0
        || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED.0 {
        return ProcessFailureOutcome::ShutDown;
    }
    ProcessFailureOutcome::Survive
}

#[cfg(windows)]
fn process_failure_kind_name(kind: i32) -> &'static str {
    use webview2_com::Microsoft::Web::WebView2::Win32::*;
    if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED.0 { "browser-process-exited" }
    else if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED.0 { "render-process-exited" }
    else if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE.0 { "render-process-unresponsive" }
    else if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED.0 { "frame-render-process-exited" }
    else if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED.0 { "gpu-process-exited" }
    else if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_UTILITY_PROCESS_EXITED.0 { "utility-process-exited" }
    else if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_SANDBOX_HELPER_PROCESS_EXITED.0 { "sandbox-helper-process-exited" }
    else if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_UNKNOWN_PROCESS_EXITED.0 { "unknown-process-exited" }
    else { "unknown" }
}

#[cfg(windows)]
/// The failing process name. WebView2 v2 exposes a description ("GPU process",
/// "Renderer", ...); otherwise the kind name is the best available identity.
fn process_failure_name(
    args: Option<&webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2ProcessFailedEventArgs>,
) -> String {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2ProcessFailedEventArgs2;
    use windows::core::Interface;
    let Some(args) = args else { return "unknown".into(); };
    let Ok(second) = args.cast::<ICoreWebView2ProcessFailedEventArgs2>() else { return "unknown".into(); };
    let mut description = windows::core::PWSTR::null();
    if unsafe { second.ProcessDescription(&mut description) }.is_err() || description.is_null() {
        return "unknown".into();
    }
    let text = unsafe { description.to_string() }.unwrap_or_default();
    unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(description.0 as *const core::ffi::c_void)) };
    if text.is_empty() { "unknown".into() } else { text }
}

/// How the restart notice reaches the rebuilt renderer.
#[cfg(windows)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RestartNoticeDelivery {
    /// The reload registered listeners while loading, so the notice is sent
    /// once after the view has had time to wire them up.
    AfterReload,
    /// The reload failed or no window exists; send now, the page is already up.
    Immediate,
}

#[cfg(windows)]
fn restart_notice_delivery(reloaded: bool) -> RestartNoticeDelivery {
    if reloaded { RestartNoticeDelivery::AfterReload } else { RestartNoticeDelivery::Immediate }
}

/// The single send site for the restart notice. It goes straight to the WebView
/// (`emit_native_window_event`), never through the compatibility writer, so a
/// native-only build — which has no writer — still shows it. Exactly once.
#[cfg(windows)]
fn emit_restart_notice(app: &tauri::AppHandle, target: &str, note: Value) {
    emit_native_window_event(app, target, "render-process-restarted", note);
    append_diagnostic("webview2.log", &format!(
        "{} pid={} event=process-restarted-notice-delivered target={target}",
        wall_clock_ms(), std::process::id(),
    ));
}

/// The pending restart notice, held until the rebuilt renderer signals it
/// is listening via renderer_ready. The delayed emit remains as a backstop
/// for a renderer that never signals; taking the pending value is what makes
/// the send exactly-once across both paths (the recording-toast pattern).
#[cfg(windows)]
static PENDING_RESTART_NOTICE: Mutex<Option<(String, Value)>> = Mutex::new(None);

#[cfg(windows)]
fn stash_pending_restart_notice(target: &str, note: &Value) {
    if let Ok(mut pending) = PENDING_RESTART_NOTICE.lock() {
        *pending = Some((target.to_owned(), note.clone()));
    }
}

#[cfg(windows)]
fn take_pending_restart_notice(target: &str) -> Option<Value> {
    let mut pending = PENDING_RESTART_NOTICE.lock().ok()?;
    let (pending_target, note) = pending.as_ref()?;
    if pending_target == target {
        pending.take().map(|(_, note)| note)
    } else {
        None
    }
}

#[cfg(windows)]
fn flush_pending_restart_notice(app: &tauri::AppHandle, target: &str) -> bool {
    match take_pending_restart_notice(target) {
        Some(note) => {
            emit_restart_notice(app, target, note);
            true
        }
        None => false,
    }
}

#[cfg(windows)]
fn deliver_restart_notice(app: &tauri::AppHandle, target: &str, note: Value, reloaded: bool) {
    stash_pending_restart_notice(target, &note);
    match restart_notice_delivery(reloaded) {
        RestartNoticeDelivery::Immediate => { flush_pending_restart_notice(app, target); }
        RestartNoticeDelivery::AfterReload => {
            let app = app.clone();
            let target = target.to_owned();
            std::thread::spawn(move || {
                // Backstop only: renderer_ready normally flushes the pending
                // notice the moment the rebuilt renderer is listening. This
                // delayed flush covers a renderer that never signals, and
                // taking the pending value makes a second send impossible.
                std::thread::sleep(Duration::from_millis(1200));
                flush_pending_restart_notice(&app, &target);
            });
        }
    }
}

/// The one WebView-fault recovery admission. Both the immediate settle path
/// and the liveness-takeover path act for the same owner, so the owner is
/// named exactly once in production source.
#[cfg(windows)]
fn admit_webview_fault_recovery(broker: &Arc<Broker>)
    -> Result<native_tuning_safety::RecoverySession, String> {
    admit_recovery(broker,
        arc_power_tauri::backend::stability_runtime::RecoveryOwner::WebViewFaultRecovery)
}

/// Wait out a liveness challenge and, when it was not acknowledged, start the
/// native takeover. Runs off the WebView2 callback thread: the challenge is
/// bounded (2 s) and must never block the process-failure handler.
#[cfg(windows)]
fn schedule_liveness_expiry(
    broker: Arc<Broker>,
    app: tauri::AppHandle,
    target: String,
    kind: String,
    process: String,
    challenge: arc_power_tauri::backend::tuning_takeover::LivenessChallenge,
) {
    std::thread::spawn(move || {
        let Some(stability) = broker.stability.clone() else { return; };
        let liveness = stability.liveness();
        let settlement = liveness.wait_for_settlement(Duration::from_millis(challenge.deadline_ms));
        if settlement.is_none() {
            // The deadline passed with the challenge still pending. An ack
            // that won the race settled it first and is never overridden.
            liveness.expire(&challenge.challenge_id, wall_clock_ms() as u64);
        }
        if liveness.settlement().is_some_and(|settlement| settlement.acknowledged()) {
            append_diagnostic("webview2.log", &format!(
                "{} pid={} event=liveness-acknowledged runId={} generation={}",
                wall_clock_ms(), std::process::id(), challenge.run_id, challenge.generation,
            ));
            return;
        }
        begin_render_fault_takeover(&broker, &app, &target, &kind, &process, &challenge);
    });
}

/// Revoke the runner generation, finish the unresponsive run and settle the GPU
/// through the one recovery admission. A takeover records its intent durably
/// before it takes any gate and never clears evidence it could not verify.
#[cfg(windows)]
fn begin_render_fault_takeover(
    broker: &Arc<Broker>,
    app: &tauri::AppHandle,
    target: &str,
    kind: &str,
    process: &str,
    challenge: &arc_power_tauri::backend::tuning_takeover::LivenessChallenge,
) {
    let Some(stability) = broker.stability.clone() else { return; };
    let at_ms = wall_clock_ms() as u64;
    // The checkpoint authority for this run, when a sweep recorded one. An
    // unreadable document grants no authority and is never repaired.
    let store = broker.native_store.tuning_checkpoint();
    let checkpoint_run = match store.read() {
        Ok(Some(document)) => document.pre_sweep.as_ref()
            .map(|record| (record.binding.run_id.clone(), record.identity.clone())),
        Ok(None) => None,
        Err(error) => {
            append_diagnostic("auto-oc.log", &format!(
                "{} pid={} event=takeover checkpoint=unreadable error={error}",
                wall_clock_ms(), std::process::id(),
            ));
            None
        }
    };
    // 1. Revoke first: every later runner action - apply, window start/cancel,
    //    run-state update, evidence clear - is stale from this point. Both the
    //    Stability window's lease and the durable checkpoint run's lease are
    //    revoked, so no id form can reauthorize the runner.
    let leases = stability.leases();
    let report_revoke = |run_id: &str, result: Result<arc_power_tauri::backend::tuning_takeover::Revocation,
        arc_power_tauri::backend::tuning_takeover::StaleRunError>| -> bool {
        match result {
            Ok(revocation) => {
                append_diagnostic("auto-oc.log", &format!(
                    "{} pid={} event=takeover-revoke runId={} previousGeneration={} revokedGeneration={}",
                    wall_clock_ms(), std::process::id(), revocation.run_id,
                    revocation.previous_generation, revocation.revoked_generation,
                ));
                true
            }
            Err(error) => {
                append_diagnostic("auto-oc.log", &format!(
                    "{} pid={} event=takeover-revoke outcome=refused runId={run_id} error={error}",
                    wall_clock_ms(), std::process::id(),
                ));
                false
            }
        }
    };
    let durable = checkpoint_run.as_ref().map(|(run_id, _)| run_id.as_str());
    let (primary, secondary) = leases.revoke_pair(&challenge.run_id, durable, "liveness-timeout", at_ms);
    if !report_revoke(&challenge.run_id, primary) { return; }
    if let (Some(run_id), Some(result)) = (durable, secondary) {
        report_revoke(run_id, result);
    }
    // 2. Finish the run: the recovery admission refuses while one is active.
    //    A runner that acknowledged in the race keeps its run.
    if !stability.finish_unresponsive_run(&challenge.run_id) {
        append_diagnostic("auto-oc.log", &format!(
            "{} pid={} event=takeover outcome=runner-acknowledged runId={}",
            wall_clock_ms(), std::process::id(), challenge.run_id,
        ));
        return;
    }
    // 3. The checkpoint takeover records its intent and drains admitted
    //    writes BEFORE the single recovery admission is taken; the journal
    //    path has no checkpoint intent and admits directly.
    let (summary, settled) = match checkpoint_run {
        Some((run_id, identity)) =>
            run_checkpoint_takeover(broker, &stability, &run_id, &identity, challenge),
        None => {
            // The single recovery admission owns the GPU from here. A refusal
            // means another owner is still finishing: nothing is written and
            // the revocation keeps later runner work rejected.
            let session = match admit_webview_fault_recovery(broker) {
                Ok(session) => session,
                Err(error) => {
                    append_diagnostic("auto-oc.log", &format!(
                        "{} pid={} event=takeover outcome=admission-refused runId={} error={error}",
                        wall_clock_ms(), std::process::id(), challenge.run_id,
                    ));
                    return;
                }
            };
            let session = Some(session);
            let authority = journal_authority(&session);
            let recovery = recover_auto_oc_journal_bounded(broker, authority, session);
            (format!("journal-recovery={recovery}"), true)
        }
    };
    append_diagnostic("auto-oc.log", &format!(
        "{} pid={} event=takeover outcome={} runId={} {summary}",
        wall_clock_ms(), std::process::id(),
        if settled { "settled" } else { "blocked" }, challenge.run_id,
    ));
    // The runner is gone either way; rebuild the view. A blocked takeover keeps
    // its durable record and the recovery gate, so the rebuilt renderer can
    // observe the status but can never inherit the lease or start tuning.
    let note = json!({
        "reason": "The tuning runner stopped answering; the host took over GPU tuning.",
        "kind": kind, "process": process, "takeover": summary,
        "settled": settled,
    });
    let reloaded = match app.get_webview_window(target) {
        Some(window) => window.reload().is_ok(),
        None => false,
    };
    deliver_restart_notice(app, target, note, reloaded);
}

/// The checkpoint half of a takeover: restore the last eligible host tuple (or
/// the complete pre-sweep baseline) under the recovery-gate lock order, prove
/// every axis by an independent read, and clear the durable record only after
/// that proof is recorded. The durable intent and the write drain land BEFORE
/// the recovery admission, so no gate is ever held ahead of the record.
/// Returns (diagnostic summary, settled).
#[cfg(windows)]
fn run_checkpoint_takeover(
    broker: &Arc<Broker>,
    stability: &Arc<arc_power_tauri::backend::stability_runtime::StabilityRuntime>,
    run_id: &str,
    identity: &arc_power_tauri::backend::tuning_checkpoint::CheckpointIdentity,
    challenge: &arc_power_tauri::backend::tuning_takeover::LivenessChallenge,
) -> (String, bool) {
    use arc_power_tauri::backend::{
        tdr_policy::TdrState,
        tuning_takeover::{
            restore_and_verify, TakeoverReason,
        },
    };
    let store = broker.native_store.tuning_checkpoint();
    let target = match arc_power_tauri::backend::tuning_recovery::RecoveryTarget::resolve(&identity.device_key) {
        Ok(target) => target,
        Err(error) => return (format!("checkpoint-target-unavailable={error}"), false),
    };
    let takeover_id = format!("takeover-{}-{}", challenge.run_id, wall_clock_ms());
    let request = native_checkpoint::TakeoverRequest {
        takeover_id: &takeover_id,
        run_id,
        lease_run_id: &challenge.run_id,
        generation: challenge.generation,
        reason: TakeoverReason::LivenessTimeout,
        at_ms: wall_clock_ms() as u64,
        identity: identity.clone(),
        // Policy is re-assessed under the recovery gates before selection.
        policy_allows: false,
        // The association must be inspected after the drain under the write
        // gates, not captured before already-admitted journal updates finish.
        journal: None,
    };
    // 4. The durable intent lands BEFORE the single recovery admission, so no
    //    gate is ever held ahead of the record. A record that cannot be
    //    written returns here with nothing taken.
    match native_checkpoint::record_takeover_intent(store, &stability.leases(), &request) {
        Ok(native_checkpoint::TakeoverIntent::Recorded(_)) => {}
        Ok(native_checkpoint::TakeoverIntent::Blocked { record, reason }) => {
            return (format!("checkpoint=blocked phase={} reason={reason}", record.phase.as_str()), false);
        }
        Err(error) => return (format!("checkpoint=failed error={error}"), false),
    }
    // 5. Only now is the recovery gate taken; a refusal leaves the durable
    //    record blocking instead of pretending the takeover never started.
    let session = match admit_webview_fault_recovery(broker) {
        Ok(session) => session,
        Err(error) => {
            return (format!("checkpoint=blocked reason=admission-refused:{error}"), false);
        }
    };
    // 6. Under the gate: close write admission, drain (bounded), restore.
    let record = match native_checkpoint::drain_takeover(store, &broker.tuning_admissions, &request) {
        Ok(native_checkpoint::TakeoverBegin::Ready(record)) => record,
        Ok(native_checkpoint::TakeoverBegin::Blocked { record, reason }) => {
            return (format!("checkpoint=blocked phase={} reason={reason}", record.phase.as_str()), false);
        }
        Ok(native_checkpoint::TakeoverBegin::DrainTimeout(record)) => {
            return (format!("checkpoint=drain-timeout phase={} outstanding={}",
                record.phase.as_str(),
                record.drain.as_ref().map(|drain| drain.outstanding_at_deadline).unwrap_or(0)), false);
        }
        Err(error) => return (format!("checkpoint=failed error={error}"), false),
    };
    // Hold the established write gates across the journal inspection,
    // authority decision and restore. A timed-out manual lease worker retains
    // its write fence, so it cannot change the journal behind this decision.
    let result = native_checkpoint::with_takeover_gates(broker, |held| {
        // Fatal, unknown or reboot-pending policy forbids checkpoint recovery.
        let policy = arc_power_tauri::backend::tdr_policy::TdrPolicy::system(broker.native_store.root());
        policy.invalidate();
        let verdict = policy.cached();
        let request = native_checkpoint::TakeoverRequest {
            policy_allows: verdict.state == TdrState::Safe && !verdict.reboot_pending,
            ..request
        };
        Ok(native_checkpoint::settle_takeover_with_journal(store,
            broker.native_store.auto_oc_journal(), &stability.leases(),
            &broker.tuning_admissions, &request, record, || {
                let caps = arc_power_tauri::backend::services::recovery_capabilities_for_target(
                    &target.physical_target(), &broker.native_store)?;
                arc_power_tauri::backend::tuning_checkpoint::CheckpointIdentity::from_capabilities(
                    target.device_key(), &caps)
            }, |tuple| {
                let mut io = native_checkpoint::GatedTupleIo { broker, target: target.clone(), held };
                restore_and_verify(&mut io, tuple)
            }))
    });
    // The decision is durable (or honestly blocked) before the admission is
    // released.
    drop(session);
    let result = match result {
        Ok(result) => result,
        Err(error) => return (format!("checkpoint=blocked reason={error}"), false),
    };
    match result {
        Ok(native_checkpoint::TakeoverStep::Settled(record)) => (
            format!("checkpoint=restored authority={} axes={}",
                record.recovery.as_ref().map(|recovery| recovery.authority.as_str()).unwrap_or("none"),
                record.recovery.as_ref().map(|recovery| recovery.target_axes.len()).unwrap_or(0)),
            true,
        ),
        Ok(native_checkpoint::TakeoverStep::Blocked { record, reason }) => (
            format!("checkpoint=blocked phase={} reason={reason}",
                record.phase.as_str()),
            false,
        ),
        Ok(native_checkpoint::TakeoverStep::DrainTimeout(record)) => (
            format!("checkpoint=drain-timeout phase={} outstanding={}",
                record.phase.as_str(),
                record.drain.as_ref().map(|drain| drain.outstanding_at_deadline).unwrap_or(0)),
            false,
        ),
        Err(error) => (format!("checkpoint=failed error={error}"), false),
    }
}

/// Settle the GPU, then rebuild the view. The app keeps running: the stability
/// workload is stopped, the journal drives a verified restore, and the renderer
/// is told why its tuning panel closed. An ACTIVE sweep is the exception: its
/// render-process fault is recorded on the run and the view is left in place so
/// the runner can step back and retest instead of losing the sweep.
#[cfg(windows)]
fn restore_after_webview_process_failure(
    broker: &Arc<Broker>,
    app: &tauri::AppHandle,
    target: &str,
    kind: &str,
    process: &str,
) {
    append_diagnostic("webview2.log", &format!(
        "{} pid={} event=process-failed kind={} process={} target={}",
        wall_clock_ms(), std::process::id(), kind, process, target,
    ));
    // A GPU-process exit or an unresponsive renderer can corrupt what the user
    // sees while the workload counters stay clean. If a Stability run is
    // active, the event is RUN EVIDENCE: fail that window as `driver-fault` and
    // leave the view and the journal alone so the runner can step the axis back
    // and retest for 60 s. Reloading here would destroy the runner mid-sweep and
    // skip its restore/keep decision. With no run active this stays a host
    // notice plus the normal settle/reload path.
    let disposition = matches!(kind, "gpu-process-exited" | "render-process-unresponsive")
        .then(|| broker.stability.as_ref().map(|stability| stability.note_render_fault(kind)))
        .flatten();
    let run_evidence = disposition.as_ref().is_some_and(
        arc_power_tauri::backend::stability_runtime::RenderFaultDisposition::is_run_evidence);
    if run_evidence {
        append_diagnostic("webview2.log", &format!(
            "{} pid={} event=process-failed-run-evidence kind={} process={} target={}",
            wall_clock_ms(), std::process::id(), kind, process, target,
        ));
        // A challenge was issued: the runner has the deadline to prove it is
        // still alive. A timeout, a destroyed renderer or an invalid ack takes
        // the takeover path; a valid ack leaves the run to its classifier.
        if let Some(arc_power_tauri::backend::stability_runtime::RenderFaultDisposition::Challenged(challenge)) = disposition {
            schedule_liveness_expiry(broker.clone(), app.clone(), target.to_owned(),
                kind.to_owned(), process.to_owned(), challenge);
        }
        return;
    }
    if let Some(stability) = broker.stability.as_ref() {
        // No active sweep: settle the GPU before rebuilding the view.
        stability.shutdown();
    }
    // Bounded: `get-current-settings` has no timeout, and a wedged driver is
    // exactly the situation this path exists for. A refused admission means a
    // run or another recovery owns the GPU; the view still reloads and the
    // journal is kept for the next boot.
    // Snapshot the interrupted run BEFORE reconciliation may clear its
    // journal: the rebuilt renderer needs the run identity and tab even
    // when the restore below succeeds and removes the record.
    let interrupted = {
        use arc_power_tauri::backend::auto_oc_journal::{
            inspect_pending, interrupted_run, PendingJournal,
        };
        match inspect_pending(&broker.native_store.auto_oc_journal()) {
            PendingJournal::Exact(journal)
                if arc_power_tauri::backend::auto_oc::journal_pending(&journal) => {
                    interrupted_run(&journal)
                }
            _ => None,
        }
    };
    let session = admit_webview_fault_recovery(broker).ok();
    let authority = journal_authority(&session);
    let recovery = recover_auto_oc_journal_bounded(broker, authority, session);
    append_diagnostic("webview2.log", &format!(
        "{} pid={} event=process-failed-settled kind={} recovery={}",
        wall_clock_ms(), std::process::id(), kind, recovery,
    ));
    let note = json!({
        "reason": "The renderer/GPU process restarted.",
        "kind": kind,
        "process": process,
        "recovery": recovery,
        // The pre-recovery journal snapshot serializes as-is (camelCase):
        // its optional verified summary lets the rebuilt renderer offer an
        // explicit retest, and an old renderer simply ignores the field.
        "interruptedRun": interrupted.as_ref().map(|run| serde_json::to_value(run).unwrap_or(Value::Null)),
    });
    // Reload rather than destroy: the window, its bounds and role survive.
    // Whether the notice is delayed or immediate, it is sent exactly once.
    let reloaded = match app.get_webview_window(target) {
        Some(window) => match window.reload() {
            Ok(()) => true,
            Err(error) => {
                append_diagnostic("webview2.log", &format!(
                    "{} pid={} event=reload-failed kind={} error={error}",
                    wall_clock_ms(), std::process::id(), kind,
                ));
                false
            }
        },
        None => false,
    };
    deliver_restart_notice(app, target, note, reloaded);
}


#[cfg(windows)]
fn install_process_failure_handler(window: &tauri::WebviewWindow) -> tauri::Result<()> {
    let app = window.app_handle().clone();
    let target = window.label().to_owned();
    window.with_webview(move |platform| unsafe {
        let result = (|| {
            let view = platform.controller().CoreWebView2()?;
            let mut token = 0i64;
            let failure_app = app.clone();
            let failure_target = target.clone();
            view.add_ProcessFailed(&webview2_com::ProcessFailedEventHandler::create(Box::new(move |_, args| {
                use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PROCESS_FAILED_KIND;
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND(0);
                let kind_code = match args.as_ref().map(|args| args.ProcessFailedKind(&mut kind)) {
                    Some(Ok(())) => kind.0,
                    // An unreadable kind is not proof the UI is recoverable: only
                    // the browser and main-renderer exits are fatal.
                    _ => -1,
                };
                let kind_name = process_failure_kind_name(kind_code);
                let process = process_failure_name(args.as_ref());
                eprintln!("[webview2] process failed: kind={kind_name} ({kind_code}) process={process} target={failure_target}");
                if let Some(broker) = failure_app.try_state::<Arc<Broker>>() {
                    broker.host_event_to(&failure_target, "render-process-gone", json!({
                        "reason": "WebView2 process failed",
                        "kind": kind_name,
                        "kindCode": kind_code,
                        "process": process,
                        "fatal": process_failure_outcome(kind_code) == ProcessFailureOutcome::ShutDown,
                    }));
                    if failure_target != "main" {
                        if roles::role(&failure_target) == Some("splash") && !broker.mock_mode {
                            let transition = broker.startup_update.fatal();
                            publish_startup_update_transition(&failure_app, broker.inner().as_ref(), transition);
                        }
                        if let Some(window) = failure_app.get_webview_window(&failure_target) { let _ = window.destroy(); }
                        if roles::role(&failure_target) == Some("splash") && !broker.mock_mode {
                            dismiss_startup_splash_when_renderers_ready(&failure_app, broker.inner());
                        }
                        return Ok(());
                    }
                    match process_failure_outcome(kind_code) {
                        ProcessFailureOutcome::ShutDown => {
                            eprintln!("WebView2 process failed; stopping Arc Power through the service cleanup path. No operations will be replayed.");
                            // The renderer can no longer reliably display an error.
                            // Stop through the existing drain/fan/recording cleanup,
                            // rather than automatically recreating a GPU-writing UI.
                            let broker = broker.inner().clone();
                            let pid_app = failure_app.clone();
                            std::thread::spawn(move || {
                                if let Err(error) = broker.send(json!({"kind":"shutdown"})) {
                                    // Native-only builds have no service writer, so
                                    // the old `let _ =` left the user with a blank
                                    // window and no exit attribution.
                                    eprintln!("[webview2] shutdown request could not be delivered: {error}");
                                    broker.fail(&error);
                                    broker.close_failed(pid_app);
                                }
                            });
                        }
                        ProcessFailureOutcome::Survive => {
                            // The UI can be rebuilt. Settle the GPU first: cancel
                            // the stability workload, restore the pre-sweep tuple
                            // from the journal, then reload the view so the user
                            // sees why the tuning panel closed.
                            let broker = broker.inner().clone();
                            restore_after_webview_process_failure(&broker, &failure_app, &failure_target, kind_name, &process);
                        }
                    }
                }
                Ok(())
            })), &mut token)?;
            Ok::<(), webview2_com::Error>(())
        })();
        if let Err(error) = result {
            eprintln!("Cannot install WebView2 process failure handler; stopping through service cleanup: {error}");
            if let Some(broker) = app.try_state::<Arc<Broker>>() {
                if target != "main" {
                    broker.host_event_to(&target, "render-process-gone", json!({"reason":"WebView2 failure handler unavailable"}));
                    if roles::role(&target) == Some("splash") && !broker.mock_mode {
                        let transition = broker.startup_update.fatal();
                        publish_startup_update_transition(&app, broker.inner().as_ref(), transition);
                    }
                    if let Some(window) = app.get_webview_window(&target) { let _ = window.destroy(); }
                    if roles::role(&target) == Some("splash") && !broker.mock_mode {
                        dismiss_startup_splash_when_renderers_ready(&app, broker.inner());
                    }
                    return;
                }
                let broker = broker.inner().clone();
                std::thread::spawn(move || { let _ = broker.send(json!({"kind":"shutdown"})); });
            }
        }
    })
}

/// Hold a per-session named mutex for the process lifetime so a second Arc
/// Power launch exits instead of starting a duplicate tray, overlays, hotkeys
/// and recording engine. Returns `None` when another instance already owns it.
#[cfg(windows)]
fn acquire_single_instance() -> Option<windows_sys::Win32::Foundation::HANDLE> {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    let name: Vec<u16> = "Local\\ArcPower-SingleInstance-v1\0".encode_utf16().collect();
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    let error = unsafe { GetLastError() };
    if handle.is_null() { return None; }
    if error == ERROR_ALREADY_EXISTS {
        unsafe { CloseHandle(handle); }
        return None;
    }
    Some(handle)
}

#[cfg(not(windows))]
fn acquire_single_instance() -> Option<()> { None }

/// Wave 2 (TD7/R5): mock runs have no recording engine and no fixture media.
/// Every media request gets this deterministic, bounded 404 instead of a wait
/// on a broker channel a brokerless mock can never publish.
fn mock_media_unavailable_response() -> Result<tauri::http::Response<Vec<u8>>, String> {
    tauri::http::Response::builder()
        .status(404)
        .header("content-type", "text/plain; charset=utf-8")
        .header("cache-control", "no-store")
        .body(b"Media playback is unavailable in mock mode".to_vec())
        .map_err(|error| error.to_string())
}

fn main() {
    // The standard setup's uninstaller asks this binary for the profile-cleanup
    // decision. Answer argv after the panic hook (so a failure in this mode still
    // leaves panic.log) but before the boot-diagnostics write, the
    // portable-update handoff and every Tauri/WebView2/GPU initialisation: this
    // mode must never start the GUI.
    //
    // The early scan reads OsStrings: std::env::args() panics on a non-Unicode
    // argument, and a GUI launch that hit that here would die before the hook
    // was installed and leave no panic.log. Once the hook is in place the String
    // handlers below can keep using args().
    let cleanup_requested = std::env::args_os()
        .skip(1)
        .any(|argument| argument.to_string_lossy().starts_with(native_uninstall_policy_cli::SWITCH));
    if cleanup_requested {
        install_panic_hook();
        let cleanup_args: Vec<String> = std::env::args_os()
            .skip(1)
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        // The scan above matched, so this always answers. If those two
        // predicates ever diverge, exit here instead of falling through: the
        // code below treats the arguments as an ordinary launch and starts the
        // GUI, the one outcome this mode must never produce. 2 is the same
        // indeterminate code the query uses, which the setup refuses to read as
        // DELETE.
        if let Some(code) = native_uninstall_policy_cli::run_if_requested(&cleanup_args) {
            std::process::exit(code);
        }
        std::process::exit(2);
    } else {
        install_panic_hook();
    }
    // Debug-only read-only A380 identity diagnostic: one categorical JSON
    // report on stdout and exit before single-instance, profile/boot apply or
    // any Tauri/WebView2 startup. It never acquires apply locks and never
    // calls a waiver or setter.
    #[cfg(debug_assertions)]
    if std::env::args_os().skip(1).any(|argument| argument.to_string_lossy() == "--a380-identity-diagnostic") {
        let report = arc_power_tauri::backend::services::a380_identity_diagnostic();
        let mut stdout = std::io::stdout();
        let _ = writeln!(stdout, "{report}");
        let _ = stdout.flush();
        std::process::exit(0);
    }
    let launch_args: Vec<String> = std::env::args().skip(1).collect();
    // Boot attribution: the first line in host.log proves the diagnostics path
    // works and dates the process, which a release build has no stderr for.
    append_diagnostic("host.log", &format!(
        "{} pid={} event=boot",
        wall_clock_ms(), std::process::id(),
    ));
    match runtime::run_portable_update_if_requested(&launch_args) {
        Ok(Some(code)) => std::process::exit(code),
        Err(error) => {
            runtime::show_portable_update_error(&error);
            eprintln!("Arc Power portable update rejected: {error}");
            std::process::exit(1);
        },
        Ok(None) => {}
    }
    match registry_apply_helper::run_if_requested(&launch_args) {
        Ok(true) => return,
        Err(error) => { eprintln!("Arc Power registry helper rejected startup: {error}"); std::process::exit(1); },
        Ok(false) => {}
    }
    match runtime::run_installer_if_requested(&launch_args) {
        Ok(Some(code)) => std::process::exit(code),
        Err(error) => { eprintln!("Arc Power installer startup rejected: {error}"); std::process::exit(1); },
        Ok(None) => {}
    }
    match lifecycle::run_relaunch_waiter(&launch_args) {
        Ok(true) => return,
        Err(error) => { eprintln!("{error}"); std::process::exit(1); },
        _ => {}
    }
    // Only one Arc Power instance may own the tray, overlays, hotkeys and
    // recording engine. Mock runs (smoke/UI tests) are exempt so parallel
    // harnesses still work; a second real launch exits quietly.
    // Launch redirect guard (D2): a stale build must hand off to a strictly
    // newer registered Arc Power before it can claim the single-instance
    // mutex below or start the broker/backend. The internal worker modes
    // above (portable update, registry helper, installer handoff, relaunch
    // waiter) dispatch and exit before this point, and the
    // guard itself skips portable, mock, and already-redirected launches.
    // A spawn failure fails closed: starting the stale UI would silently
    // hide the newer registered build.
    match arc_power_tauri::backend::launch_redirect::run_early_launch_redirect_guard(&launch_args) {
        arc_power_tauri::backend::launch_redirect::LaunchRedirectOutcome::Continue => {}
        arc_power_tauri::backend::launch_redirect::LaunchRedirectOutcome::Redirected => std::process::exit(0),
        arc_power_tauri::backend::launch_redirect::LaunchRedirectOutcome::Failed(error) => {
            eprintln!("Arc Power launch redirect failed: {error}");
            std::process::exit(1);
        }
    }
    let test_launch = launch_args.iter().any(|arg| arg == "--mock");
    let _instance_guard = if test_launch { None } else { acquire_single_instance() };
    if !test_launch && _instance_guard.is_none() {
        eprintln!("Arc Power is already running.");
        std::process::exit(0);
    }
    if let Err(error) = lifecycle::validate_launch_args(&launch_args)
        .and_then(|_| lifecycle::prepare_mock_environment(&launch_args))
        .and_then(|_| lifecycle::clear_webview_cache_if_requested(&launch_args)) {
        eprintln!("Arc Power startup rejected: {error}"); std::process::exit(1);
    }
    let setup_launch_args = launch_args.clone();
    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![bridge_invoke, renderer_ready, renderer_failed, renderer_log, window_drag])
        .register_asynchronous_uri_scheme_protocol("arc-power-media", |context, request, responder| {
            let authorized = context.webview_label() == "main"
                && context.app_handle().get_webview_window("main").is_some_and(|window| authorize(&window).is_ok());
            let Some(state) = context.app_handle().try_state::<Arc<Broker>>().filter(|_| authorized) else {
                responder.respond(tauri::http::Response::builder().status(404).body(Vec::<u8>::new()).unwrap());
                return;
            };
            let broker = state.inner().clone();
            let mock = broker.mock_mode;
            std::thread::spawn(move || {
                let response = (|| -> Result<tauri::http::Response<Vec<u8>>, String> {
                    if mock { return mock_media_unavailable_response(); }
                    let url = protocol::media_source_url(&request.uri().to_string())?;
                    let method = request.method().as_str();
                    if !matches!(method, "GET" | "HEAD") { return Err("Unsupported media method".into()); }
                    let range = request.headers().get("range").and_then(|value| value.to_str().ok());
                    let media = arc_power_tauri::backend::recording_playback::serve(
                        &broker.native_store, &url, method, range, protocol::MAX_MEDIA_BODY)?;
                    let mut response = tauri::http::Response::builder().status(media.status);
                    for (name, value) in media.headers { response = response.header(name, value); }
                    response.body(media.body).map_err(|error| error.to_string())
                })().unwrap_or_else(|error| tauri::http::Response::builder().status(404).body(error.into_bytes()).unwrap());
                responder.respond(response);
            });
        })
        .setup(move |app| {
            let dialog_app = app.handle().clone();
            arc_power_tauri::backend::dialogs::set_dispatcher(move |task| {
                dialog_app.run_on_main_thread(move || task()).is_ok()
            });
            let navigation_app = app.handle().clone();
            let mut builder = tauri::WebviewWindowBuilder::new(app, "main", tauri::WebviewUrl::App("renderer/index.html".into()))
                .title("Arc Power").inner_size(1280.0, 820.0).min_inner_size(980.0, 640.0)
                .decorations(false).visible(false).background_color(tauri::webview::Color(7, 10, 28, 255))
                .on_navigation(move |url| {
                    let allowed = protocol::trusted_main_url(url);
                    if allowed {
                        if let Some(broker) = navigation_app.try_state::<Arc<Broker>>() {
                            broker.host_event("will-navigate", json!({}));
                        }
                    }
                    allowed
                })
                .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
                .on_page_load(|window, payload| {
                    if matches!(payload.event(), tauri::webview::PageLoadEvent::Started) {
                        if let Some(broker) = window.app_handle().try_state::<Arc<Broker>>() { broker.host_event("did-start-loading", json!({})); }
                    }
                });
            let port = lifecycle::ui_test_port(&std::env::args().skip(1).collect::<Vec<_>>()).map_err(std::io::Error::other)?.or_else(lifecycle::debug_port);
            builder = builder.additional_browser_args(&webview_browser_args(port));
            if let Some(port) = port {
                eprintln!("[dev] main WebView2 remote debugging on 127.0.0.1:{port}");
                builder = builder.devtools(true);
            }
            if let Ok(app_data) = std::env::var("APPDATA") {
                builder = builder.data_directory(PathBuf::from(app_data).join("ArcPowerTauriCache"));
            }
            let window = builder.build()?;
            if let Ok(hwnd) = window.hwnd() {
                arc_power_tauri::backend::dialogs::set_owner(hwnd.0 as isize);
            }
            let broker = Broker::start(app.handle().clone()).map_err(std::io::Error::other)?;
            let startup_splash_expected = should_start_native_startup_update(&broker, &setup_launch_args);
            let startup_main_reveal_expected = native_startup_reveal_expected(broker.mock_mode);
            broker.startup_main_reveal_expected.store(startup_main_reveal_expected, std::sync::atomic::Ordering::SeqCst);
            broker.startup_splash_expected.store(startup_splash_expected, std::sync::atomic::Ordering::SeqCst);
            if startup_splash_expected {
                match create_auxiliary_window(app.handle(), "splash-1000000", "splash", 0.0, 0.0, 500.0, 500.0, None) {
                    Ok(_) => {
                        start_startup_splash_ready_timeout(app.handle(), &broker);
                        start_native_startup_update(app.handle(), &broker);
                    }
                    Err(error) => {
                        eprintln!("Native startup splash unavailable: {error}");
                        let transition = broker.startup_update.fatal();
                        publish_startup_update_transition(app.handle(), &broker, transition);
                    }
                }
            }
            if !broker.mock_mode {
                match tray::create(app.handle(), &broker.native_store, broker.host_events.clone()) {
                    Ok(()) => broker.tray_available.store(true, std::sync::atomic::Ordering::SeqCst),
                    Err(error) => eprintln!("Native tray unavailable: {error}"),
                }
            }
            // Renderer readiness can arrive as soon as Broker::start registers
            // state. Publish the completed splash setup, then recheck any
            // readiness events that arrived during setup.
            broker.startup_configuration_ready.store(true, std::sync::atomic::Ordering::SeqCst);
            reconcile_failed_main_startup(app.handle(), &broker);
            // Mock never reaches the renderer-ready handoff, so reveal its main
            // window here: the compatibility service used to issue that window
            // operation and no longer runs.
            if broker.mock_mode { reveal_native_main_after_startup(app.handle(), &broker); }
            dismiss_startup_splash_when_renderers_ready(app.handle(), &broker);
            #[cfg(windows)]
            install_process_failure_handler(&window)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            let Some(state) = window.app_handle().try_state::<Arc<Broker>>() else { return; };
            let target = window.label();
            match event {
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    if target == "main" && !state.mock_mode {
                        if !state.allow_exit.load(std::sync::atomic::Ordering::SeqCst) {
                            api.prevent_close();
                            if let Some(main_window) = window.app_handle().get_webview_window("main") {
                                handle_native_main_close(window.app_handle(), &main_window, state.inner());
                            }
                        }
                    } else {
                        api.prevent_close();
                        if target == "main" && state.mock_mode {
                            // Mock runs have no tray, so the product close policy
                            // is a plain exit - never a hide or a broker "close".
                            if let Some(main_window) = window.app_handle().get_webview_window("main") {
                                handle_native_main_close(window.app_handle(), &main_window, state.inner());
                            }
                        } else if target == "main" && state.failed.load(std::sync::atomic::Ordering::SeqCst) {
                            state.inner().close_failed(window.app_handle().clone());
                        } else if roles::role(target) == Some("tray-menu") {
                            // The menu is a reusable hidden surface, never a
                            // closing window; CloseRequested only dismisses it.
                            crate::tray_menu::hide(window.app_handle(), false, false);
                        } else if roles::role(target) == Some("splash") && !state.mock_mode {
                            let (allowed, transition) = state.startup_update.close();
                            publish_startup_update_transition(window.app_handle(), state.inner().as_ref(), transition);
                            if allowed {
                                let _ = window.destroy();
                                dismiss_startup_splash_when_renderers_ready(window.app_handle(), state.inner());
                            }
                        } else {
                            state.host_event_to(target, "close", json!({}));
                        }
                    }
                }
                tauri::WindowEvent::Focused(focused) => {
                    if let Ok(minimized) = window.is_minimized() { state.host_event_to(target, if minimized { "minimize" } else { "restore" }, json!({})); }
                    state.host_event_to(target, if *focused { "focus" } else { "blur" }, json!({}));
                    if roles::role(target) == Some("tray-menu") {
                        if *focused {
                            crate::tray_menu::focus_gained();
                        } else {
                            // Focus belongs to the new click target, not us.
                            crate::tray_menu::hide(window.app_handle(), false, true);
                        }
                    }
                }
                tauri::WindowEvent::Resized(_) | tauri::WindowEvent::Moved(_) => {
                    if target == "main" {
                        if window.is_minimized().unwrap_or(false) {
                            crate::tray::suspend_main_webview(window.app_handle());
                        } else if window.is_visible().unwrap_or(false) {
                            crate::tray::resume_main_webview(window.app_handle());
                        }
                    }
                    if let Ok(minimized) = window.is_minimized() { state.host_event_to(target, if minimized { "minimize" } else { "restore" }, json!({})); }
                    let scale = window.scale_factor().unwrap_or(1.0);
                    let position = window.outer_position().ok().map(|p| p.to_logical::<f64>(scale));
                    let size = window.inner_size().ok().map(|s| s.to_logical::<f64>(scale));
                    state.host_event_to(target, "maximized-changed", json!({"maximized":window.is_maximized().unwrap_or(false)}));
                    if target == "main" && recovered_lock(&state.writer).is_none() {
                        emit_native_window_event(window.app_handle(), "main", "window:maximized-changed",
                            json!({"maximized": window.is_maximized().unwrap_or(false)}));
                    }
                    if let (Some(position), Some(size)) = (position, size) {
                        state.host_event_to(target, "bounds-changed", json!({"bounds":{"x":position.x,"y":position.y,"width":size.width,"height":size.height}}));
                    }
                }
                tauri::WindowEvent::Destroyed => {
                    if roles::role(target) == Some("tray-menu") {
                        crate::tray_menu::window_destroyed(window.app_handle());
                    }
                    if roles::role(target) == Some("recording-status-pill") {
                        if let Some(pill) = state.recording_status_pill.as_ref() { pill.window_destroyed(target); }
                    } else if roles::role(target) == Some("splash") && !state.mock_mode {
                        let transition = state.startup_update.unexpected_splash_destroyed();
                        publish_startup_update_transition(window.app_handle(), state.inner().as_ref(), transition);
                        dismiss_startup_splash_when_renderers_ready(window.app_handle(), state.inner());
                    }
                    state.host_event_to(target, "destroyed", json!({}));
                }
                _ => {}
            }
        })
        .build(tauri::generate_context!()).expect("Arc Power native host initialization failed");
    app.run(|app, event| {
        if let tauri::RunEvent::ExitRequested { api, .. } = &event {
            if let Some(broker) = app.try_state::<Arc<Broker>>() {
                if !broker.allow_exit.load(std::sync::atomic::Ordering::SeqCst) {
                    api.prevent_exit();
                    if broker.failed.load(std::sync::atomic::Ordering::SeqCst) { broker.inner().close_failed(app.clone()); }
                }
            }
        }
        if let tauri::RunEvent::Exit = event {
            // Tauri can leave the loop (last window closed) without any tagged
            // app.exit site. Attribute that exit too, or a release build loses
            // the reason entirely.
            exit_log_write("event-loop-exit", 0);
            if let Some(broker) = app.try_state::<Arc<Broker>>() { broker.shutdown(); }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_blocking_pool_covers_profile_transfer_file_channels_and_existing_channels() {
        for channel in [
            "intel-driver-download-start",
            "intel-driver-install",
            "registry-catalog",
            "registry-apply",
            "recording-choose-folder",
            "monitor-log-choose-folder",
            "game-catalog-add",
            "profiles-export-file",
            "profiles-import-file",
            "postprocess-sharpening:select-window",
            "arc-super-resolution:set",
        ] {
            assert!(
                native_invoke_uses_blocking_pool(channel, false),
                "{channel} must use the blocking pool in non-mock mode"
            );
            assert!(
                !native_invoke_uses_blocking_pool(channel, true),
                "{channel} must not take the non-mock blocking branch in mock mode"
            );
        }
        for channel in ["profiles-export", "profiles-import", "unknown"] {
            assert!(
                !native_invoke_uses_blocking_pool(channel, false),
                "{channel} must keep its existing dispatch"
            );
        }
    }

    #[test]
    fn shared_webview_browser_arguments_cannot_diverge() {
        let source = include_str!("main.rs");
        let production = source.rsplit_once("\n#[cfg(test)]").unwrap().0;
        assert_eq!(production.matches(".additional_browser_args(&webview_browser_args(port))").count(), 2,
            "both WebView builders must use the shared browser arguments");
        assert_eq!(production.matches(".additional_browser_args(").count(), 2,
            "do not introduce a divergent browser-argument override");
        for expected in ["--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection",
            "--autoplay-policy=no-user-gesture-required", "--disable-background-timer-throttling",
            "--disable-backgrounding-occluded-windows", "--disable-renderer-backgrounding"] {
            assert!(production.contains(expected), "missing browser argument {expected}");
            assert!(webview_browser_args(None).contains(expected));
        }
        assert_eq!(webview_browser_args(Some(9222)), format!("{} --remote-debugging-port=9222 --remote-debugging-address=127.0.0.1", webview_browser_args(None)));
    }

    struct TrayActivationFixture(std::path::PathBuf);

    impl TrayActivationFixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("arc-tray-activation-{:032x}", rand::random::<u128>()));
            std::fs::create_dir(&root).unwrap();
            Self(root)
        }

        fn store(&self) -> arc_power_tauri::backend::native_store::NativeStore {
            arc_power_tauri::backend::native_store::NativeStore::new(self.0.clone(), "advanced").unwrap()
        }
    }

    impl Drop for TrayActivationFixture {
        fn drop(&mut self) {
            if self.0.parent() == Some(std::env::temp_dir().as_path()) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    fn native_store_call(
        store: &arc_power_tauri::backend::native_store::NativeStore,
        method: &str,
        args: Value,
    ) -> Value {
        let encoded = arc_power_tauri::backend::wire::encode_json(&args).unwrap();
        let result = store.invoke(method, &encoded).unwrap();
        arc_power_tauri::backend::wire::decode(&result).unwrap().into_json().unwrap()
    }

    /// Seed the persisted documents the boot coordinator reads: one saved
    /// profile row plus a settings document carrying the start-at-boot intent.
    fn seed_boot_documents(
        store: &arc_power_tauri::backend::native_store::NativeStore,
        oc_on_boot: Option<bool>,
    ) {
        native_store_call(store, "save-profile", json!([{
            "id": "profile-1",
            "name": "Boot",
            "deviceKey": "pci:test",
            "settings": {},
        }]));
        let mut settings = native_store_call(store, "load-settings", json!([]));
        match oc_on_boot {
            Some(value) => settings["ocOnBoot"] = json!(value),
            None => { settings.as_object_mut().unwrap().remove("ocOnBoot"); }
        }
        settings["activeProfileIds"] = json!({"pci:test": "profile-1"});
        native_store_call(store, "save-settings", json!([settings]));
    }

    #[test]
    fn native_store_json_decodes_the_persisted_boot_documents() {
        let fixture = TrayActivationFixture::new();
        let store = fixture.store();
        seed_boot_documents(&store, Some(true));
        let settings = native_store_json(&store, "load-settings").unwrap();
        assert_eq!(
            settings["ocOnBoot"], json!(true),
            "boot intent must read as a plain boolean, got {settings}"
        );
        assert_eq!(settings["activeProfileIds"]["pci:test"], json!("profile-1"));
        let profiles = native_store_json(&store, "load-profiles").unwrap();
        assert_eq!(
            profiles.as_array().map(Vec::len), Some(1),
            "profiles must decode to an array, got {profiles}"
        );
        assert_eq!(profiles[0]["id"], json!("profile-1"));
    }

    #[test]
    fn native_store_json_reads_stored_false_and_absent_boot_intent_as_data() {
        let fixture = TrayActivationFixture::new();
        let store = fixture.store();
        seed_boot_documents(&store, Some(false));
        let settings = native_store_json(&store, "load-settings").unwrap();
        assert_eq!(settings["ocOnBoot"], json!(false));
        assert_eq!(
            settings.get("ocOnBoot").and_then(Value::as_bool), Some(false),
            "a stored false must read as false rather than as a missing key"
        );

        // A document written before the intent key existed has no key at all.
        assert!(!boot_intent_enabled(&json!({})), "an absent intent is not enabled");
        // The settings schema seeds the default, so a re-read never leaves the
        // boot gate dependent on a missing key.
        seed_boot_documents(&store, None);
        let settings = native_store_json(&store, "load-settings").unwrap();
        assert_eq!(settings["ocOnBoot"], json!(false));
        assert!(!boot_intent_enabled(&settings));
    }

    static BOOT_DIAGNOSTIC_TEST_LOCK: Mutex<()> = Mutex::new(());

    /// Capture the phases the boot coordinator records while `run` executes.
    /// Diagnostics tests serialize on the module lock because the writer is a
    /// process-global.
    fn capture_boot_diagnostics<T>(run: impl FnOnce() -> T) -> (T, Vec<&'static str>) {
        let _serial = BOOT_DIAGNOSTIC_TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let (sender, receiver) = mpsc::sync_channel(64);
        *BOOT_DIAGNOSTIC.lock().unwrap_or_else(|error| error.into_inner()) = Some(sender);
        let value = run();
        *BOOT_DIAGNOSTIC.lock().unwrap_or_else(|error| error.into_inner()) = None;
        let mut phases = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            if let BootDiagnosticEvent::Phase(phase, _) = event { phases.push(phase); }
        }
        (value, phases)
    }

    #[test]
    fn boot_apply_reads_the_persisted_intent_instead_of_reporting_disabled() {
        use arc_power_tauri::backend::host_apply::BootApplyStatus;
        let fixture = TrayActivationFixture::new();
        let store = fixture.store();

        seed_boot_documents(&store, Some(true));
        let (documents, phases) = capture_boot_diagnostics(|| {
            boot_apply_documents(&store, "boot-apply", true)
        });
        match documents {
            BootApplyDocuments::Ready { settings, profiles } => {
                assert_eq!(settings["ocOnBoot"], json!(true));
                assert_eq!(settings["activeProfileIds"]["pci:test"], json!("profile-1"));
                assert_eq!(profiles.len(), 1);
                assert_eq!(profiles[0]["id"], json!("profile-1"));
            }
            BootApplyDocuments::Disabled => {
                panic!("a stored ocOnBoot=true intent must not disable the boot apply")
            }
            BootApplyDocuments::Failed => panic!("seeded boot documents must be readable"),
        }
        assert!(phases.contains(&"intent-enabled"), "phases: {phases:?}");
        assert!(!phases.contains(&"intent-disabled"), "phases: {phases:?}");

        // Negative control: the same read decides the branch from the data.
        seed_boot_documents(&store, Some(false));
        let (documents, phases) = capture_boot_diagnostics(|| {
            boot_apply_documents(&store, "boot-apply", true)
        });
        assert!(matches!(documents, BootApplyDocuments::Disabled));
        assert!(phases.contains(&"intent-disabled"), "phases: {phases:?}");
        assert!(!phases.contains(&"intent-enabled"), "phases: {phases:?}");
        let report = boot_apply_report_store().snapshot().expect("Disabled report");
        assert_eq!(report.status, BootApplyStatus::Disabled);
        assert!(report.ok, "a disabled intent is a deliberate no-op, not a failure");
    }

    #[test]
    fn tray_apply_reads_the_same_documents_without_the_boot_intent_gate() {
        let fixture = TrayActivationFixture::new();
        let store = fixture.store();
        seed_boot_documents(&store, Some(false));
        let (documents, phases) = capture_boot_diagnostics(|| {
            boot_apply_documents(&store, "tray-apply", false)
        });
        match documents {
            BootApplyDocuments::Ready { settings, profiles } => {
                assert_eq!(settings["ocOnBoot"], json!(false));
                assert_eq!(profiles.len(), 1, "the profile array must decode for the tray too");
            }
            BootApplyDocuments::Disabled => panic!("the tray path never gates on ocOnBoot"),
            BootApplyDocuments::Failed => panic!("seeded tray documents must be readable"),
        }
        assert!(phases.is_empty(), "the tray path records no boot phases: {phases:?}");
    }
    #[test]
    fn boot_report_route_prefers_the_native_owner_and_never_queries_a_broker() {
        // Elevated non-mock runs with a native boot worker read the native
        // report store.
        assert_eq!(
            boot_apply_outcome_route(true, false),
            BootApplyOutcomeRoute::NativeReport
        );
        assert_eq!(
            boot_apply_outcome_route(true, true),
            BootApplyOutcomeRoute::NoReport,
            "mock runs never query a compatibility broker"
        );
        assert_eq!(
            boot_apply_outcome_route(false, false),
            BootApplyOutcomeRoute::NoReport,
            "without a native owner there is no outcome source"
        );
    }

    #[test]
    fn an_unelevated_packaged_run_still_records_the_boot_apply_witness() {
        use arc_power_tauri::backend::boot_diagnostics::Owner;
        use arc_power_tauri::backend::native_system::BuildKind;
        // Elevated packaged and elevated dev runs own the apply.
        assert_eq!(boot_diagnostic_owner(BuildKind::Installed, false, true), Some(Owner::NATIVE));
        // The silent no-op from the field report now names itself.
        assert_eq!(boot_diagnostic_owner(BuildKind::Installed, false, false), Some(Owner::UNELEVATED));
        assert_eq!(boot_diagnostic_owner(BuildKind::Portable, false, false), Some(Owner::UNELEVATED));
        // Dev runs and mock runs are not a boot path and must not replace the
        // user's real witness.
        assert_eq!(boot_diagnostic_owner(BuildKind::Dev, false, false), None);
        assert_eq!(boot_diagnostic_owner(BuildKind::Installed, true, false), None);
    }

    #[test]
    fn failed_active_map_save_restores_the_profile_key_and_keeps_old_mapping() {
        let fixture = TrayActivationFixture::new();
        let store = fixture.store();
        native_store_call(&store, "save-profile", json!([{
            "id":"p1","name":"Profile","deviceKey":"gpu-old","settings":{}
        }]));
        let mut settings = store.settings_store().load_settings().unwrap();
        settings["activeProfileIds"] = json!({"gpu-old":"p1"});
        store.settings_store().save_settings(&settings).unwrap();

        let mut state_seen_by_tray_rebuild = None;
        let failure = canonicalize_and_persist_tray_profile_activation_with(
            &store,
            "p1",
            "gpu-new",
            || Err(TrayProfileActivationError {
                message: "injected settings persistence failure".into(),
                settings_committed: false,
            }),
            || {
                let profiles = native_store_call(&store, "load-profiles", json!([]));
                let settings = store.settings_store().load_settings().unwrap();
                state_seen_by_tray_rebuild = Some((
                    profiles[0]["deviceKey"].clone(),
                    settings["activeProfileIds"].clone(),
                ));
            },
        ).unwrap_err();
        assert_eq!(failure, "injected settings persistence failure");
        assert_eq!(state_seen_by_tray_rebuild, Some((
            json!("gpu-old"),
            json!({"gpu-old":"p1"}),
        )));

        let profiles = native_store_call(&store, "load-profiles", json!([]));
        let final_settings = store.settings_store().load_settings().unwrap();
        assert_eq!(
            profiles[0]["deviceKey"],
            "gpu-old",
            "a failed active-map save must not strand the profile on the new GPU key"
        );
        assert_eq!(final_settings["activeProfileIds"], json!({"gpu-old":"p1"}));
    }

    #[test]
    fn profile_delete_between_canonicalization_and_activation_commit_cannot_leave_ghost_mapping() {
        let fixture = TrayActivationFixture::new();
        let store = fixture.store();
        native_store_call(&store, "save-profile", json!([{
            "id":"p1","name":"Profile","deviceKey":"gpu-old","settings":{}
        }]));
        let mut settings = store.settings_store().load_settings().unwrap();
        settings["activeProfileIds"] = json!({"gpu-old":"p1"});
        settings["activeProfileId"] = json!("p1");
        store.settings_store().save_settings(&settings).unwrap();

        let activation_result = canonicalize_and_persist_tray_profile_activation_without_save_queue(
            &store,
            "p1",
            "gpu-new",
            || {
                // This callback is after key canonicalization and before the
                // active-map commit; make the delete in that exact gap.
                let canonicalized = native_store_call(&store, "load-profiles", json!([]));
                assert_eq!(canonicalized[0]["deviceKey"], "gpu-new");
                let delete_args =
                    arc_power_tauri::backend::wire::encode_json(&json!(["p1"])).unwrap();
                arc_power_tauri::backend::services::invoke(
                    "profiles-delete",
                    &delete_args,
                    arc_power_tauri::backend::services::ServiceContext {
                        build_kind: arc_power_tauri::backend::native_system::BuildKind::Dev,
                        mock_mode: false,
                        store: &store,
                    },
                )
                .expect("native profiles-delete route")
                .unwrap();
                arc_power_tauri::backend::settings_patch::save_profile_activation_with_status(
                    &store,
                    "p1",
                    "gpu-new",
                    arc_power_tauri::backend::native_system::BuildKind::Dev,
                    true,
                )
                .map_err(|error| TrayProfileActivationError {
                    message: error.message,
                    settings_committed: error.settings_committed,
                })
            },
            || {},
        );

        let profiles = native_store_call(&store, "load-profiles", json!([]));
        let final_settings = store.settings_store().load_settings().unwrap();
        assert!(profiles.as_array().unwrap().is_empty());
        assert_eq!(
            final_settings["activeProfileIds"],
            json!({}),
            "activation must not re-add an active-map entry for a deleted profile"
        );
        assert_ne!(
            final_settings["activeProfileId"],
            json!("p1"),
            "activation must not restore the legacy scalar for a deleted profile"
        );
        let activation_error = activation_result.unwrap_err();
        assert!(
            activation_error.contains("no longer available"),
            "the deleted profile should fail commit-time validation: {activation_error}"
        );
    }

    #[test]
    fn tray_profile_dispatch_rebuilds_the_gutter_after_every_outcome() {
        use std::cell::RefCell;
        // A refused or ignored click returns `true` without persisting an
        // activation; a delegated click returns `false` and falls through to the
        // broker. In every case the window `CheckMenuItem` has already flipped
        // itself (muda toggles the state before emitting `MenuEvent`), so the
        // tray must be re-derived from settings after the dispatch or it keeps a
        // profile marked active that the store never accepted.
        let stages = RefCell::new(Vec::new());
        for owned in [true, false] {
            stages.borrow_mut().clear();
            let result = dispatch_tray_profile_apply(
                "p1",
                |profile_id| {
                    assert_eq!(profile_id, "p1");
                    stages.borrow_mut().push("apply");
                    owned
                },
                || stages.borrow_mut().push("refresh"),
            );
            assert_eq!(result, owned, "the dispatch result still reaches the caller");
            assert_eq!(*stages.borrow(), ["apply", "refresh"],
                "the tray rebuild must run after every dispatch outcome");
        }
    }

    #[test]
    fn tray_key_canonicalization_waits_for_import_preimage_commit_and_preserves_both_changes() {
        use std::sync::mpsc;
        use std::time::Duration;

        let fixture = TrayActivationFixture::new();
        let store = fixture.store();
        native_store_call(&store, "save-profile", json!([{
            "id": "p1",
            "name": "Profile",
            "createdAt": "2026-01-01T00:00:00.000Z",
            "deviceKey": "gpu-old",
            "settings": {"powerLimitW": 210},
        }]));

        std::thread::scope(|scope| {
            let (import_snapshot_tx, import_snapshot_rx) = mpsc::channel();
            let (release_import_tx, release_import_rx) = mpsc::channel();
            let import_store = &store;
            scope.spawn(move || {
                arc_power_tauri::backend::settings_patch::with_save_queue(|| {
                    let mut imported = native_store_call(import_store, "load-profiles", json!([]));
                    imported[0]["settings"]["powerLimitW"] = json!(230);
                    imported.as_array_mut().unwrap().push(json!({
                        "id": "imported-profile",
                        "name": "Imported",
                        "createdAt": "2026-01-01T00:00:00.000Z",
                        "deviceKey": "gpu-b",
                        "settings": {"powerLimitW": 180},
                    }));
                    import_snapshot_tx.send(()).unwrap();
                    release_import_rx.recv().unwrap();
                    native_store_call(import_store, "save-profiles", json!([imported]));
                    Ok(())
                }).unwrap();
            });
            import_snapshot_rx.recv_timeout(Duration::from_secs(2)).unwrap();

            let (activation_started_tx, activation_started_rx) = mpsc::channel();
            let (activation_done_tx, activation_done_rx) = mpsc::channel();
            let activation_store = &store;
            scope.spawn(move || {
                activation_started_tx.send(()).unwrap();
                let result = canonicalize_and_persist_tray_profile_activation_with(
                    activation_store,
                    "p1",
                    "gpu-new",
                    || {
                        arc_power_tauri::backend::settings_patch::save_profile_activation_with_status_under_save_queue(
                            activation_store,
                            "p1",
                            "gpu-new",
                            arc_power_tauri::backend::native_system::BuildKind::Dev,
                            true,
                        ).map_err(|error| TrayProfileActivationError {
                            message: error.message,
                            settings_committed: error.settings_committed,
                        })
                    },
                    || {},
                );
                activation_done_tx.send(result).unwrap();
            });
            activation_started_rx.recv_timeout(Duration::from_secs(2)).unwrap();

            let early_activation = match activation_done_rx.recv_timeout(Duration::from_secs(1)) {
                Ok(result) => Some(result),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(error) => panic!("tray activation worker disconnected: {error}"),
            };
            release_import_tx.send(()).unwrap();
            let activation_result = early_activation.clone().unwrap_or_else(|| {
                activation_done_rx.recv_timeout(Duration::from_secs(2)).unwrap()
            });

            assert!(
                early_activation.is_none(),
                "tray key canonicalization must wait until the import commits its pre-image"
            );
            assert!(activation_result.is_ok());
        });

        let profiles = native_store_call(&store, "load-profiles", json!([]));
        let settings = store.settings_store().load_settings().unwrap();
        let profile = profiles.as_array().unwrap().iter()
            .find(|profile| profile["id"] == "p1").unwrap();
        assert_eq!(profile["deviceKey"], "gpu-new");
        assert_eq!(profile["settings"]["powerLimitW"], 230);
        assert!(profiles.as_array().unwrap().iter()
            .any(|profile| profile["id"] == "imported-profile"));
        assert_eq!(settings["activeProfileIds"]["gpu-new"], "p1");
    }

    #[test]
    fn post_commit_rebuild_error_does_not_restore_the_profile_key() {
        let fixture = TrayActivationFixture::new();
        let store = fixture.store();
        native_store_call(&store, "save-profile", json!([{
            "id":"p1","name":"Profile","deviceKey":"gpu-old","settings":{}
        }]));
        let mut settings = store.settings_store().load_settings().unwrap();
        settings["activeProfileIds"] = json!({"gpu-old":"p1"});
        store.settings_store().save_settings(&settings).unwrap();

        let error = canonicalize_and_persist_tray_profile_activation_with(
            &store,
            "p1",
            "gpu-new",
            || {
                store.settings_store().activate_profile("p1", "gpu-new").unwrap();
                Err(TrayProfileActivationError {
                    message: "injected tray rebuild failure".into(),
                    settings_committed: true,
                })
            },
            || {},
        ).unwrap_err();
        assert_eq!(error, "injected tray rebuild failure");

        let profiles = native_store_call(&store, "load-profiles", json!([]));
        let final_settings = store.settings_store().load_settings().unwrap();
        assert_eq!(profiles[0]["deviceKey"], "gpu-new");
        assert_eq!(final_settings["activeProfileIds"], json!({"gpu-old":"p1","gpu-new":"p1"}));
    }

    #[test]
    fn tray_activation_marks_only_a_fully_applied_profile() {
        use arc_power_tauri::backend::host_apply::{HostApplyOutcome, HostRefusalKind};
        let settings = json!({"activeProfileIds":{"gpu-other":"p-other"}});
        let no_planner_refusals = false;
        let applied = HostApplyOutcome::Applied {
            result: json!({"ok":true}),
            state: json!({}),
        };
        assert_eq!(
            tray_profile_activation_patch(&applied, no_planner_refusals, &settings, "p-new", "gpu-current"),
            Some(json!({
                "activeProfileIds":{"gpu-other":"p-other","gpu-current":"p-new"},
                "activeProfileId":"p-new"
            }))
        );
        let partial_plan = HostApplyOutcome::Applied {
            result: json!({"ok":true}),
            state: json!({}),
        };
        assert_eq!(
            tray_profile_activation_patch(&partial_plan, true, &settings, "p-new", "gpu-current"),
            None,
            "a native plan that refused controls is not a complete profile activation"
        );
        let already_applied = HostApplyOutcome::AlreadyApplied {
            result: json!({"ok":true}),
            state: json!({}),
        };
        assert!(tray_profile_activation_patch(&already_applied, false, &settings, "p-new", "gpu-current").is_some());
        let refused = HostApplyOutcome::Refused {
            reason: "partial apply".into(),
            per_control: json!({"powerLimitW":{"ok":true},"fanMode":{"ok":false}}),
            kind: HostRefusalKind::Driver,
        };
        assert_eq!(tray_profile_activation_patch(&refused, false, &settings, "p-new", "gpu-current"), None);
        assert_eq!(
            tray_profile_activation_patch(
                &HostApplyOutcome::delegate("preflight declined"),
                false,
                &settings,
                "p-new",
                "gpu-current",
            ),
            None
        );
    }

    #[test]
    fn mock_tray_rebuild_is_a_no_op_success_and_real_runs_rebuild() {
        let mut rebuilt = false;
        let result = handle_native_tray_rebuild("tray-rebuild", true, || {
            rebuilt = true;
            Ok(json!({"ok":true}))
        });
        assert_eq!(result, Some(Ok(json!({"ok":true}))));
        assert!(!rebuilt, "mock runs have no tray to rebuild");

        let mut real_rebuild = false;
        assert_eq!(
            handle_native_tray_rebuild("tray-rebuild", false, || {
                real_rebuild = true;
                Ok(json!({"ok":true}))
            }),
            Some(Ok(json!({"ok":true})))
        );
        assert!(real_rebuild);

        let mut unrelated_rebuild = false;
        assert_eq!(
            handle_native_tray_rebuild("profiles-save", true, || {
                unrelated_rebuild = true;
                Ok(json!({"ok":true}))
            }),
            None
        );
        assert!(!unrelated_rebuild);
    }

    fn authorized_events() -> HashMap<String, HashSet<String>> {
        HashMap::from([
            ("advanced-overlay".to_owned(),
                ["advanced-overlay:settings", "device:state-updated"].into_iter().map(str::to_owned).collect()),
            ("overlay".to_owned(), ["overlay:settings"].into_iter().map(str::to_owned).collect()),
            ("main".to_owned(), ["advanced-overlay:settings", "overlay:settings"].into_iter().map(str::to_owned).collect()),
        ])
    }

    #[test]
    fn native_advanced_overlay_forwards_unmigrated_channels_through_main() {
        assert_eq!(broker_forward_target("advanced-overlay", "advanced-overlay-1000000000000", false), "main");
        assert_eq!(broker_forward_target("advanced-overlay", "advanced-overlay-1000000000000", true),
            "advanced-overlay-1000000000000");
        assert_eq!(broker_forward_target("overlay", "overlay-1000000", false), "overlay-1000000");
        assert_eq!(broker_forward_target("main", "main", false), "main");
    }

    #[test]
    fn fps_poll_is_served_for_every_authorized_role_only() {
        // The software HUD is the `overlay` role, not `main`; both are
        // authorized for `fps-poll` and must be answered natively. Every other
        // role, and every mock run, stays on the compatibility route.
        for (role, channel, mock, expected) in [
            ("main", "fps-poll", false, true),
            ("overlay", "fps-poll", false, true),
            ("advanced-overlay", "fps-poll", false, false),
            ("recording-toast", "fps-poll", false, false),
            ("splash", "fps-poll", false, false),
            ("main", "fps-poll", true, false),
            ("overlay", "fps-poll", true, false),
            ("main", "apply-settings", false, false),
            ("overlay", "telemetry-latest", false, false),
        ] {
            assert_eq!(native_fps_poll_owned(role, channel, mock), expected,
                "{role}/{channel}/mock={mock}");
        }
    }

    #[test]
    fn an_unclaimed_apply_in_a_native_only_build_names_the_refusal() {
        assert_eq!(unclaimed_apply_refusal("apply-settings", "main", false),
            Some("This control is not supported by this build; no GPU settings were written."));
        assert_eq!(unclaimed_apply_refusal("apply-settings", "main", true), None,
            "a compatibility writer takes the declined shape");
        assert_eq!(unclaimed_apply_refusal("get-capabilities", "main", false), None);
        assert_eq!(unclaimed_apply_refusal("apply-settings", "overlay", false), None);
    }

    #[test]
    fn native_fps_poll_ownership_matches_the_generated_contract() {
        let contract: Value = serde_json::from_str(CONTRACT).unwrap();
        let roles = contract["roleChannels"].as_object().unwrap();
        for (role, channels) in roles {
            let authorized = channels.as_array().unwrap().contains(&json!("fps-poll"));
            assert_eq!(native_fps_poll_owned(role, "fps-poll", false), authorized,
                "{role} must own fps-poll iff its allow-list authorizes it");
        }
    }

    #[test]
    fn mock_media_requests_get_a_bounded_explicit_404() {
        let response = mock_media_unavailable_response().unwrap();
        assert_eq!(response.status(), 404);
        assert!(response.body().len() <= protocol::MAX_MEDIA_BODY,
            "the mock 404 body must stay inside the bounded media limit");
        assert_eq!(response.headers()["content-type"], "text/plain; charset=utf-8");
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(response.body(), b"Media playback is unavailable in mock mode");
    }

    #[test]
    fn native_window_close_is_main_owned_and_non_main_roles_stay_delegated() {
        use arc_power_tauri::backend::wire;
        use std::cell::Cell;
        let no_args = wire::encode_json(&json!([])).unwrap();
        let extra_arg = wire::encode_json(&json!([true])).unwrap();
        let closes = Cell::new(0);
        let failures = Cell::new(0);
        let reply = native_window_close_request("window-close", "main", &no_args,
            || { closes.set(closes.get() + 1); true }, || failures.set(failures.get() + 1)).unwrap();
        assert_eq!(reply, Some(json!({"t":"undefined"})));
        assert_eq!(closes.get(), 1);

        assert_eq!(native_window_close_request("window-close", "overlay", &no_args,
            || { closes.set(closes.get() + 1); true }, || failures.set(failures.get() + 1)).unwrap(), None);
        assert_eq!(closes.get(), 1, "non-main requests must stay delegated");
        assert!(native_window_close_request("window-close", "main", &extra_arg,
            || { closes.set(closes.get() + 1); true }, || failures.set(failures.get() + 1)).is_err());
        assert_eq!(closes.get(), 1, "invalid payload must not emit a close event");
        assert_eq!(failures.get(), 0, "invalid args and delegated requests must not request shutdown");
    }

    #[test]
    fn native_window_close_queue_failure_requests_bounded_shutdown() {
        use arc_power_tauri::backend::wire;
        use std::cell::Cell;
        let no_args = wire::encode_json(&json!([])).unwrap();
        let shutdowns = Cell::new(0);
        let error = native_window_close_request("window-close", "main", &no_args,
            || false, || shutdowns.set(shutdowns.get() + 1)).unwrap_err();
        assert!(error.contains("close event could not be queued"));
        assert_eq!(shutdowns.get(), 1, "a dropped close event must enter the close-failed cleanup path");
    }

    #[test]
    fn advanced_overlay_event_fanout_is_role_and_channel_authorized() {
        let role_events = authorized_events();
        let labels = vec![
            "main".to_owned(),
            "advanced-overlay-1000000".to_owned(),
            "advanced-overlay-1000001".to_owned(),
            "overlay-1000000".to_owned(),
            "advanced-overlay-bad".to_owned(),
        ];
        for mock_mode in [false, true] {
            assert_eq!(advanced_overlay_event_targets("advanced-overlay:settings", mock_mode, &role_events, labels.iter()),
                vec!["advanced-overlay-1000000", "advanced-overlay-1000001"]);
            assert_eq!(advanced_overlay_event_targets("device:state-updated", mock_mode, &role_events, labels.iter()),
                vec!["advanced-overlay-1000000", "advanced-overlay-1000001"]);
            assert!(advanced_overlay_event_targets("overlay:settings", mock_mode, &role_events, labels.iter()).is_empty());
            assert!(advanced_overlay_event_targets("not-authorized", mock_mode, &role_events, labels.iter()).is_empty());
        }
    }

    #[test]
    fn advanced_overlay_channels_are_native_in_mock_and_normal_runs() {
        use arc_power_tauri::backend::advanced_overlay::{
            AdvancedOverlayHub, CLOSE_CHANNEL, GET_STATE_CHANNEL, TOGGLE_CHANNEL,
        };
        for channel in [GET_STATE_CHANNEL, TOGGLE_CHANNEL, CLOSE_CHANNEL] {
            assert!(AdvancedOverlayHub::should_handle(channel, false));
            assert!(AdvancedOverlayHub::should_handle(channel, true));
        }
        assert!(!AdvancedOverlayHub::should_handle("overlay:toggle", true));
        assert!(!AdvancedOverlayHub::should_handle("advanced-overlay:settings", true));
    }

    #[test]
    fn mock_advanced_overlay_hotkey_is_inert_and_panel_requires_isolated_root() {
        let hotkey = advanced_overlay_hotkey_callback(true);
        assert!(!hotkey("Control+P"));
        assert!(!hotkey("Alt+F9"));
        assert!(!hotkey("None"));

        let root = std::env::temp_dir().join(format!("ArcPower-Tauri-Mock-{:032x}", rand::random::<u128>()));
        let appdata = root.join("Roaming");
        let store_root = appdata.join("ArcPower");
        assert!(mock_advanced_overlay_root_allowed(Some(&root), Some(&appdata), &store_root));
        assert!(!mock_advanced_overlay_root_allowed(None, Some(&appdata), &store_root));
        assert!(!mock_advanced_overlay_root_allowed(Some(&root), None, &store_root));
        let real_appdata = std::path::Path::new("C:\\Users\\example\\AppData\\Roaming");
        assert!(!mock_advanced_overlay_root_allowed(Some(&root), Some(real_appdata), &store_root));
        assert!(!mock_advanced_overlay_root_allowed(Some(&root), Some(&appdata), real_appdata));
        let relative = std::path::Path::new("ArcPower-Tauri-Mock-relative");
        assert!(!mock_advanced_overlay_root_allowed(Some(relative), Some(&appdata), &store_root));
    }

    #[test]
    fn stability_status_event_is_main_only_and_wire_encoded() {
        use arc_power_tauri::backend::wire;
        let payload = stability_status_event(&json!({"runId":"run-1","state":"running"}));
        assert_eq!(stability_status_target(), "main");
        assert_eq!(payload["channel"], json!("stability:status"));
        let args = wire::decode(&payload["args"]).unwrap().into_json().unwrap();
        assert_eq!(args[0]["runId"], json!("run-1"));
        assert_eq!(args[0]["state"], json!("running"));

        let contract: Value = serde_json::from_str(CONTRACT).unwrap();
        let roles = contract["roleEvents"].as_object().unwrap();
        assert!(roles["main"].as_array().unwrap().contains(&json!("stability:status")));
        for role in ["overlay", "advanced-overlay", "splash", "recording-toast", "recording-status-pill"] {
            assert!(!roles[role].as_array().unwrap().contains(&json!("stability:status")),
                "stability:status must not reach the {role} role");
        }
    }

    #[test]
    fn stability_runtime_channels_are_native_but_only_outside_mock_mode() {
        use arc_power_tauri::backend::stability_runtime::StabilityRuntime;
        for channel in ["stability-run-start", "stability-run-status", "stability-run-cancel",
            "stability-run-liveness-ack"] {
            assert!(StabilityRuntime::handles(channel));
            assert!(StabilityRuntime::should_handle(channel, false));
            assert!(!StabilityRuntime::should_handle(channel, true), "{channel} must delegate in mock mode");
        }
        assert!(!StabilityRuntime::should_handle("stability-reports-list", false));
    }

    #[test]
    fn settings_cache_payload_carries_the_whole_snapshot() {
        assert_eq!(settings_cache_payload(Some(json!({"closeToTray": true}))),
            Some(json!({"settings": {"closeToTray": true}})));
        // An unpublished cache publishes nothing rather than an empty snapshot.
        assert_eq!(settings_cache_payload(None), None);
    }

    #[test]
    fn recording_snapshot_reconciliation_is_cadence_bounded() {
        let start = Instant::now();
        assert!(recording_snapshot_due(None, start));
        assert!(!recording_snapshot_due(Some(start), start + Duration::from_millis(249)));
        assert!(recording_snapshot_due(Some(start), start + Duration::from_millis(250)));
    }

    #[test]
    fn recording_state_events_prefer_latest_snapshot_and_fall_back_on_contention() {
        let event = json!({"running": false});
        let latest = json!({"running": true});
        assert_eq!(prefer_latest_recording_state(Some(latest.clone()), event.clone()), latest);
        assert_eq!(prefer_latest_recording_state(None, event.clone()), event);
    }

    #[test]
    fn recording_pill_startup_fails_closed_on_settings_error_and_accepts_later_valid_value() {
        assert!(!recording_pill_enabled(Err("settings parse failed".into())));
        assert!(!recording_pill_enabled(Ok(json!({"overlayRecordingPill": false}))));
        assert!(!recording_pill_enabled(Ok(json!({"overlayRecordingPill": "invalid"}))));
        assert!(recording_pill_enabled(Ok(json!({"overlayRecordingPill": true}))));
        assert!(recording_pill_enabled_value(&json!({"overlayRecordingPill": true})));
        assert_eq!(recording_pill_settings_payload(&json!({"overlayRecordingPill": true, "recordingToastsEnabled": false})),
            Some(json!({"enabled": true, "toastsEnabled": false})));
        assert_eq!(recording_pill_settings_payload(&json!({"overlayRecordingPill": "invalid"})), None);
    }

    #[test]
    fn recording_pill_publication_reads_current_snapshot_under_lock() {
        let lock = std::sync::Mutex::new(());
        let settings = std::sync::Mutex::new(json!({"overlayRecordingPill": false}));
        let published = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            let guard = lock.lock().unwrap();
            let worker = scope.spawn(|| publish_recording_pill_snapshot(&lock,
                || Some(settings.lock().unwrap().clone()),
                |value| published.lock().unwrap().push(value)));
            *settings.lock().unwrap() = json!({"overlayRecordingPill": true});
            drop(guard);
            worker.join().unwrap();
        });
        assert_eq!(*published.lock().unwrap(), vec![json!({"overlayRecordingPill": true})]);
    }

    #[test]
    fn native_pill_readiness_does_not_wait_on_unrelated_device_manifest() {
        assert!(!wait_for_device_manifest_before_renderer_ready(Some("recording-status-pill"), true));
        assert!(wait_for_device_manifest_before_renderer_ready(Some("recording-status-pill"), false));
        assert!(!wait_for_device_manifest_before_renderer_ready(Some("tray-menu"), false));
        assert!(wait_for_device_manifest_before_renderer_ready(Some("advanced-overlay"), true));
        assert!(wait_for_device_manifest_before_renderer_ready(Some("main"), false));
        assert!(!wait_for_device_manifest_before_renderer_ready(Some("splash"), false));
    }

    #[test]
    fn native_splash_handoff_waits_for_both_renderers_in_either_order_and_skips_mock() {
        for (main_first, order) in [
            (true, [(true, false), (true, true)]),
            (false, [(false, true), (true, true)]),
        ] {
            let ready = order.map(|(main_ready, splash_ready)| {
                startup_splash_dismissal_ready(false, main_ready, splash_ready)
            });
            assert_eq!(ready, [false, true], "main_first={main_first}");
        }
        assert!(!startup_splash_dismissal_ready(true, true, true));
        assert!(!startup_splash_dismissal_ready(false, false, true));
        assert!(!startup_splash_dismissal_ready(false, true, false));
    }

    #[test]
    fn successful_settings_save_refreshes_registration_then_polls_overlay() {
        let order = std::sync::Mutex::new(Vec::new());
        let result: Result<Value, String> = Ok(json!({"saved": true}));
        refresh_after_settings_save("profiles-settings-save", false, &result,
            || order.lock().unwrap().push("reload"),
            || order.lock().unwrap().push("poll"));
        assert_eq!(*order.lock().unwrap(), vec!["reload", "poll"]);
        assert_eq!(result, Ok(json!({"saved": true})));
    }

    #[test]
    fn failed_mock_or_unrelated_saves_do_not_refresh() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let refreshes = AtomicUsize::new(0);
        let refresh = || { refreshes.fetch_add(1, Ordering::SeqCst); };
        let failed: Result<Value, String> = Err("save failed".into());
        refresh_after_settings_save("profiles-settings-save", false, &failed, &refresh, &refresh);
        refresh_after_settings_save("profiles-settings-save", true, &Ok(json!({})), &refresh, &refresh);
        refresh_after_settings_save("get-capabilities", false, &Ok(json!({})), &refresh, &refresh);
        assert_eq!(refreshes.load(Ordering::SeqCst), 0);
    }

    /// Production source only: everything before the module's own test block,
    /// so the expected tags in the test below are never counted as exit sites.
    /// `main.rs` also has earlier `#[cfg(test)]` modules; the final test module
    /// is the one at the end of the file.
    fn production_source(source: &str) -> &str {
        source.rsplit_once("\n#[cfg(test)]").map(|(production, _)| production).unwrap_or(source)
    }

    #[test]
    fn broker_lock_recovery_returns_the_guard_instead_of_panicking() {
        // The defect: a panic on any thread while a broker lock is held used to
        // poison it, and the next `.unwrap()` — on the pipe-reader thread in
        // `fail()` — killed response delivery for every in-flight request.
        let lock = std::sync::Mutex::new(Some(41u32));
        let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = lock.lock().unwrap();
            panic!("poisoned while the broker lock was held");
        }));
        assert!(poisoned.is_err(), "the fixture must raise the panic that poisons");
        assert!(lock.lock().is_err(), "the fixture must actually poison the lock");
        assert_eq!(*recovered_lock(&lock), Some(41),
            "a poisoned broker lock recovers the last written state instead of panicking");
    }

    #[test]
    fn broker_source_never_unwraps_a_writer_child_or_pending_lock() {
        const MAIN: &str = include_str!("main.rs");
        let source = production_source(MAIN);
        for field in ["writer", "pending", "child"] {
            let unwrapped = format!(".{field}.lock().unwrap()");
            assert!(!source.contains(&unwrapped),
                "broker `{field}` must go through recovered_lock(&..), never {unwrapped}");
        }
        // `writer` and `child` have no bare lock left. The only bare `pending`
        // locks are the two maintenance drains, which already fail closed with an
        // explicit error because a poisoned request queue cannot be proven empty.
        for (field, expected) in [("writer", 0), ("child", 0), ("pending", 2)] {
            let bare = source.split(format!(".{field}.lock()").as_str()).count() - 1;
            assert_eq!(bare, expected,
                "unexpected bare `{field}` lock sites; recover it or document the explicit failure");
        }
        assert!(source.contains("\"Broker request queue is unavailable during maintenance\""),
            "the maintenance drain must keep failing closed on a poisoned request queue");
    }

    #[test]
    fn diagnostics_append_and_create_the_file() {
        let dir = std::env::temp_dir().join(format!("arc-diagnostics-{:032x}", rand::random::<u128>()));
        append_diagnostic_at(&dir, "exit.log", "1 pid=2 reason=tray-quit code=0");
        append_diagnostic_at(&dir, "exit.log", "3 pid=2 reason=host-exit code=0");
        let text = std::fs::read_to_string(dir.join("exit.log")).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "appends, never truncates");
        assert_eq!(lines[0], "1 pid=2 reason=tray-quit code=0");
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn exit_and_panic_log_lines_carry_attribution() {
        let exit = exit_file_line(1_700_000_000_000, 4242, "close-failed", 0);
        assert_eq!(exit, "1700000000000 pid=4242 reason=close-failed code=0");
        let panic = panic_file_line(1_700_000_000_001, 4242, "main", "src/main.rs:1:2", "boom");
        assert_eq!(panic, "1700000000001 pid=4242 thread=main location=src/main.rs:1:2 message=boom");
    }

    #[cfg(windows)]
    #[test]
    fn the_restart_notice_has_one_native_send_and_no_writer_dependency() {
        const MAIN: &str = include_str!("main.rs");
        let source = production_source(MAIN);
        assert_eq!(source.matches("render-process-restarted").count(), 1,
            "the notice must have exactly one channel send site");
        assert!(source.contains("emit_native_window_event(app, target, \"render-process-restarted\", note)"),
            "the notice must go straight to the WebView");
        let start = source.find("fn restore_after_webview_process_failure").expect("restore fn");
        let end = source[start..].find("fn install_process_failure_handler")
            .map(|offset| start + offset).expect("next fn");
        let body = &source[start..end];
        assert!(!body.contains("writer"),
            "the device-loss notice must not depend on the compatibility writer");
        assert!(!body.contains("host_event_to"),
            "the notice must not use the compatibility host-event queue");
        assert_eq!(body.matches("deliver_restart_notice(").count(), 1,
            "one delivery call per failure, never two");
    }

    #[cfg(windows)]
    #[test]
    fn the_restart_notice_is_delayed_after_a_reload_and_immediate_when_it_fails() {
        // Exactly one arm runs, so the notice fires exactly once in both dev
        // (writer present) and packaged (no writer) builds.
        assert_eq!(restart_notice_delivery(true), RestartNoticeDelivery::AfterReload);
        assert_eq!(restart_notice_delivery(false), RestartNoticeDelivery::Immediate);
    }

    #[cfg(windows)]
    #[test]
    fn the_device_loss_restore_uses_the_bounded_journal_path() {
        const MAIN: &str = include_str!("main.rs");
        let source = production_source(MAIN);
        let start = source.find("fn restore_after_webview_process_failure").expect("restore fn");
        let end = source[start..].find("fn install_process_failure_handler")
            .map(|offset| start + offset).expect("next fn");
        let body = &source[start..end];
        assert!(body.contains("recover_auto_oc_journal_bounded("),
            "a wedged driver must not hang the device-loss restore");
        assert!(!body.contains("recover_auto_oc_journal("),
            "the unbounded recovery must not be used here");
    }

    #[cfg(windows)]
    #[test]
    fn boot_and_shutdown_recover_through_the_bounded_admitted_worker() {
        const MAIN: &str = include_str!("main.rs");
        let source = production_source(MAIN);
        // Boot hands its admitted session to the bounded worker, so a wedged
        // driver cannot hold the boot thread past the 35 s bound.
        assert!(source.contains("recover_auto_oc_journal_bounded(&boot_broker, authority, boot_session)"),
            "boot recovery must run bounded under the admitted session");
        // Shutdown is the same bounded worker, admitted as a non-boot owner: a
        // manual lease is skipped BEFORE the wait, so shutdown never waits on
        // the finalizer's own lease.
        assert!(source.contains("recover_auto_oc_journal_bounded(&strong, authority, session)"),
            "shutdown recovery must be admitted and bounded");
        // The unbounded form exists only INSIDE the bounded worker: its own
        // call and its spawn-failure fallback. No call site may reach it.
        let bounded = source.find("fn recover_auto_oc_journal_bounded(").expect("bounded fn");
        let unbounded = source.find("fn recover_auto_oc_journal(").expect("unbounded fn");
        assert!(bounded < unbounded, "the bounded worker is defined first");
        assert_eq!(source[bounded..unbounded].matches("recover_auto_oc_journal(").count(), 2,
            "only the worker's own call and its spawn-failure fallback use the unbounded form");
    }

    #[test]
    fn only_browser_and_render_process_exits_are_fatal() {
        use webview2_com::Microsoft::Web::WebView2::Win32::*;
        assert_eq!(process_failure_outcome(COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED.0),
            ProcessFailureOutcome::ShutDown);
        assert_eq!(process_failure_outcome(COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED.0),
            ProcessFailureOutcome::ShutDown);
        for kind in [
            COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED.0,
            COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE.0,
            COREWEBVIEW2_PROCESS_FAILED_KIND_UTILITY_PROCESS_EXITED.0,
            COREWEBVIEW2_PROCESS_FAILED_KIND_SANDBOX_HELPER_PROCESS_EXITED.0,
            COREWEBVIEW2_PROCESS_FAILED_KIND_UNKNOWN_PROCESS_EXITED.0,
            -1,
        ] {
            assert_eq!(process_failure_outcome(kind), ProcessFailureOutcome::Survive,
                "kind {kind} must not shut the app down");
        }
        assert_eq!(process_failure_kind_name(COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED.0),
            "gpu-process-exited");
    }

    #[test]
    fn the_apply_deadline_error_is_distinct_and_names_the_stalled_write() {
        let message = native_apply_deadline_error(Duration::from_secs(10));
        assert!(message.starts_with("native-apply-deadline:"), "{message}");
        assert!(message.contains("10000 ms"), "{message}");
        assert!(message.contains("still in flight"), "{message}");
        assert!(message.contains("stays queued"), "{message}");
        // A different failure must never be mistaken for the deadline.
        assert!(native_apply_deadline_error(Duration::from_millis(750)).contains("750 ms"));
    }


    #[test]
    fn device_lost_driver_errors_are_recognised() {
        assert!(is_device_lost_error("DXGI_ERROR_DEVICE_REMOVED (0x887A0005)"));
        assert!(is_device_lost_error("the device removed the submission"));
        assert!(is_device_lost_error("Device hung"));
        assert!(!is_device_lost_error("the driver refused the requested clock"));
        assert!(!is_device_lost_error("read-back mismatch at point #3"));
    }


    #[test]
    fn exit_attribution_line_has_the_artifact_format() {
        assert_eq!(exit_line("tray-quit", 0), "[exit] reason=tray-quit code=0");
        assert_eq!(exit_line("broker-failed", 1), "[exit] reason=broker-failed code=1");
    }

    #[test]
    fn every_deliberate_exit_has_exactly_one_stable_reason_tag() {
        const MAIN: &str = include_str!("main.rs");
        const TRAY: &str = include_str!("tray.rs");
        let source = [production_source(MAIN), production_source(TRAY)].concat();
        assert!(source.contains("broker-exited-clean"), "production_source must include the late exit sites");
        let tags = [
            "broker-exited-clean",
            "broker-failed",
            "close-failed",
            "driver-install-quit",
            "host-exit",
            "host-relaunch",
            "native-clear-cache-restart",
            "native-maintenance-reset-failed",
            "native-maintenance-restart",
            "tray-quit",
        ];
        for tag in tags {
            assert_eq!(source.matches(&format!("exit_log_write(\"{tag}\"")).count(), 1,
                "exit tag {tag} must be written by exactly one exit site");
        }
        assert_eq!(source.matches("app.exit(").count(), tags.len(),
            "every app exit site must be attributable");
    }

    fn encoded(value: &Value) -> Value {
        arc_power_tauri::backend::wire::encode_json(value).expect("wire encode")
    }

    #[test]
    fn native_temperature_finish_accepts_not_applied_profile_refusal_without_poisoning() {
        // This is the native-only equivalent of the saved Overclock profile
        // path: the native preflight refused before any setter, and the lease
        // must be released as not-applied rather than treated as a cache fault.
        let saved_profile_temperature_refusal = json!({
            "ok": false,
            "perControl": {"tempLimitC": {
                "ok": false,
                "errorCode": "unsupported",
                "message": "Native temperature apply declined before the setter."
            }}
        });
        assert_eq!(validate_native_temperature_finish(
            "not-applied", None, &saved_profile_temperature_refusal,
        ).unwrap(), false);
        assert!(validate_native_temperature_finish(
            "not-applied", Some(90.0), &saved_profile_temperature_refusal,
        ).is_err(), "a claimed setter attempt cannot be finished as not-applied");
        assert!(validate_native_temperature_finish(
            "not-applied", None, &json!({"ok": false, "perControl": {"tempLimitC": {
                "ok": false, "errorCode": "out-of-range"
            }}}),
        ).is_err(), "a driver refusal must carry an attempted value and use completed");
    }

    #[test]
    fn native_temperature_finish_accepts_completed_apply_and_driver_refusal() {
        assert_eq!(validate_native_temperature_finish("completed", Some(90.0), &json!({
            "ok": true, "perControl": {"tempLimitC": {"ok": true, "readBackEqual": true}}
        })).unwrap(), false);
        assert_eq!(validate_native_temperature_finish("completed", Some(101.0), &json!({
            "ok": false, "perControl": {"tempLimitC": {"ok": false, "errorCode": "out-of-range"}}
        })).unwrap(), true);
        assert!(validate_native_temperature_finish("completed", None, &json!({
            "ok": true, "perControl": {"tempLimitC": {"ok": false, "errorCode": "out-of-range"}}
        })).is_err(), "driver refusal requires attempted value");
    }

    #[test]
    fn native_temperature_finish_accepts_an_unverified_sentinel_as_completed() {
        // The bundled Alchemist getter reports its stock 90 C sentinel after an
        // accepted extended write. The host must release that lease as
        // completed (the setter ran) without treating it as a driver refusal
        // and without poisoning the temperature refusal cache.
        let unverified = json!({
            "ok": false,
            "perControl": {"tempLimitC": {
                "ok": false, "errorCode": "readback-unverified", "readBackEqual": false,
                "readBackUnavailable": true, "verification": "unverified",
                "readBackSentinel": 90.0, "stateMayHaveChanged": true,
            }}
        });
        assert_eq!(validate_native_temperature_finish("completed", Some(110.0), &unverified).unwrap(), false);
        assert!(validate_native_temperature_finish("completed", None, &unverified).is_ok(),
            "an unverified write still releases the lease; only out-of-range refusals need a ceiling");
    }

    #[test]
    fn saved_overclock_profile_lease_finishes_stock_and_advanced_mixed_apply_without_broker_retry() {
        // Use the actual persisted Overclock values reported for this device,
        // then fake only the native result and lease operations. This
        // covers the renderer route, begin wire contract, apply decision,
        // finish validator, and native-only response policy without GPU calls.
        let target_fixture: Value = serde_json::from_str(include_str!("backend/fixtures/profile-apply-parity.json")).unwrap();
        let fixture_case = target_fixture["cases"].as_array().unwrap().iter()
            .find(|case| case["name"] == "temperature-bearing profile apply with a granted native lease")
            .unwrap();
        let fixture_wire = &target_fixture["values"][fixture_case["wire"].as_u64().unwrap() as usize];
        let fixture_args = arc_power_tauri::backend::wire::decode(fixture_wire).unwrap().into_json().unwrap();
        let saved_settings = json!({
            "powerLimitW": 114,
            "gpuVoltOffsetV": 30,
            "gpuFreqOffsetMhz": 150,
            "tempLimitC": 100,
            "vramFreqOffsetGts": 2400,
            "fanMode": "auto",
        });
        let saved_wire = encoded(&json!([0, saved_settings, {
            "profileApply": true,
            "expectedTarget": fixture_args[2]["expectedTarget"],
        }]));
        let request = arc_power_tauri::backend::services::native_profile_apply_request(&saved_wire).unwrap().unwrap();
        assert_eq!(request.requested_temperature, Some(100.0));
        assert_eq!(request.settings, saved_settings);
        for local_mode in ["stock", "advanced"] {
            // The saved profile is gated as advanced; local mode remains part
            // of the broker lease snapshot identity in either user selection.
            let request_id = "b".repeat(32);
            let lease_id = "a".repeat(64);
            let mut target = request.physical_target.clone();
            target["id"] = json!(request.device_id);
            target["electronOrdinal"] = json!(request.device_id);
            target["deviceKey"] = json!(request.device_key);
            let caps_index = fixture_case["caps"].as_u64().unwrap() as usize;
            let caps = &target_fixture["values"][caps_index];
            let snapshot = json!({
                "type":"temperature-refusal-cache:begin",
                "schemaVersion":1,
                "epoch":"c".repeat(32),
                "transactionSequence":1,
                "cacheGeneration":0,
                "target":target,
                "ranges":{"tempLimitC":caps["ranges"]["tempLimitC"]},
                "requestedSettings":{"tempLimitC":request.requested_temperature},
                "cache":{"status":"available", "ceilings":{"tempLimitC":null}},
                "ocMode":local_mode,
                "extendedControls":caps["extendedControls"],
            });
            let begin_reply = encoded(&json!({
                "requestId": request_id,
                "leaseId": lease_id,
                "snapshot": snapshot,
            }));
            let (begun_id, begun_snapshot) = begin_temperature_lease(&begin_reply, &request_id).unwrap();
            assert_eq!(begun_id, lease_id);
            let begun_snapshot = wire_plain_json(&begun_snapshot).unwrap();
            assert_eq!(begun_snapshot["requestedSettings"]["tempLimitC"], 100.0);
            assert_eq!(begun_snapshot["ocMode"], local_mode);

            // Electron's verified mixed-profile policy applies non-W/C
            // controls and marks unavailable V1 controls unsupported.
            let native_reply = json!({
                "result": {"ok":false, "perControl":{
                    "powerLimitW":{"ok":false,"errorCode":"unsupported"},
                    "gpuVoltOffsetV":{"ok":true,"readBackEqual":true},
                    "gpuFreqOffsetMhz":{"ok":true,"readBackEqual":true},
                    "tempLimitC":{"ok":false,"errorCode":"unsupported"},
                    "vramFreqOffsetGts":{"ok":true,"readBackEqual":true},
                    "fanMode":{"ok":true,"readBackEqual":true},
                }},
                "state": null,
                "extendedUnavailable": true,
                "extendedUnavailablePartial": true,
            });
            let decision = temperature_lease_decision(&Ok(Some((Ok(encoded(&native_reply)), None))), "test panic");
            let finish_count = std::cell::Cell::new(0);
            let fallback_count = std::cell::Cell::new(0);
            let reply = settle_temperature_lease(
                decision,
                false,
                |outcome, result, attempted| {
                    assert_eq!(outcome, "completed");
                    assert_eq!(attempted, None);
                    assert_eq!(validate_native_temperature_finish(outcome, attempted, result)?, false);
                    finish_count.set(finish_count.get() + 1);
                    Ok(())
                },
                |_| panic!("known refusal must not poison the cache"),
                || { fallback_count.set(fallback_count.get() + 1); Err("broker unavailable".into()) },
                profile_temperature_finish,
            );
            assert_eq!(reply.unwrap(), encoded(&native_reply), "mode={local_mode}");
            assert_eq!(finish_count.get(), 1, "mode={local_mode}");
            assert_eq!(fallback_count.get(), 0, "mode={local_mode}");
        }

        // A missing native reply has no known refusal to return. It fails with
        // a bounded diagnostic instead of attempting an unavailable broker.
        let result = settle_temperature_lease(
            TemperatureLeaseDecision::NoReply,
            false,
            |outcome, result, attempted| {
                assert_eq!(outcome, "not-applied");
                assert_eq!(validate_native_temperature_finish(outcome, attempted, result)?, false);
                Ok(())
            },
            |_| {},
            || Err("broker unavailable".into()),
            profile_temperature_finish,
        );
        assert!(result.unwrap_err().contains("no GPU settings were changed"));
    }

    #[test]
    fn native_temperature_lease_producer_round_trips_into_consumer_for_direct_and_profile() {
        use arc_power_tauri::backend::wire::{decode, encode_json};
        let physical = json!({
            "deviceKey":"pci:0x00008086:0x0000e20b@3:0.0",
            "pciVendorId":"0x00008086","pciDeviceId":"0x0000e20b",
            "bdf":{"bus":3,"device":0,"function":0},"luid":"0x00000001:0x00000002"
        });
        let caps = json!({
            "ocMode":"stock","extendedControls":{},
            "ranges":{"tempLimitC":{"units":"C","min":60,"max":100,"step":1}}
        });
        let profile_fixture: Value = serde_json::from_str(include_str!("backend/fixtures/profile-apply-parity.json")).unwrap();
        let profile_case = profile_fixture["cases"].as_array().unwrap().iter()
            .find(|case| case["name"] == "temperature-bearing profile apply with a granted native lease").unwrap();
        let profile_wire = &profile_fixture["values"][profile_case["wire"].as_u64().unwrap() as usize];
        let profile_args = decode(profile_wire).unwrap().into_json().unwrap();
        let profile_request = arc_power_tauri::backend::services::native_profile_apply_request(
            &encode_json(&json!([0, profile_args[1].clone(), profile_args[2].clone()])).unwrap(),
        ).unwrap().unwrap();
        let alchemist = json!({
            "deviceKey":"pci:0x00008086:0x000056a0@3:0.0",
            "pciVendorId":"0x00008086","pciDeviceId":"0x000056a0",
            "bdf":{"bus":3,"device":0,"function":0},"luid":"0x00000001:0x00000002"
        });
        let cases = [
            ("direct", json!({"tempLimitC":95}), physical.clone(), physical.clone()),
            ("profile", json!({"tempLimitC":profile_request.requested_temperature}), profile_request.physical_target, physical.clone()),
            // A-series advanced temperature leases carry the same Celsius
            // control contract while their actual setter remains on the
            // existing legacy V1 route.
            ("alchemist-celsius", json!({"tempLimitC":105}), alchemist.clone(), alchemist),
        ];
        for (label, requested, proof, expected_target) in cases {
            let target = native_temperature_lease_target(&proof, 0, expected_target["deviceKey"].as_str().unwrap());
            let snapshot = native_temperature_lease_begin_snapshot(
                "0123456789abcdef0123456789abcdef", 7, 2, target, caps["ranges"]["tempLimitC"].clone(),
                requested.clone(), None, Value::Null, &caps,
            );
            // This is the real native producer helper and the real native
            // consumer validator, joined by the tagged wire codec.
            let encoded = encode_json(&snapshot).unwrap();
            let decoded = decode(&encoded).unwrap();
            let validation = arc_power_tauri::backend::services::validate_temperature_lease_snapshot_for_target(
                &decoded, 0, &requested, &expected_target,
            );
            assert!(validation.is_ok(), "{label} begin contract must validate: {validation:?}");
            let begin_plain = wire_plain_json(&decoded).unwrap();
            let refusal = json!({"ok":false,"perControl":{"tempLimitC":{
                "ok":false,"errorCode":"out-of-range"
            }}});
            let finish = native_temperature_lease_finish_reply(
                "a".repeat(64).as_str(), &begin_plain, 3, Some(94.0), "committed", Some(95.0), refusal.clone(),
            );
            let finish_wire = encode_json(&finish).unwrap();
            assert!(temperature_finish_ack_matches(
                &finish_wire, "a".repeat(64).as_str(), &decoded, &refusal, Some(95.0),
            ), "{label} driver-refusal finish must match the real native ack consumer");

            let mut wrong_ordinal = snapshot.clone();
            wrong_ordinal["target"]["electronOrdinal"] = json!(1);
            let wrong = decode(&encode_json(&wrong_ordinal).unwrap()).unwrap();
            assert!(arc_power_tauri::backend::services::validate_temperature_lease_snapshot_for_target(
                &wrong, 0, &requested, &expected_target,
            ).is_err(), "{label} mismatched ordinal must fail before native setters");
        }
    }

    #[test]
    fn failed_native_temperature_transaction_activation_cancels_reserved_fifo_slot() {
        let cancelled = std::cell::Cell::new(false);
        let result = activate_native_temperature_transaction(
            "request", "token",
            |request, token| {
                assert_eq!((request, token), ("request", "token"));
                Err("activation rejected".into())
            },
            |request| {
                assert_eq!(request, "request");
                cancelled.set(true);
                Ok(())
            },
        );
        assert_eq!(result.unwrap_err(), "activation rejected");
        assert!(cancelled.get(), "the begin reservation must be released on activation failure");

        let result = activate_native_temperature_transaction(
            "request", "token",
            |_, _| Err("activation rejected".into()),
            |_| Err("cancel acknowledgement lost".into()),
        );
        assert!(result.unwrap_err().contains("transaction cancellation also failed"),
            "cleanup failure must be reported instead of claiming the FIFO was released");

        let ack = native_temperature_cancel_ack("request", None, |request| {
            assert_eq!(request, "request");
            Ok(false)
        }).unwrap();
        assert_eq!(ack["cancelled"], false,
            "a missing lease-map entry must not fabricate a successful cancellation ack");
        assert!(native_temperature_cancel_ack("request", None, |_| Err("coordinator unavailable".into())).is_err(),
            "a coordinator error must reach the caller");
    }

    fn decision(
        execution: &Result<Option<(Result<Value, String>, Option<f64>)>, ()>,
    ) -> TemperatureLeaseDecision {
        temperature_lease_decision(execution, "test panic")
    }

    #[test]
    fn pre_setter_mode_refusals_decline_instead_of_poisoning_the_cache() {
        // The mode/ceiling gate answers before any setter with an out-of-range
        // entry that carries no capability ceiling. Publishing that as a
        // driver refusal is rejected by the lease finish contract and poisons
        // the process-wide refusal cache, so it must finish not-applied and
        // hand the authoritative envelope back to the broker.
        let temperature = encoded(&json!({
            "result": {"ok": false, "perControl": {"tempLimitC": {
                "ok": false, "errorCode": "out-of-range", "message": "above ceiling",
            }}},
            "state": null,
            "ocModeRefused": true,
        }));
        assert!(matches!(
            decision(&Ok(Some((Ok(temperature), None)))),
            TemperatureLeaseDecision::DeclineBeforeSetter { .. }
        ));
        // A power-only above-ceiling profile refuses with no tempLimitC entry
        // at all: same pre-setter decline, never the unknown finish.
        let power_only = encoded(&json!({
            "result": {"ok": false, "perControl": {"powerLimitW": {
                "ok": false, "errorCode": "out-of-range", "message": "above ceiling",
            }}},
            "state": null,
            "ocModeRefused": true,
        }));
        assert!(matches!(
            decision(&Ok(Some((Ok(power_only), None)))),
            TemperatureLeaseDecision::DeclineBeforeSetter { .. }
        ));
        // The same envelope after a setter attempt is never a decline.
        let after_setter = encoded(&json!({
            "result": {"ok": false, "perControl": {"tempLimitC": {
                "ok": false, "errorCode": "out-of-range", "message": "above ceiling",
            }}},
            "ocModeRefused": true,
        }));
        assert!(matches!(
            decision(&Ok(Some((Ok(after_setter), Some(90.0))))),
            TemperatureLeaseDecision::Publish { attempted_value: Some(90.0), .. }
        ));
        // A capability-ceiling refusal (finite ceiling, no mode flag) is a real
        // driver refusal and stays publishable.
        let capability = encoded(&json!({
            "result": {"ok": false, "perControl": {"tempLimitC": {
                "ok": false, "errorCode": "out-of-range", "capabilityCeiling": 90.0,
            }}},
            "state": null,
        }));
        assert!(matches!(
            decision(&Ok(Some((Ok(capability), None)))),
            TemperatureLeaseDecision::Publish { attempted_value: None, .. }
        ));
    }

    #[test]
    fn lease_decisions_fail_closed_only_after_a_setter_and_never_fall_back() {
        // No native reply at all: not-applied plus the broker's envelope.
        assert!(matches!(decision(&Ok(None)), TemperatureLeaseDecision::NoReply));
        // A panic is unknown and must fail closed, before any reply exists.
        assert!(matches!(
            decision(&Err(())),
            TemperatureLeaseDecision::Panicked { error, .. }
                if error == "Native temperature apply outcome is unknown; refresh before another apply"
        ));
        // An error before any setter is known-not-applied: no fallback re-apply.
        let pre_setter: Result<Value, String> = Err("preflight failed".into());
        match decision(&Ok(Some((pre_setter, None)))) {
            TemperatureLeaseDecision::KnownNotApplied { error } => assert_eq!(error, "preflight failed"),
            _ => panic!("an error before any setter must finish not-applied"),
        }
        let diagnosed: Result<Value, String> = Err(
            "native-temperature-preflight-declined: Native temperature lease range is invalid".into(),
        );
        match decision(&Ok(Some((diagnosed, None)))) {
            TemperatureLeaseDecision::PreflightDeclined { error } => {
                assert_eq!(error, "Native temperature lease range is invalid");
            }
            _ => panic!("a tagged preflight decline must preserve its gate reason"),
        }
        // An error after a setter attempt is unknown: the broker must never
        // retry an apply that may already have changed hardware.
        let after_setter: Result<Value, String> = Err("setter failed".into());
        match decision(&Ok(Some((after_setter, Some(90.0))))) {
            TemperatureLeaseDecision::UnknownOutcome { reason, error } => {
                assert_eq!(reason, "native temperature apply failed after a setter attempt");
                assert!(error.contains("outcome is unknown after setter attempt"));
            }
            _ => panic!("an error after a setter must fail closed"),
        }
        // A malformed reply is unknown even with no attempted value.
        match decision(&Ok(Some((Ok("not a wire value".into()), None)))) {
            TemperatureLeaseDecision::UnknownOutcome { reason, error } => {
                assert_eq!(reason, "native temperature result was malformed");
                assert!(error.starts_with("Native temperature result was malformed"));
            }
            _ => panic!("a malformed reply must fail closed"),
        }
        // A successful reply publishes the untouched encoded reply.
        let success = encoded(&json!({"result": {"ok": true, "perControl": {
            "tempLimitC": {"ok": true, "readBackEqual": true},
        }}, "state": null}));
        match decision(&Ok(Some((Ok(success.clone()), Some(90.0))))) {
            TemperatureLeaseDecision::Publish { response, attempted_value, encoded_reply } => {
                assert_eq!(attempted_value, Some(90.0));
                assert_eq!(encoded_reply, success);
                assert_eq!(response["result"]["ok"], true);
            }
            _ => panic!("a successful reply must publish"),
        }
    }

    #[test]
    fn pre_setter_decline_matches_the_lease_finish_contract_shape() {
        // Exactly one temperature control, a boolean `ok` mirrored on the
        // entry, and an errorCode on the refusal: the broker's finish
        // validator accepts this as not-applied without an attempted value.
        let decline = temperature_pre_setter_decline();
        assert_eq!(decline["ok"], false);
        let per_control = decline["perControl"].as_object().expect("perControl object");
        assert_eq!(per_control.len(), 1);
        let entry = &per_control["tempLimitC"];
        assert_eq!(entry["ok"], false);
        assert_eq!(decline["ok"], entry["ok"]);
        assert!(entry["errorCode"].as_str().is_some_and(|code| !code.is_empty()));
        // Never the mode-gate shape that the finish contract rejects.
        assert_ne!(entry["errorCode"], "out-of-range");
    }

    /// Everything the leased wiring did on the broker seam, in order.
    #[derive(Default)]
    struct LeaseSeam {
        finishes: Vec<(String, Value, Option<f64>)>,
        unknown_finishes: Vec<&'static str>,
        fallbacks: Vec<(String, Value)>,
    }

    /// Drive the real decision → finish → fallback wiring with a recording fake
    /// in place of the private lease channels: no broker, no hardware.
    fn settle_observed(
        decision: TemperatureLeaseDecision,
        target: &str,
        args: &Value,
        broker_envelope: &Value,
    ) -> (Reply, LeaseSeam) {
        let seam = std::cell::RefCell::new(LeaseSeam::default());
        let reply = settle_temperature_lease(
            decision,
            true,
            |outcome, result, attempted| {
                seam.borrow_mut().finishes.push((outcome.to_owned(), result.clone(), attempted));
                Ok(())
            },
            |reason| seam.borrow_mut().unknown_finishes.push(reason),
            || {
                seam.borrow_mut().fallbacks.push((target.to_owned(), args.clone()));
                Ok(broker_envelope.clone())
            },
            |response| response.get("result").cloned()
                .ok_or(("test reply omitted its result", "test reply omitted its result".to_owned())),
        );
        (reply, seam.into_inner())
    }

    #[test]
    fn declined_leases_finish_not_applied_once_and_fall_back_on_both_paths() {
        // Both leased paths (a direct temperature apply and a profile apply that
        // carries a temperature) run the same wiring; each drives its own reply
        // shape so a regression in either arm is caught.
        let direct_args = json!([{"tempLimitC": 90}]);
        let profile_args = json!([{"profileId": "gaming", "settings": {"tempLimitC": 90}}]);
        // A pre-setter mode refusal: the direct path answers with a tempLimitC
        // entry, a power-only above-ceiling profile with no temperature entry.
        let direct_decline = json!({"result": {"ok": false, "perControl": {"tempLimitC": {
            "ok": false, "errorCode": "out-of-range", "message": "above ceiling",
        }}}, "state": null, "ocModeRefused": true});
        let profile_decline = json!({"result": {"ok": false, "perControl": {"powerLimitW": {
            "ok": false, "errorCode": "out-of-range", "message": "above ceiling",
        }}}, "state": null, "ocModeRefused": true});
        // A publishable driver refusal: finite capability ceiling, no mode flag.
        let direct_publish = json!({"result": {"ok": false, "perControl": {"tempLimitC": {
            "ok": false, "errorCode": "out-of-range", "capabilityCeiling": 90.0,
        }}}, "state": null});
        let profile_publish = json!({"result": {"ok": false, "perControl": {
            "powerLimitW": {"ok": true},
            "tempLimitC": {"ok": false, "errorCode": "out-of-range", "capabilityCeiling": 90.0},
        }}, "state": null});
        let broker_envelope = json!({
            "result": {"ok": false, "perControl": {"tempLimitC": {
                "ok": false, "errorCode": "out-of-range", "message": "mode-gated",
            }}},
            "state": {"ocMode": "stock"},
            "fromBroker": true,
        });

        for (path, args, decline, publish) in [
            ("direct", &direct_args, &direct_decline, &direct_publish),
            ("profile", &profile_args, &profile_decline, &profile_publish),
        ] {
            // 1-4: an `ocModeRefused` pre-setter decline finishes not-applied,
            // falls back exactly once with the original arguments, and returns
            // the broker's envelope without ever reaching the poison path.
            let decision = temperature_lease_decision(&Ok(Some((Ok(encoded(decline)), None))), "test panic");
            assert!(matches!(decision, TemperatureLeaseDecision::DeclineBeforeSetter { .. }), "{path}");
            let (reply, seam) = settle_observed(decision, "main", args, &broker_envelope);
            assert_eq!(seam.finishes.len(), 1, "{path}: a decline finishes the lease exactly once");
            assert_eq!(seam.finishes[0].0, "not-applied", "{path}: never completed and never unknown");
            assert_eq!(seam.finishes[0].1, temperature_pre_setter_decline(), "{path}");
            assert_eq!(seam.finishes[0].2, None, "{path}");
            assert!(seam.unknown_finishes.is_empty(), "{path}: the poison path is never reached");
            assert_eq!(seam.fallbacks.len(), 1, "{path}: the fallback runs exactly once");
            assert_eq!(seam.fallbacks[0].0, "main", "{path}");
            assert_eq!(seam.fallbacks[0].1, *args, "{path}: the fallback keeps the original arguments");
            assert_eq!(reply, Ok(broker_envelope.clone()), "{path}: the broker's envelope is returned");
            assert_ne!(reply, Ok(temperature_pre_setter_decline()), "{path}: never a native-built envelope");

            // 5: a publishable driver refusal finishes completed and performs no
            // fallback, so the test fails if every refusal is made a decline.
            let decision = temperature_lease_decision(&Ok(Some((Ok(encoded(publish)), Some(90.0)))), "test panic");
            assert!(matches!(&decision, TemperatureLeaseDecision::Publish { attempted_value, .. } if *attempted_value == Some(90.0)),
                "{path}: a driver refusal is publishable");
            let (reply, seam) = settle_observed(decision, "main", args, &broker_envelope);
            assert_eq!(seam.finishes.len(), 1, "{path}: a driver refusal finishes exactly once");
            assert_eq!(seam.finishes[0].0, "completed", "{path}: a driver refusal is publishable");
            assert_eq!(seam.finishes[0].1, publish["result"], "{path}: the reply is published as-is");
            assert_eq!(seam.finishes[0].2, Some(90.0), "{path}: the attempted value is published");
            assert!(seam.unknown_finishes.is_empty(), "{path}");
            assert!(seam.fallbacks.is_empty(), "{path}: a publishable refusal never falls back");
            assert_eq!(reply, Ok(encoded(publish)), "{path}: the native reply is returned unchanged");

            // 6: an error after a setter attempt finishes unknown and never
            // falls back, because the hardware may already have changed.
            let after_setter: Result<Value, String> = Err("setter failed".into());
            let decision = temperature_lease_decision(&Ok(Some((after_setter, Some(90.0)))), "test panic");
            let (reply, seam) = settle_observed(decision, "main", args, &broker_envelope);
            assert_eq!(seam.unknown_finishes.len(), 1, "{path}: the unknown outcome is reported once");
            assert!(seam.finishes.is_empty(), "{path}: never a completed or not-applied finish");
            assert!(seam.fallbacks.is_empty(), "{path}: an unknown outcome never falls back");
            match reply {
                Err(error) => assert!(error.contains("outcome is unknown after setter attempt"), "{path}: {error}"),
                Ok(value) => panic!("{path}: an after-setter failure must fail closed, got {value:?}"),
            }
        }
    }

    #[test]
    fn the_selected_ordinal_resolves_to_one_durable_recovery_target() {
        let rows = vec![
            recovery_row(1, 3, "0x00000001:0x00000001"),
            recovery_row(0, 4, "0x00000002:0x00000002"),
        ];
        // The ordinal only picks the row; the target keeps that row's durable
        // physical identity.
        let reset_target = recovery_target_for_ordinal(&rows, 1).unwrap();
        assert_eq!(reset_target.ordinal(), 1);
        assert_eq!(reset_target.device_key(), "pci:0x00008086:0x0000e20b@3:0.0");
        // The alias form names the same adapter, so a journal or a run plan
        // reaches exactly the target the interactive reset resolved.
        let alias = arc_power_tauri::backend::tuning_recovery::RecoveryTarget::resolve_in(
            &rows, "pci:0x8086:0xe20b@3:0.0").unwrap();
        assert_eq!(alias.fingerprint(), reset_target.fingerprint());
        // A missing ordinal, a row with no durable key and an unenumerable
        // inventory are all refused before any read or write.
        assert!(recovery_target_for_ordinal(&rows, 9).is_err());
        assert!(recovery_target_for_ordinal(&[json!({"id": 0})], 0).is_err());
    }

    fn recovery_row(id: u64, bus: u32, luid: &str) -> Value {
        json!({
            "id": id,
            "name": "Intel Arc B580",
            "pciVendorId": "0x00008086",
            "pciDeviceId": "0x0000e20b",
            "bdf": {"bus": bus, "device": 0, "function": 0},
            "luid": luid,
            "deviceKey": format!("pci:0x00008086:0x0000e20b@{bus}:0.0"),
            "backendKind": "igcl",
        })
    }    #[test]
    fn recording_active_modes_accepts_the_native_and_broker_state_shapes() {
        let native = json!({"activeModes":{"video":true,"replay":false}});
        assert_eq!(recording_active_modes(&native), (true, false));
        let broker = json!({"mode":"replay","running":true});
        assert_eq!(recording_active_modes(&broker), (false, true));
        let stopped = json!({"mode":"video","running":false});
        assert_eq!(recording_active_modes(&stopped), (false, false));
    }

    #[test]
    fn host_profile_plan_composition_routes_temperature_to_lease_and_plain_to_fifo() {
        use arc_power_tauri::backend::host_apply::{HostApplyExecution, HostApplyPlan, HostTarget};
        let key = "pci:0x00008086:0x0000e20b@3:0.0";
        let expected = json!({"deviceKey":key,"physicalTarget":{
            "deviceKey":key,"pciVendorId":"0x00008086","pciDeviceId":"0x0000e20b",
            "bdf":{"bus":3,"device":0,"function":0},"luid":"0x00000001:0x00000002"
        }});
        let plan_for = |settings: Value| HostApplyPlan {
            payload: arc_power_tauri::backend::wire::encode_json(&json!([
                3, settings, {"profileApply": true, "expectedTarget": expected.clone()},
            ])).unwrap(),
            target: HostTarget { device_id: 3, device_key: key.to_owned(), physical_target: expected.clone() },
            routed_settings: json!({}),
            refused_per_control: json!({}),
        };

        let with_temperature = plan_for(json!({"tempLimitC": 85, "powerLimitW": 200}));
        let (mut leases, mut fifos) = (0, 0);
        let out = dispatch_host_profile_plan(
            &with_temperature,
            |request| {
                leases += 1;
                assert_eq!(request.requested_temperature, Some(85.0));
                assert_eq!(request.device_id, 3);
                Ok(HostApplyExecution::Declined)
            },
            |_| { fifos += 1; Ok(HostApplyExecution::Declined) },
        ).unwrap();
        assert!(matches!(out, HostApplyExecution::Declined));
        assert_eq!((leases, fifos), (1, 0), "temperature must take the lease, never the FIFO");

        let temperature_free = plan_for(json!({"powerLimitW": 200}));
        let (mut leases, mut fifos) = (0, 0);
        let out = dispatch_host_profile_plan(
            &temperature_free,
            |_| { leases += 1; Ok(HostApplyExecution::Declined) },
            |args| {
                fifos += 1;
                let decoded = arc_power_tauri::backend::wire::decode(args).unwrap().into_json().unwrap();
                assert_eq!(decoded[1]["tempLimitC"], Value::Null);
                Ok(HostApplyExecution::Declined)
            },
        ).unwrap();
        assert!(matches!(out, HostApplyExecution::Declined));
        assert_eq!((leases, fifos), (0, 1), "a temperature-free profile must take the FIFO");

        let unclaimed = HostApplyPlan {
            payload: arc_power_tauri::backend::wire::encode_json(&json!([3, {"powerLimitW": 200}, {}])).unwrap(),
            target: HostTarget { device_id: 3, device_key: key.to_owned(), physical_target: expected },
            routed_settings: json!({}),
            refused_per_control: json!({}),
        };
        let out = dispatch_host_profile_plan(
            &unclaimed,
            |_| panic!("an unproven plan must never reach the lease"),
            |_| panic!("an unproven plan must never reach the FIFO"),
        ).unwrap();
        assert!(matches!(out, HostApplyExecution::Declined), "an unproven plan writes nothing");
    }


    #[test]
    fn a_swapped_inventory_cannot_prove_the_resolved_recovery_target() {
        let row_a = recovery_row(1, 3, "0:1");
        let row_b = recovery_row(0, 4, "0:2");
        let rows = vec![row_a, row_b.clone()];
        let target = arc_power_tauri::backend::tuning_recovery::RecoveryTarget::resolve_in(
            &rows, "pci:0x8086:0xe20b@3:0.0").unwrap();
        assert_eq!(target.fingerprint().bdf, (3, 0, 0));
        // A later enumeration that only holds the other adapter cannot prove
        // this target: the reset and every read-back refuse instead of binding
        // one card's identity to another card's state.
        assert!(target.revalidate_in(&[row_b.clone()]).is_err());
        assert!(arc_power_tauri::backend::services::recovery_identity_matches_row(
            &target.physical_target(), &row_b).is_err());
    }    #[test]
    fn a_manual_lease_requests_the_live_curve_from_its_stock_curve() {
        let manual: arc_power_tauri::backend::auto_oc::Journal = serde_json::from_value(json!({
            "schemaVersion": 2, "runId": "run-1", "deviceKey": "pci:0x8086:0xe20b",
            "phase": "applying", "attempt": 0, "targetMhz": 0, "lastVerifiedMhz": 0,
            "stage": "manual", "stockFreqOffsetMhz": 0.0,
            "startedAt": "2026-12-08T00:00:00Z", "updatedAt": "2026-12-08T00:00:01Z",
            "stockVfCurve": [
                {"voltageV": 0.7, "freqMhz": 1200.0},
                {"voltageV": 0.9, "freqMhz": 2800.0}
            ]
        })).unwrap();
        assert!(journal_needs_live_curve(&manual));
        let curve_only: arc_power_tauri::backend::auto_oc::Journal = serde_json::from_value(json!({
            "schemaVersion": 2, "runId": "run-1", "deviceKey": "pci:0x8086:0xe20b",
            "phase": "applying", "attempt": 0, "targetMhz": 0, "lastVerifiedMhz": 0,
            "stage": "manual", "stockFreqOffsetMhz": 0.0,
            "startedAt": "2026-12-08T00:00:00Z", "updatedAt": "2026-12-08T00:00:01Z"
        })).unwrap();
        assert!(!journal_needs_live_curve(&curve_only));
    }

    #[test]
    fn a_checkpoint_takeover_records_its_intent_before_its_recovery_gate() {
        const MAIN: &str = include_str!("main.rs");
        let source = production_source(MAIN);
        let start = source.find("fn run_checkpoint_takeover").expect("checkpoint takeover");
        let body = &source[start..];
        let begin = body.find("native_checkpoint::record_takeover_intent").expect("durable intent");
        let admit = body.find("admit_webview_fault_recovery(broker)").expect("recovery admission");
        assert!(begin < admit,
            "the takeover intent must be durable before the recovery gate is taken");
        let drain = body.find("native_checkpoint::drain_takeover").expect("takeover drain");
        let gates = body.find("native_checkpoint::with_takeover_gates").expect("write gates");
        let settle = body.find("native_checkpoint::settle_takeover_with_journal").expect("takeover settlement");
        assert!(admit < drain && drain < gates && gates < settle,
            "journal association is read only after the drain and inside the write gates");
        let write_start = source.find("if !broker.mock_mode && channel == \"auto-oc-journal-write\"")
            .expect("journal write dispatch");
        let write_end = source[write_start..].find("if !broker.mock_mode && channel == \"auto-oc-journal-clear\"")
            .expect("journal clear dispatch") + write_start;
        let write = &source[write_start..write_end];
        assert!(write.find("tuning_admissions.admit()").unwrap() < write.find("write_sweep_journal(&record)").unwrap(),
            "admitted journal writes must be tracked by the takeover drain");
    }

    #[test]
    fn takeover_capability_recheck_never_uses_the_fan_probe() {
        const SERVICES: &str = include_str!("backend/services.rs");
        let start = SERVICES.find("pub fn recovery_capabilities_for_target").unwrap();
        let end = SERVICES[start..].find("pub fn recovery_evidence_for_target").unwrap() + start;
        let body = &SERVICES[start..end];
        assert!(body.contains("capabilities_for_identity_without_fan_probe"));
        assert!(!body.contains("capabilities_for_identity_with_probe("));
        assert!(!body.contains("native_capabilities_with_probe_or_read_only("));
    }

    #[test]
    fn every_recovery_call_site_goes_through_one_admission() {
        const MAIN: &str = include_str!("main.rs");
        let source = production_source(MAIN);
        // Admission is the ONLY way to reach the runtime's recovery gate; no
        // call site bypasses the owner with a direct begin.
        assert!(!source.contains("begin_external_recovery"),
            "every recovery must be admitted through NativeRecovery::admit");
        // Boot admits BootRecovery exactly once and does it before the managed
        // state exposes IPC, then hands the session to the worker.
        assert_eq!(source.matches("RecoveryOwner::BootRecovery").count(), 1);
        let admitted = source.find("RecoveryOwner::BootRecovery").expect("boot admission");
        let managed = source.find("app.manage(broker.clone())").expect("app.manage");
        assert!(admitted < managed, "boot recovery is admitted before IPC is exposed");
        assert!(source.contains("recover_auto_oc_journal_bounded(&boot_broker, authority, boot_session)"),
            "the boot worker must run recovery under the admitted session");
        // Each remaining path names the owner it acts for.
        assert_eq!(source.matches("RecoveryOwner::ShutdownRecovery").count(), 2,
            "close-failure and shutdown are both shutdown recoveries");
        assert_eq!(source.matches("RecoveryOwner::WebViewFaultRecovery").count(), 1);
        // The interactive reset and the recovery transaction each admit once.
        assert_eq!(source.matches("RecoveryOwner::InteractiveReset").count(), 2);
        // The interactive reset is admitted, and a refused admit reports busy
        // instead of writing.
        let reset = source.find("channel == \"reset-to-defaults\"").expect("reset dispatch");
        let body = &source[reset..];
        assert!(body.contains("RecoveryOwner::InteractiveReset"));
        assert!(body.contains("Err(error) => Err(format!(\"reset-to-defaults: {error}\"))"),
            "a refused admission must surface as the busy/refusal error");
    }    #[test]
    fn the_recovery_transaction_channel_is_native_owned_and_never_falls_through() {
        const MAIN: &str = include_str!("main.rs");
        const PRELOAD: &str = include_str!("../../src/preload.cjs");
        let source = production_source(MAIN);
        let start = source.find("channel == \"tuning-recovery-transaction\"")
            .expect("recovery transaction dispatch");
        let body = &source[start..];
        let end = body.find("if role == \"main\" && !broker.mock_mode && channel == \"reset-to-defaults\"")
            .expect("next native branch");
        let body = &body[..end];
        // Every path answers natively - including mock and a malformed request
        // - so the channel can never reach the compatibility broker.
        assert!(body.contains("return"));
        assert!(body.contains("RecoveryCode::Mock"), "mock refuses natively");
        assert!(body.contains("RecoveryRequest::parse"), "the payload is validated natively");
        assert!(!body.contains("broker.send") && !body.contains("broker.request"),
            "the channel never forwards to the broker");
        assert!(!body.contains("ordinary_apply_fallback"));
        assert!(PRELOAD.contains(
            "recoveryTransaction: (deviceId, request) => ipcRenderer.invoke('tuning-recovery-transaction', deviceId, request)"),
            "the preload bridge exposes the native channel");
    }

    #[test]
    fn recovery_inspects_once_and_returns_unreadable_before_any_write_guard() {
        const MAIN: &str = include_str!("main.rs");
        let source = production_source(MAIN);
        let start = source.find("fn recover_auto_oc_journal(").expect("recovery fn");
        let end = source[start + 1..].find("\nfn ").map(|offset| start + 1 + offset).expect("next fn");
        let body = &source[start..end];
        let inspect = body.find("inspect_pending(&store)").expect("one inspection");
        let unreadable = body.find("PendingJournal::Unreadable").expect("unreadable arm");
        let guard = body.find("native_tuning_safety::write_in_flight()").expect("write guard");
        assert!(inspect < unreadable && unreadable < guard,
            "the journal is inspected once and an unreadable document returns before any write guard");
        assert!(body.contains("reconcile_pending_journal_checked(&store, &io, &journal, authority)"),
            "recovery reconciles the exact inspected record under the call site's authority");
        assert!(!body.contains("manual_lease_recovery_allowed"),
            "the reason-string permission test is replaced by the authority enum");
    }

    #[test]
    fn a_timed_out_fallback_job_is_tracked_until_the_worker_actually_stops() {
        use arc_power_tauri::backend::serial_apply::Submit;
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let worker = Arc::new(arc_power_tauri::backend::serial_apply::SerialWorker::spawn(
            "tracked-test",
            move |_| { let _ = gate.recv(); Ok::<(), String>(()) },
        ).unwrap());
        assert!(matches!(worker.submit((), Duration::from_millis(5)), Submit::Timeout));
        let tracker_worker = worker.clone();
        let tracker = std::thread::spawn(move || wait_for_timed_out_worker(&*tracker_worker));
        std::thread::sleep(Duration::from_millis(30));
        assert!(!tracker.is_finished(),
            "the timed-out fallback keeps the caller tracking the still-running write");
        let _ = release.send(());
        tracker.join().unwrap();
        assert!(worker.wait_idle(Duration::from_secs(1)));
    }

    fn journal_record(stage: &str) -> arc_power_tauri::backend::auto_oc::Journal {
        serde_json::from_value(json!({
            "schemaVersion": 2, "runId": "run-1", "deviceKey": "pci:0x8086:0xe20b",
            "phase": "applying", "attempt": 0, "targetMhz": 0, "lastVerifiedMhz": 0,
            "stage": stage, "stockFreqOffsetMhz": 0.0,
            "startedAt": "2026-12-08T00:00:00Z", "updatedAt": "2026-12-08T00:00:01Z"
        })).unwrap()
    }

    #[test]
    fn boot_recovery_evidence_names_the_restored_kind_or_none() {
        use arc_power_tauri::backend::auto_oc_journal::PendingJournal;
        let manual = PendingJournal::Exact(journal_record("manual"));
        assert_eq!(boot_recovery_kind(&manual), "tuning-restored");
        assert_eq!(boot_recovery_target(&manual).as_deref(), Some("pci:0x8086:0xe20b"));
        let sweep = PendingJournal::Exact(journal_record("core"));
        assert_eq!(boot_recovery_kind(&sweep), "sweep-restored");
        // No pending record: nothing is written and the saved tuning is left
        // as-is; only the unclean marker evidence is reported.
        assert_eq!(boot_recovery_kind(&PendingJournal::None), "none");
        assert!(boot_recovery_target(&PendingJournal::None).is_none());
        let evidence = boot_recovery_evidence("none", None, "no-journal", true);
        assert_eq!(evidence.kind, "none");
        assert_eq!(evidence.outcome, "no-journal");
        assert!(evidence.error.is_none());
        assert!(evidence.unclean);
        let failed = boot_recovery_evidence("tuning-restored", Some("pci:0x8086:0xe20b".into()),
            "failed: the driver refused the restore", true);
        assert_eq!(failed.outcome, "failed");
        assert_eq!(failed.error.as_deref(), Some("the driver refused the restore"));
    }

    #[test]
    fn a_completed_record_is_not_a_pending_boot_restore() {
        use arc_power_tauri::backend::auto_oc_journal::PendingJournal;
        let mut completed = journal_record("manual");
        completed.phase = "completed".into();
        assert_eq!(boot_recovery_kind(&PendingJournal::Exact(completed)), "none");
    }

    #[test]
    fn the_manual_apply_hook_runs_before_the_native_setter_and_skips_profiles() {
        const MAIN: &str = include_str!("main.rs");
        let source = production_source(MAIN);
        let hook = source.find("record_manual_apply_lease(&broker, &args)").expect("lease hook");
        let setter = source[hook..].find("run_native_apply_fifo(&broker, &channel, &args)")
            .map(|offset| hook + offset).expect("native setter");
        assert!(hook < setter, "the lease is written before the setter");
        assert!(source.contains("Err(\"profile-apply\")"),
            "a profile apply is excluded before any lease is claimed");
        let profile = manual_apply_lease_target(&arc_power_tauri::backend::wire::encode_json(&json!([
            2u64, {"gpuFreqOffsetMhz": 25},
            {"profileApply": true, "stressTest": true,
             "expectedTarget": {"deviceKey": "gpu-a", "physicalTarget": {}}}
        ])).unwrap()).unwrap_err();
        assert_eq!(profile, "profile-apply");
        // Only the supervised stress-test opt-in claims a lease; an
        // apply-only Tuning write leaves no journal behind.
        for options in [
            json!({"expectedTarget": {"deviceKey": "gpu-a", "physicalTarget": {"deviceKey": "gpu-a"}}}),
            json!({"stressTest": false,
                "expectedTarget": {"deviceKey": "gpu-a", "physicalTarget": {"deviceKey": "gpu-a"}}}),
        ] {
            assert_eq!(manual_apply_lease_target(&arc_power_tauri::backend::wire::encode_json(&json!([
                2u64, {"gpuFreqOffsetMhz": 25}, options
            ])).unwrap()).unwrap_err(), "apply-only");
        }
        assert_eq!(manual_apply_lease_target(&arc_power_tauri::backend::wire::encode_json(&json!([
            2u64, {"gpuFreqOffsetMhz": 25},
            {"stressTest": true,
             "expectedTarget": {"deviceKey": "gpu-a", "physicalTarget": {"deviceKey": "gpu-a"}}}
        ])).unwrap()), Ok(("gpu-a".to_owned(), json!({"deviceKey": "gpu-a"}))));
        // The opt-in leads to the durable claim, still before the setter.
        assert!(source.contains("Ok(()) => append_diagnostic(\"auto-oc.log\", &format!("),
            "an opted-in apply claims the manual lease");
    }

    #[test]
    fn the_leased_temperature_branch_records_the_manual_lease_before_execute() {
        const MAIN: &str = include_str!("main.rs");
        let source = production_source(MAIN);
        let branch = source.find("native_temperature_apply_candidate(&args)").expect("leased temperature branch");
        let lease = source[branch..].find("record_manual_apply_lease(&broker, &args)")
            .map(|offset| branch + offset).expect("lease recorded in the leased temperature branch");
        let execute = source[branch..].find("execute_native_temperature_apply(&broker, &target, &args, request)")
            .map(|offset| branch + offset).expect("native temperature execute");
        assert!(lease < execute, "the manual lease is recorded before execute_native_temperature_apply");
        // The profile-lease route must not gain this hook: its slice from
        // profile_apply_route to execute_native_profile_apply carries no
        // manual-lease call (the hook self-gates on profileApply anyway).
        let profile = source.find("profile_apply_route(&args)").expect("profile lease route");
        let profile_execute = source[profile..].find("execute_native_profile_apply(&broker, &target, &args, request)")
            .map(|offset| profile + offset).expect("profile execute");
        assert!(!source[profile..profile_execute].contains("record_manual_apply_lease"),
            "the profile lease route does not record a manual lease");
        // stressTest:false / absent records none: manual_apply_lease_target
        // self-gates to Err("apply-only") unless stressTest === true.
        for options in [
            json!({"expectedTarget": {"deviceKey": "gpu-a", "physicalTarget": {"deviceKey": "gpu-a"}}}),
            json!({"stressTest": false,
                "expectedTarget": {"deviceKey": "gpu-a", "physicalTarget": {"deviceKey": "gpu-a"}}}),
        ] {
            assert_eq!(manual_apply_lease_target(&arc_power_tauri::backend::wire::encode_json(&json!([
                0u64, {"tempLimitC": 90}, options
            ])).unwrap()).unwrap_err(), "apply-only");
        }
    }

    #[test]
    fn the_boot_worker_restores_the_journal_before_the_profile_apply() {
        const MAIN: &str = include_str!("main.rs");
        let source = production_source(MAIN);
        let start = source.find("let authority = journal_authority(&boot_session);").expect("boot worker");
        let end = source[start..].find("boot_broker.maintenance_native_boot_ready")
            .map(|offset| start + offset).expect("boot ready");
        let body = &source[start..end];
        let recovery = body.find("recover_auto_oc_journal_bounded(&boot_broker, authority, boot_session)")
            .expect("journal recovery");
        let apply = body.find("host_boot_apply(&boot_broker, &boot_app)").expect("profile apply");
        assert!(recovery < apply, "the pending journal is restored before the saved profile");
        assert!(body.contains("report.recovery = Some(boot_recovery_evidence("),
            "the terminal report carries the recovery evidence");
    }

    #[test]
    fn boot_reconciles_the_retest_record_in_both_branches_before_any_profile_apply() {
        const MAIN: &str = include_str!("main.rs");
        let source = production_source(MAIN);
        let start = source.find("let authority = journal_authority(&boot_session);")
            .expect("boot worker");
        // The owner branch must pass whether it actually holds the boot
        // admission: a refused admission can never authorize an ungated write.
        let retest = source[start..].find("reconcile_boot_retest(&boot_broker, boot_session.is_some())")
            .map(|offset| start + offset).expect("owner reconcile");
        let apply = source[start..].find("host_boot_apply(&boot_broker, &boot_app)")
            .map(|offset| start + offset).expect("profile apply");
        assert!(retest < apply, "the retest record is reconciled before the saved profile");
        let journal_recovery = source[start..]
            .find("recover_auto_oc_journal_bounded(&boot_broker, authority, boot_session)")
            .map(|offset| start + offset).expect("journal recovery");
        assert!(retest < journal_recovery,
            "the combined evidence is decided before journal recovery writes or clears");
        // The non-owner branch must reconcile under its held boot gate and keep
        // that gate when the record is blocked or its restore is unverified.
        let branch_start = source.find("// This branch runs no native boot profile apply")
            .expect("non-owner branch");
        let branch_end = source[branch_start..].find("maintenance_native_boot_ready")
            .map(|offset| branch_start + offset).expect("non-owner ready");
        let branch = &source[branch_start..branch_end];
        assert!(branch.contains("reconcile_boot_retest(&boot_broker, held)"),
            "the non-owner branch participates in the retest gate");
        assert_eq!(branch.matches("std::mem::forget(boot_session)").count(), 2,
            "a blocked or unverified record keeps the boot gate");
    }}
