//! Incrementally migrated commands. Unknown channels are never reported as
//! successful; the host delegates them until their native implementation passes
//! compatibility checks and can replace the existing service.
use super::native_system::{self, BuildKind};
use super::game_candidate::canonical_exe_path;
use super::native_store::NativeStore;
use super::wire::{decode, encode_json, WireValue};
use serde_json::{json, Map, Value};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

// Test fixtures are confined to the isolated mock store and cannot enable an
// action. Production never reads this file or offers a recovered candidate.
fn recovered_retest_status(context: &ServiceContext<'_>) -> Value {
    if context.mock_mode {
        let fixture = std::fs::read(context.store.root().join("recovered-retest-fixture.txt"))
            .ok().filter(|bytes| bytes.len() <= 64)
            .and_then(|bytes| String::from_utf8(bytes).ok());
        match fixture.as_deref().map(str::trim) {
            Some("available") => return json!({"state":"available","offerId":"mock-offer","revision":"mock-revision"}),
            Some(reason @ ("recovery_pending" | "authority_unproven" | "reconciliation_required" | "device_unavailable")) => return json!({"state":"blocked","reason":reason}),
            Some(reason @ ("no_proven_candidate" | "not_supported")) => return json!({"state":"unavailable","reason":reason}),
            Some(state @ ("consumed" | "stale")) => return json!({"state":state}),
            _ => {}
        }
    }
    let checkpoint = context.store.tuning_checkpoint().read();
    let gates = checkpoint.as_ref().ok().and_then(Option::as_ref)
        .map(super::tuning_checkpoint::RetestOfferGates::from_checkpoint)
        .unwrap_or_default();
    super::tuning_checkpoint::retest_offer_status(checkpoint, gates)
}

fn valid_recovered_retest_request(value: &Value) -> bool {
    let Some(object) = value.as_object() else { return false; };
    object.len() == 2 && ["offerId", "revision"].iter().all(|key| {
        object.get(*key).and_then(Value::as_str).is_some_and(|s|
            !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    })
}

/// Electron keeps a session map of accepted extended temperature setpoints
/// because the legacy V1 getter reports its 90 C sentinel after an extended
/// write. Mirror that map so a page refresh does not undo the visible setpoint.
static ACCEPTED_TEMPERATURES: OnceLock<Mutex<HashMap<String, f64>>> = OnceLock::new();

fn accepted_temperatures() -> &'static Mutex<HashMap<String, f64>> {
    ACCEPTED_TEMPERATURES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn remember_accepted_temperature(device_key: &str, value: f64) {
    if !value.is_finite() { return; }
    if value <= 90.0 {
        if let Ok(mut map) = accepted_temperatures().lock() { map.remove(device_key); }
        return;
    }
    if let Ok(mut map) = accepted_temperatures().lock() { map.insert(device_key.to_owned(), value); }
}

fn accepted_temperature(device_key: &str) -> Option<f64> {
    accepted_temperatures().lock().ok().and_then(|map| map.get(device_key).copied())
}

/// Electron overrides the legacy V1 getter's 90 C sentinel with the accepted
/// extended setpoint for this session. Apply the same correction to a fresh
/// page/device read; a real getter value above the sentinel is trusted.
fn apply_accepted_temperature(state: &mut Value, device_key: &str) {
    let Some(accepted) = accepted_temperature(device_key) else { return; };
    let raw = state.get("tempLimitC").and_then(Value::as_f64);
    if raw.is_none_or(|raw| (raw - 90.0).abs() <= 0.5) {
        state["tempLimitC"] = json!(accepted);
        state["tempLimitCReadBackSource"] = json!("accepted-write");
        state["tempLimitCReadBackUnavailable"] = json!(false);
    }
}

/// Alchemist's negative-voltage Sysman path extends the V/F curve and can
/// make the IGCL frequency-offset getter report a derived positive value
/// (for example +172 MHz) after a voltage-only apply. Keep the user's
/// effective offset for this session so every later read (page refresh,
/// mode toggle, VF refresh) shows the requested value instead of the
/// driver's derived one. Cleared by a zero/positive voltage apply and by
/// reset-to-defaults.
static FREQUENCY_OFFSET_GUARDS: OnceLock<Mutex<HashMap<String, f64>>> = OnceLock::new();

fn frequency_offset_guards() -> &'static Mutex<HashMap<String, f64>> {
    FREQUENCY_OFFSET_GUARDS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn remember_frequency_offset_guard(device_key: &str, value: f64) {
    if !value.is_finite() { return; }
    if let Ok(mut map) = frequency_offset_guards().lock() { map.insert(device_key.to_owned(), value); }
}

fn frequency_offset_guard(device_key: &str) -> Option<f64> {
    frequency_offset_guards().lock().ok().and_then(|map| map.get(device_key).copied())
}

pub fn forget_frequency_offset_guard(device_key: &str) {
    if let Ok(mut map) = frequency_offset_guards().lock() { map.remove(device_key); }
}

fn apply_frequency_offset_guard(state: &mut Value, device_key: &str) {
    let Some(value) = frequency_offset_guard(device_key) else { return; };
    if state.is_object() { state["gpuFreqOffsetMhz"] = json!(value); }
}

/// Electron exports this one string as `DISPLAY_SCALING_FLASH_WARNING` and
/// attaches it to every scaling surface, including the Retro method row.
const DISPLAY_SCALING_FLASH_WARNING: &str =
    "Changing the scaling mode may briefly flash the display while the driver applies the output state.";
const RETRO_SCALING_FLASH_WARNING: &str = DISPLAY_SCALING_FLASH_WARNING;

const RETRO_SCALING_RESTORED_MESSAGE: &str =
    "The previous Retro Scaling state was restored after the ordinary scaling request failed.";
const RETRO_SCALING_RESTORE_FAILED_MESSAGE: &str =
    "The previous Retro Scaling state could not be restored.";
const DEFERRED_GPU_SCALING_MESSAGE: &str =
    "GPU Scaling selection saved by the driver. No GPU resizing is needed at the current resolution.";
const IDENTITY_SCALING_MESSAGE: &str =
    "Display Scaling accepted. Arc Power remembers this selection separately from the last GPU method retained by the driver.";

/// A control that could not be started after an earlier control had already
/// changed the display. The request stays native-owned (a broker retry could
/// repeat those writes), so the control reports its own honest verdict.
const DISPLAY_CONTROL_NOT_ATTEMPTED_MESSAGE: &str =
    "The control was not attempted: the display state could not prove it safe to write after the earlier controls.";

/// Composed-only: the Scaling Mode transaction disabled the coupled Retro
/// surface and its restore of the previous state did not verify, so the
/// adapter-level Retro tuple is unknown. The plan must not write on that state,
/// and the entry must not claim the restoration Electron's own string implies.
const RETRO_SCALING_UNVERIFIED_MESSAGE: &str =
    "The previous Retro Scaling state could not be restored, so the current Retro Scaling state is unverified.";

#[derive(Clone, Copy)]
pub struct ServiceContext<'a> {
    pub build_kind: BuildKind,
    pub mock_mode: bool,
    pub store: &'a NativeStore,
}

/// Keep the original identity-bound IGCL handle, but revalidate the selected
/// physical target before a retry starts a new capture.
struct RetryBoundVfBackend<'a> {
    inner: &'a mut dyn super::vf_apply::VfBackend,
    validate: &'a mut dyn FnMut() -> bool,
}

impl super::vf_apply::VfBackend for RetryBoundVfBackend<'_> {
    fn read_stock(&mut self) -> Result<Vec<(u32, u32)>, u32> { self.inner.read_stock() }
    fn read_live(&mut self) -> Result<Vec<(u32, u32)>, u32> { self.inner.read_live() }
    fn read_offsets(&mut self) -> Result<(f64, f64), u32> { self.inner.read_offsets() }
    fn write_curve(&mut self, points: &[(u32, u32)]) -> u32 { self.inner.write_curve(points) }
    fn retry_binding_valid(&mut self) -> bool { (self.validate)() }
}

/// Add the read-only TDR verdict to the registry catalog reply. Kept pure so
/// the response shape is provable without a live registry read; the verdict
/// itself comes from `TdrPolicy`, whose only write path is its own state file.
fn registry_catalog_with_tdr_policy(mut catalog: Value, tdr_policy: Value) -> Value {
    catalog["tdrPolicy"] = tdr_policy;
    catalog
}

/// Session-only manual adaptive VF normalization gate for the native
/// apply options: direct (non-profile) applies only, explicit Bool(true)
/// settings only, and never together with search admission. The VF core
/// re-checks the same conditions, so a profile or autotune/search apply
/// can never inherit it by bleed.
fn vf_manual_adaptive_normalization(settings: &Value, profile_apply: bool, search_admission: bool) -> bool {
    !profile_apply
        && !search_admission
        && settings.get("vfCurveAdaptiveNormalization") == Some(&Value::Bool(true))
        && settings.get("vfCurveAutoTuned") != Some(&Value::Bool(true))
        && settings.get("vfCurveResetToDefault") != Some(&Value::Bool(true))
        && settings.get("vfCurveStrictNormalization") != Some(&Value::Bool(true))
        && settings.get("vfCurveRestoreWrite") != Some(&Value::Bool(true))
}

/// Session-only manual strict VF normalization gate (MD2): direct
/// (non-profile) applies only, explicit Bool(true) settings only, and
/// never together with search admission, a reset, or a restore marker —
/// strict is an editor-session opt-in, never the default. The VF core
/// re-checks the same conditions.
fn vf_manual_strict_normalization(settings: &Value, profile_apply: bool, search_admission: bool) -> bool {
    !profile_apply
        && !search_admission
        && settings.get("vfCurveStrictNormalization") == Some(&Value::Bool(true))
        && settings.get("vfCurveAutoTuned") != Some(&Value::Bool(true))
        && settings.get("vfCurveResetToDefault") != Some(&Value::Bool(true))
        && settings.get("vfCurveRestoreWrite") != Some(&Value::Bool(true))
}

/// Restore-leg classification (UD1): the stock-reset leg
/// (vfCurveResetToDefault), an explicit vfCurveRestoreWrite baseline
/// restore, or the journal-restore curve leg (which sends the same
/// marker). Profile applies — including a saved profile's stock marker,
/// which resolves to a reset-shaped settings map — and search/autotuned
/// applies can never classify as restore here; the VF core re-checks the
/// marker (or its already-validated reset intent) before admitting it.
/// B1 journal authorization for the marker restore leg: the journal
/// document alone is NOT authority (it is renderer-writable). Authority
/// is the native-captured provenance record: captured from a device
/// read at the first sweep-journal write, bound to this device, this
/// run and its start time, first-capture-wins within bounded retention
/// (32 records; after eviction only a fresh native capture re-authorizes).
/// The pending journal must
/// belong to this device, its recorded target must still shape-match
/// the provenance capture, and the requested curve must shape-match
/// it too. Any missing/mismatched link fails closed.
fn vf_restore_journal_authorized(
    settings: &Value,
    journal: Option<&crate::backend::auto_oc::Journal>,
    provenance: Option<&crate::backend::auto_oc_journal::RestoreProvenance>,
    device_key: &str,
) -> bool {
    let (Some(journal), Some(provenance)) = (journal, provenance) else { return false; };
    if journal.device_key != device_key || !super::auto_oc::journal_pending(journal) {
        return false;
    }
    if provenance.retired || provenance.capture_failed || provenance.device_key != device_key
        || provenance.run_id != journal.run_id || provenance.started_at != journal.started_at {
        return false;
    }
    // Two independent native obligations (B1.3): the original LIVE
    // baseline and STOCK, both captured from the device at admission.
    // A journal-recorded target (schema v2 / manual lease), when
    // present, must match one of them; the requested curve must match
    // one of them. Schema-v1 journals carry no target and authorize
    // on the baseline obligation alone.
    let matches_obligation = |curve: &[crate::backend::vf_curve::VfCurvePoint]| {
        super::auto_oc::vf_restore_curve_matches(&provenance.baseline_target_curve, curve)
            || provenance.stock_target_curve.as_deref().is_some_and(|stock| {
                super::auto_oc::vf_restore_curve_matches(stock, curve)
            })
    };
    if let Some(journal_target) = journal.vf.as_ref().map(|vf| &vf.restore_curve)
        .or(journal.stock_vf_curve.as_ref()) {
        if !matches_obligation(journal_target) { return false; }
    }
    let Some(requested_value) = settings.get("vfCurve") else { return false; };
    let Ok(requested) = serde_json::from_value::<Vec<crate::backend::vf_curve::VfCurvePoint>>(
        requested_value.clone()) else { return false; };
    matches_obligation(&requested)
}

fn vf_restore_normalization(
    settings: &Value,
    profile_apply: bool,
    search_admission: bool,
    journal: Option<&crate::backend::auto_oc::Journal>,
    provenance: Option<&crate::backend::auto_oc_journal::RestoreProvenance>,
    device_key: &str,
) -> bool {
    if profile_apply || search_admission
        || settings.get("vfCurveAutoTuned") == Some(&Value::Bool(true)) {
        return false;
    }
    // Stock-reset leg: the VF core replaces any caller-supplied target
    // with a freshly read driver STOCK curve before writing, so an
    // arbitrary reset target can never reach the setter -- the target
    // is native-read and device-bound by construction.
    if settings.get("vfCurveResetToDefault") == Some(&Value::Bool(true)) { return true; }
    if settings.get("vfCurveRestoreWrite") != Some(&Value::Bool(true)) { return false; }
    // Marker leg (B1): exact validated restore shape AND native journal
    // authorization bound to this device and the captured target. The
    // direct boolean/shape alone never suffices; the VF core re-checks
    // the shape, and journal verification stays exact downstream.
    let Some(map) = settings.as_object() else { return false; };
    map.contains_key("vfCurve")
        && map.keys().all(|key| matches!(
            key.as_str(),
            "vfCurve" | "vfCurveBaseline" | "vfCurveRestoreWrite"))
        && vf_restore_journal_authorized(settings, journal, provenance, device_key)
}

pub fn invoke<'a>(channel: &str, args: &Value, context: ServiceContext<'a>) -> Option<Result<Value, String>> {
    let mut attempted_temperature = None;
    invoke_inner(channel, args, context, None, &mut attempted_temperature)
}

pub fn invoke_with_temperature_lease<'a>(
    channel: &str,
    args: &Value,
    context: ServiceContext<'a>,
    lease: &WireValue,
) -> Option<(Result<Value, String>, Option<f64>)> {
    let mut attempted_temperature = None;
    invoke_inner(channel, args, context, Some(lease), &mut attempted_temperature)
        .map(|result| (result, attempted_temperature))
}

/// Native-host bridge for the process-session temperature refusal cache.
/// The cache module remains an implementation detail of the backend service.
pub fn handle_temperature_refusal_cache_request(method: &str, encoded_args: &Value) -> Result<Value, String> {
    super::profile_apply_preflight::ProfileTempCeilings::handle_native_store_request(method, encoded_args)
        .and_then(|value| encode_json(&value))
}

fn invoke_inner<'a>(
    channel: &str,
    args: &Value,
    context: ServiceContext<'a>,
    temperature_lease: Option<&WireValue>,
    attempted_temperature: &mut Option<f64>,
) -> Option<Result<Value, String>> {
    // Mock dispatch is FIRST (TD1): the native mock owns the channel before
    // any real backend arm, and an unserved mock channel fails closed below
    // instead of reaching the compatibility broker.
    if context.mock_mode {
        if let Some(reply) = super::mock::invoke(channel, args, context.store) {
            return Some(match reply {
                Ok(super::mock::MockReply::Json(value)) => encode_json(&value),
                Ok(super::mock::MockReply::Undefined) => Ok(json!({"t":"undefined"})),
                Err(error) => Err(error),
            });
        }
    }
    // Stream channels stay broker-owned in real runs; mock runs never reach
    // the broker, so they are honestly unavailable here.
    if context.mock_mode && channel.starts_with("stream-") {
        return Some(Err(format!("{channel} is not available in mock mode")));
    }
    if let Some(result) = native_system::invoke(channel, args, context.build_kind, context.mock_mode) {
        return Some(result);
    }
    let reply = match channel {
        "app-version" => Some((|| {
            no_payload(channel, args)?;
            encode_json(&json!({"version":env!("CARGO_PKG_VERSION"),"commit":option_env!("ARC_POWER_BUILD_COMMIT").unwrap_or("unknown")}))
        })()),
        // First-launch changelog. Registered here so it resolves before the
        // Electron-broker fallthrough; every failure answers wire null.
        "changelog:latest" => Some((|| {
            let requested = changelog_requested_version(args)?;
            encode_json(&changelog_latest_payload(context.mock_mode, requested.as_deref()).unwrap_or(Value::Null))
        })()),
        "diagnostics-text" => Some((|| {
            no_payload(channel, args)?;
            encode_json(&json!(super::diagnostics::text(context.build_kind, context.store.root(), process_is_elevated())))
        })()),
        "clipboard-copy-text" => Some((|| {
            let WireValue::Array(items) = decode(args)? else { return Err("clipboard-copy-text expects one string".into()); };
            if items.len() != 1 { return Err("clipboard-copy-text expects one string".into()); }
            let WireValue::String(text) = &items[0] else { return Err("clipboard-copy-text expects one string".into()); };
            super::clipboard::copy_text(text)?;
            encode_json(&json!({"ok": true}))
        })()),
        "app-elevated" => Some((|| {
            no_payload(channel, args)?;
            let elevated = process_is_elevated();
            encode_json(&json!({"elevated":elevated,"workerApply":!elevated}))
        })()),
        // Explicit one-shot read-only PCIe state check. It is never part of
        // sysinfo:get and runs only when the renderer sends this channel.
        "pcie:check-link" => Some((|| {
            let request = single_json_payload(channel, args)?;
            encode_json(&super::pci_state_query::check_link(
                &request, super::pci_state_query::QUERY_TIMEOUT))
        })()),
        "sysinfo:get" if !context.mock_mode => Some((|| {
            no_payload(channel, args)?;
            encode_json(&super::native_sysinfo::collect(Some(context.store)))
        })()),
        "health" if !context.mock_mode => Some((|| {
            no_payload(channel, args)?;
            let devices = super::gpu_devices::list_devices_merged();
            let driver_version = devices.as_array()
                .and_then(|rows| rows.first())
                .and_then(|device| device.get("driverVersion"))
                .cloned().unwrap_or(Value::Null);
            let report = json!({
                "backend": "igcl",
                "igclLoaded": true,
                "driverVersion": driver_version,
                "levelZeroOk": super::sysman::SysmanSession::load().is_ok(),
            });
            encode_json(&report)
        })()),
        "open-external" => Some(native_system::open_external(args).map(|_| json!({"t":"undefined"}))),
        "driver-monitor-status" if !context.mock_mode => Some((|| {
            no_payload_exact(channel, args)?;
            let monitor = super::driver_monitor::DriverMonitor::new(context.store.root().to_path_buf())?;
            encode_json(&monitor.status()?)
        })()),
        "driver-monitor-check" if !context.mock_mode => Some((|| {
            no_payload_exact(channel, args)?;
            let (devices, driver_date) = driver_monitor_inputs();
            let now = super::platform_context::clock_snapshot().map_err(|error| error.to_string())?.now_ms;
            let result = super::driver_monitor::check(context.store.root().to_path_buf(), &devices,
                driver_date.as_deref(), now)?;
            encode_json(&result)
        })()),
        // RGB MVP vendor launch: claimed unconditionally (no mock guard);
        // mock/non-Windows hosts get the module's honest error instead of
        // falling through to the compatibility service.
        "rgb-vendor-status" | "rgb-vendor-open" => Some((|| {
            encode_json(&super::rgb_vendor::invoke(channel, args, context.mock_mode)?)
        })()),
        // Intel A770 LE native RGB: claimed unconditionally beside the
        // vendor seam; the module answers mock/non-Windows honestly.
        "intel-rgb-status" | "intel-rgb-set" | "intel-rgb-effect-play" | "intel-rgb-effect-stop" | "intel-rgb-effect-status" => Some((|| {
            encode_json(&super::intel_le_rgb::invoke(channel, args, context.mock_mode)?)
        })()),
        // Intel LE RGB profiles: dedicated sidecar store beside the
        // intel-rgb claim; the module answers mock honestly itself.
        "rgb-profile-list" | "rgb-profile-save" | "rgb-profile-rename" | "rgb-profile-delete" | "rgb-profile-set-startup" => Some((|| {
            encode_json(&super::rgb_profile_store::invoke(channel, args, context.store.root(), context.mock_mode)?)
        })()),
        "intel-driver-update-check" if !context.mock_mode => Some((|| {
            no_payload_exact(channel, args)?;
            encode_json(&intel_catalog()?.check())
        })()),
        "intel-driver-library" if !context.mock_mode => Some((|| {
            let items = args_array(channel, args)?;
            if items.len() > 1 { return Err("intel-driver-library takes one payload".into()); }
            let kind = wire_string(items.first());
            if !valid_intel_kind(kind) { return Err("intel-driver-library: invalid kind".into()); }
            encode_json(&intel_catalog()?.library(kind.unwrap())?)
        })()),
        "intel-driver-release" if !context.mock_mode => Some((|| {
            let items = args_array(channel, args)?;
            if items.len() > 2 { return Err("intel-driver-release takes two payloads".into()); }
            let kind = wire_string(items.first());
            let version = wire_string(items.get(1));
            validate_intel_download_identity(channel, kind, version)?;
            encode_json(&intel_catalog()?.resolve_release(kind.unwrap(), version.unwrap())?)
        })()),
        "intel-driver-download-status" if !context.mock_mode => Some((|| {
            let items = args_array(channel, args)?;
            if items.len() > 2 { return Err("intel-driver-download-status takes two payloads".into()); }
            let kind = wire_string(items.first());
            let version = wire_string(items.get(1));
            validate_intel_download_identity(channel, kind, version)?;
            encode_json(&super::intel_driver_catalog::driver_download_status(
                context.store.root(), kind.unwrap(), version.unwrap()))
        })()),
        "intel-driver-download-active" if !context.mock_mode => Some((|| {
            no_payload_exact(channel, args)?;
            let service = super::intel_driver_download::IntelDriverDownloadService::shared(context.store.root())?;
            encode_json(&service.active_downloads()?)
        })()),
        "intel-driver-download-page-open" if !context.mock_mode => Some((|| {
            let items = args_array(channel, args)?;
            if items.len() > 2 { return Err("intel-driver-download-page-open takes one or two payloads".into()); }
            let kind = wire_string(items.first());
            if !valid_intel_kind(kind) { return Err("intel-driver-download-page-open: invalid kind".into()); }
            let kind = kind.unwrap();
            let url = match items.get(1) {
                None | Some(WireValue::Undefined) => super::intel_driver_catalog::official_download_page(kind)?.to_owned(),
                Some(WireValue::String(version)) => {
                    if !super::intel_driver_catalog::is_full_driver_version(version) {
                        return Err("intel-driver-download-page-open: invalid version".into());
                    }
                    let release = intel_catalog()?.resolve_release(kind, version)?;
                    release.get("officialPageUrl").and_then(Value::as_str)
                        .ok_or("intel-driver-download-page-open: invalid URL")?.to_owned()
                }
                Some(_) => return Err("intel-driver-download-page-open: invalid version".into()),
            };
            super::intel_driver_catalog::open_download_page(&url, kind)?;
            encode_json(&json!({"t":"undefined"}))
        })()),
        "intel-driver-download-start" if !context.mock_mode => Some((|| {
            let items = args_array(channel, args)?;
            if items.len() > 3 { return Err("intel-driver-download-start takes three payloads".into()); }
            let kind = wire_string(items.first());
            let version = wire_string(items.get(1));
            validate_intel_download_identity(channel, kind, version)?;
            if !matches!(items.get(2), Some(WireValue::Bool(true))) {
                return Err("Intel license agreement must be explicitly accepted".into());
            }
            let service = super::intel_driver_download::IntelDriverDownloadService::shared(context.store.root())?;
            let mut progress = |payload: Value| {
                super::intel_driver_download::runtime_emit(super::intel_driver_download::PROGRESS_CHANNEL, payload);
            };
            encode_json(&service.start_download(kind.unwrap(), version.unwrap(), &mut progress)?)
        })()),
        "intel-driver-download-cancel" if !context.mock_mode => Some((|| {
            let items = args_array(channel, args)?;
            if items.len() > 1 { return Err("intel-driver-download-cancel takes one payload".into()); }
            let kind = wire_string(items.first());
            if !valid_intel_kind(kind) { return Err("intel-driver-download-cancel: invalid kind".into()); }
            let service = super::intel_driver_download::IntelDriverDownloadService::shared(context.store.root())?;
            encode_json(&service.cancel_download(kind.unwrap())?)
        })()),
        "intel-driver-download-delete" if !context.mock_mode => Some((|| {
            let items = args_array(channel, args)?;
            if items.len() > 2 { return Err("intel-driver-download-delete takes two payloads".into()); }
            let kind = wire_string(items.first());
            let version = wire_string(items.get(1));
            validate_intel_download_identity(channel, kind, version)?;
            let service = super::intel_driver_download::IntelDriverDownloadService::shared(context.store.root())?;
            encode_json(&service.delete_downloaded(kind.unwrap(), version.unwrap())?)
        })()),
        "intel-driver-install" if !context.mock_mode => Some((|| {
            let items = args_array(channel, args)?;
            if items.len() > 2 { return Err("intel-driver-install takes two payloads".into()); }
            let kind = wire_string(items.first());
            let version = wire_string(items.get(1));
            validate_intel_download_identity(channel, kind, version)?;
            let service = super::intel_driver_download::IntelDriverDownloadService::shared(context.store.root())?;
            encode_json(&service.install_downloaded(kind.unwrap(), version.unwrap())?)
        })()),
        "recording-open-folder" => Some((|| {
            no_payload(channel, args)?;
            let path = recording_folder_path(context.store)?;
            std::fs::create_dir_all(&path).map_err(|error| error.to_string())?;
            native_system::open_path(&path)?;
            encode_json(&json!({"ok":true}))
        })()),
        "recording-storage-info" => Some((|| {
            no_payload(channel, args)?;
            let location = recording_folder_path(context.store)?;
            let (free, total) = std::path::Path::new(&location).ancestors().find(|path| path.exists())
                .and_then(|path| path.to_str()).and_then(disk_space)
                .map(|(free, total)| (Some(free), Some(total))).unwrap_or((None, None));
            encode_json(&json!({"location": location, "freeBytes": free, "totalBytes": total}))
        })()),
        "recording-processes-list" => Some((|| {
            no_payload(channel, args)?;
            encode_json(&json!(window_process_names()))
        })()),
        "recording-clip-copy" => Some((|| {
            let WireValue::Array(args) = decode(args)? else { return Err("Expected argument array".into()); };
            if args.len() != 1 { return Err("recording-clip-copy expects one clip id".into()); }
            let WireValue::String(id) = &args[0] else { return Err("recording-clip-copy: invalid clip id".into()); };
            let path = recording_clip_path(context.store, id)?;
            super::clipboard::copy_files(&[path])?;
            encode_json(&json!({"ok":true}))
        })()),
        "postprocess-sharpening:get" | "postprocess-sharpening:set"
        | "postprocess-sharpening:select-window" | "postprocess-sharpening:stop-window"
        | "postprocess-sharpening:hotkey-get"
        | "arc-super-resolution:get" | "arc-super-resolution:set" if !context.mock_mode => {
            Some(super::postprocess_sharpening::invoke(channel, args, context.store)
                .and_then(|value| encode_json(&value)))
        }
        "postprocess-sharpening:hotkey-set" if !context.mock_mode => Some(
            super::settings_patch::with_save_queue(|| {
                super::postprocess_sharpening::invoke(channel, args, context.store)
                    .and_then(|value| encode_json(&value))
            })
        ),
        "recording-clips-list" if !context.mock_mode => Some((|| {
            no_payload(channel, args)?;
            encode_json(&super::recording_playback::clip_list(context.store)?)
        })()),
        "recording-clip-url" if !context.mock_mode => Some((|| {
            let WireValue::Array(args) = decode(args)? else { return Err("Expected argument array".into()); };
            if args.len() != 1 { return Err("recording-clip-url expects one clip id".into()); }
            let WireValue::String(id) = &args[0] else { return Err("recording-clip-url: invalid clip id".into()); };
            encode_json(&json!(super::recording_playback::clip_url(context.store, id)?))
        })()),
        "recording-clip-delete" if !context.mock_mode => Some((|| {
            let WireValue::Array(args) = decode(args)? else { return Err("Expected argument array".into()); };
            if args.len() != 1 { return Err("recording-clip-delete expects one clip id".into()); }
            let WireValue::String(id) = &args[0] else { return Err("recording-clip-delete: invalid clip id".into()); };
            encode_json(&super::recording_playback::clip_delete(context.store, id)?)
        })()),
        "recording-capture-targets" => Some((|| {
            let WireValue::Array(args) = decode(args)? else { return Err("Expected argument array".into()); };
            if args.len() > 1 || args.first().is_some_and(|value| !matches!(value, WireValue::Bool(_))) {
                return Err("recording-capture-targets: refresh must be boolean".into());
            }
            encode_json(&super::capture_targets::capture_targets()?)
        })()),
        "monitor-log-append" => Some((|| {
            let WireValue::Array(args) = decode(args)? else { return Err("Expected argument array".into()); };
            if args.len() != 1 { return Err("monitor-log-append expects one sample".into()); }
            let WireValue::Object(sample) = &args[0] else {
                return Err("monitor-log-append: sample must be a plain object".into());
            };
            let persisted = if std::env::var_os("RID_MOCK_LOG_DIR").is_some_and(|value| !value.is_empty()) {
                None
            } else {
                monitor_log_dir_setting(context.store)
            };
            encode_json(&super::monitor_log::append(sample, persisted.as_deref()))
        })()),
        "stream-connect" => Some((|| {
            let payload = optional_object(args)?.unwrap_or_else(|| json!({}));
            let stored = native_json(context.store, "obs-credential-load", json!([])).ok()
                .and_then(|value| value.as_str().map(str::to_owned));
            let provided = payload.get("password").and_then(Value::as_str).map(str::to_owned);
            if let Some(password) = &provided {
                let _ = native_json(context.store, "obs-credential-save", json!([password]));
            }
            let status = {
                let mut service = super::obs_stream::service().lock()
                    .map_err(|_| "OBS service lock is poisoned".to_owned())?;
                service.connect(&payload, provided.as_deref().or(stored.as_deref()))?
            };
            encode_json(&status)
        })()),
        "stream-status" => Some((|| {
            optional_object(args)?;
            let service = super::obs_stream::service().lock()
                .map_err(|_| "OBS service lock is poisoned".to_owned())?;
            encode_json(&service.status())
        })()),
        "stream-disconnect" => Some((|| {
            optional_object(args)?;
            let mut service = super::obs_stream::service().lock()
                .map_err(|_| "OBS service lock is poisoned".to_owned())?;
            encode_json(&service.disconnect())
        })()),
        "stream-scenes" => Some((|| {
            optional_object(args)?;
            let mut service = super::obs_stream::service().lock()
                .map_err(|_| "OBS service lock is poisoned".to_owned())?;
            encode_json(&service.scenes()?)
        })()),
        "stream-scene-set" => Some((|| {
            let payload = optional_object(args)?.unwrap_or_else(|| json!({}));
            let mut service = super::obs_stream::service().lock()
                .map_err(|_| "OBS service lock is poisoned".to_owned())?;
            encode_json(&service.set_scene(&payload)?)
        })()),
        "stream-start" => Some((|| {
            optional_object(args)?;
            let mut service = super::obs_stream::service().lock()
                .map_err(|_| "OBS service lock is poisoned".to_owned())?;
            encode_json(&service.start_stream()?)
        })()),
        "stream-stop" => Some((|| {
            optional_object(args)?;
            let mut service = super::obs_stream::service().lock()
                .map_err(|_| "OBS service lock is poisoned".to_owned())?;
            encode_json(&service.stop_stream()?)
        })()),
        "stream-microphone-mute" => Some((|| {
            let payload = optional_object(args)?.unwrap_or_else(|| json!({}));
            let mut service = super::obs_stream::service().lock()
                .map_err(|_| "OBS service lock is poisoned".to_owned())?;
            encode_json(&service.set_microphone_mute(&payload)?)
        })()),
        "stream-duck" => Some((|| {
            optional_object(args)?;
            let mut service = super::obs_stream::service().lock()
                .map_err(|_| "OBS service lock is poisoned".to_owned())?;
            encode_json(&service.duck()?)
        })()),
        "stream-duck-restore" => Some((|| {
            optional_object(args)?;
            let mut service = super::obs_stream::service().lock()
                .map_err(|_| "OBS service lock is poisoned".to_owned())?;
            encode_json(&service.restore_ducking())
        })()),
        "recording-choose-folder" => Some((|| {
            no_payload(channel, args)?;
            let default = recording_folder_path(context.store).ok();
            encode_json(&recording_folder_selection(context.store, super::dialogs::pick_folder(default.as_deref())?)?)
        })()),
        "monitor-log-choose-folder" => Some((|| {
            no_payload(channel, args)?;
            let persisted = monitor_log_dir_setting(context.store);
            let effective = super::monitor_log::effective_log_dir(persisted.as_deref())?;
            let dir = effective.to_string_lossy().into_owned();
            if context.mock_mode {
                return encode_json(&json!({"canceled": true, "dir": dir}));
            }
            match super::dialogs::pick_folder_titled(Some(&dir), "Select a log folder")? {
                Some(selected) => {
                    let location = super::recording_paths::recording_absolute_path(
                        Some(&json!(selected)), "location",
                        &super::recording_paths::SystemWin32Paths)?;
                    encode_json(&json!({"canceled": false, "dir": location}))
                }
                None => encode_json(&json!({"canceled": true, "dir": dir})),
            }
        })()),
        "game-catalog-add" => Some((|| {
            no_payload(channel, args)?;
            let reply = match super::dialogs::pick_executable(None)? {
                Some(path) => add_game_catalog_path(context.store, &path)?,
                None => game_catalog_canceled(context.store)?,
            };
            encode_json(&reply)
        })()),
        "profiles-list" => Some((|| {
            no_payload(channel, args)?;
            let profiles = native_json(context.store, "load-profiles", json!([]))?;
            let settings = native_json(context.store, "load-settings", json!([]))?;
            encode_json(&json!({"profiles": profiles, "settings": settings}))
        })()),
        "profiles-export" if !context.mock_mode => Some((|| {
            match decode(args)? {
                WireValue::Array(items) if items.is_empty() => {}
                _ => return Err("profiles-export takes no payload".into()),
            }
            let clock = super::platform_context::clock_snapshot().map_err(|error| error.to_string())?;
            let devices = super::gpu_devices::list_devices_merged();
            encode_json(&super::profile_transfer::export_envelope(context.store, &devices, &clock.now_iso)?)
        })()),
        "profiles-import" if !context.mock_mode => Some((|| {
            super::settings_patch::with_save_queue(|| {
                let WireValue::Array(items) = decode(args)? else { return Err("Expected argument array".into()); };
                let payload = items.first().cloned().unwrap_or(WireValue::Undefined);
                let devices = super::gpu_devices::list_devices_merged();
                encode_json(&super::profile_transfer::import_payload(context.store, &payload, &devices)?)
            })
        })()),
        "profiles-export-file" if !context.mock_mode => Some(
            super::profile_transfer_channels::export_file(args, context.store)
                .and_then(|reply| encode_json(&reply))
        ),
        "profiles-import-file" if !context.mock_mode => Some(
            super::profile_transfer_channels::import_file(args, context.store)
                .and_then(|reply| encode_json(&reply))
        ),
        // Store-only: safe in mock mode too (the mock keeps the native store
        // as the owner of the persisted profile rows).
        "profiles-save" => Some((|| {
            super::settings_patch::with_save_queue(|| {
                let WireValue::Array(items) = decode(args)? else { return Err("Expected argument array".into()); };
                let payload = items.first().cloned().unwrap_or(WireValue::Undefined);
                encode_json(&super::profile_write::save_profile(context.store, &WireValue::Array(vec![payload]), None)?)
            })
        })()),
        "profiles-update-settings" if !context.mock_mode => Some((|| {
            super::settings_patch::with_save_queue(|| {
                let WireValue::Array(items) = decode(args)? else { return Err("Expected argument array".into()); };
                let payload = items.first().cloned().unwrap_or(WireValue::Undefined);
                encode_json(&super::profile_write::update_profile_settings(
                    context.store, &WireValue::Array(vec![payload]),
                )?)
            })
        })()),
        "profiles-delete" if !context.mock_mode => Some((|| {
            super::settings_patch::with_save_queue(|| {
                let WireValue::Array(items) = decode(args)? else { return Err("Expected argument array".into()); };
                let payload = items.first().cloned().unwrap_or(WireValue::Undefined);
                encode_json(&super::profile_write::delete_profile(context.store, &WireValue::Array(vec![payload]))?)
            })
        })()),
        // The settings patch owns the settings-domain keys, the four cache
        // flags, Advanced Overlay fields whose panel/hotkey reactions are
        // native, and the RTSS boot preference. Remaining callback-owned
        // patches (classic overlay, unknown keys) delegate WHOLE before
        // any read or write.
        "profiles-settings-save" if !context.mock_mode => {
            // `settings_patch` owns a plain-JSON reply. Every other native
            // channel returns wire-encoded values, and the renderer bridge
            // decodes every reply with `decodeWire` - returning the raw object
            // here made every native key fail with "Invalid wire value".
            super::settings_patch::handle(context.store, args, context.build_kind)
                .map(|result| result.and_then(|value| encode_json(&value)))
        }
        "startup-get" if !context.mock_mode => Some((|| {
            no_payload(channel, args)?;
            encode_json(&super::startup::state(context.store, context.build_kind)?)
        })()),
        "startup-set" if !context.mock_mode => Some((|| {
            let items = args_array(channel, args)?;
            if items.len() != 1 { return Err("startup-set: enabled must be a boolean".into()); }
            let WireValue::Bool(enabled) = items[0] else { return Err("startup-set: enabled must be a boolean".into()); };
            super::startup::set_registration(context.build_kind, enabled)?;
            encode_json(&super::startup::state(context.store, context.build_kind)?)
        })()),
        "rtssStartupGet" if !context.mock_mode => Some((|| {
            no_payload(channel, args)?;
            super::settings_patch::with_save_queue(|| {
                let mut state = super::rtss_startup::state()?;
                let settings = native_json(context.store, "load-settings", json!([]))?;
                state["rtssOnBoot"] = json!(settings.get("rtssOnBoot").and_then(Value::as_bool) == Some(true));
                encode_json(&state)
            })
        })()),
        "rtssStartupSet" if !context.mock_mode => Some((|| {
            let items = args_array(channel, args)?;
            if items.len() != 1 { return Err("rtssStartupSet: enabled must be a boolean".into()); }
            let WireValue::Bool(enabled) = items[0] else { return Err("rtssStartupSet: enabled must be a boolean".into()); };
            super::settings_patch::with_save_queue(|| {
                let mut state = super::rtss_startup::set(enabled)?;
                let mut settings = native_json(context.store, "load-settings", json!([]))?;
                if !settings.is_object() { settings = json!({}); }
                settings["rtssOnBoot"] = json!(enabled);
                native_json(context.store, "save-settings", json!([settings]))?;
                state["rtssOnBoot"] = json!(enabled);
                encode_json(&state)
            })
        })()),
        "profiles-rename" => Some(super::settings_patch::with_save_queue(|| {
            let WireValue::Array(items) = decode(args)? else { return Err("profiles-rename expects two arguments".into()); };
            if items.len() != 2 { return Err("profiles-rename expects two arguments".into()); }
            let WireValue::String(id) = &items[0] else { return Err("profiles-rename: id must be a non-empty string".into()); };
            if id.is_empty() { return Err("profiles-rename: id must be a non-empty string".into()); }
            let WireValue::String(name) = &items[1] else { return Err("profiles-rename: name must be a non-empty string".into()); };
            let name = name.trim();
            if name.is_empty() { return Err("profiles-rename: name must be a non-empty string".into()); }
            let profiles = native_json(context.store, "load-profiles", json!([]))?;
            let mut profile = profiles.as_array().into_iter().flatten()
                .find(|profile| profile.get("id").and_then(Value::as_str) == Some(id))
                .cloned()
                .ok_or_else(|| format!("profiles-rename: profile '{id}' not found"))?;
            profile["name"] = json!(name);
            native_json(context.store, "save-profile", json!([profile]))?;
            let profiles = native_json(context.store, "load-profiles", json!([]))?;
            let settings = native_json(context.store, "load-settings", json!([]))?;
            encode_json(&json!({"profiles": profiles, "settings": settings}))
        })),
        "device-get" => Some((|| {
            no_payload(channel, args)?;
            let settings = native_json(context.store, "load-settings", json!([]))?;
            encode_json(&json!({
                "deviceId": settings.get("deviceId").cloned().unwrap_or(Value::Null),
                "deviceKey": settings.get("deviceKey").cloned().unwrap_or(Value::Null),
            }))
        })()),
        // The native preference reader only replaces Electron once inventory
        // and active-display proof are both available; otherwise it delegates.
        "device-preferred-get" if !context.mock_mode => {
            match no_payload_exact(channel, args) {
                Err(error) => Some(Err(error)),
                Ok(()) => {
                    let devices = super::gpu_devices::list_devices_merged();
                    let rows = devices.as_array().map(Vec::as_slice).unwrap_or(&[]);
                    super::device_selection::preferred_from_inventory(rows)
                        .map(|value| encode_json(&value))
                }
            }
        }
        // device-set is the only writer for the persisted device pair. The
        // native path keeps Electron's validation order and delegates when no
        // reliable inventory is present.
        "device-set" if !context.mock_mode => {
            let devices = super::gpu_devices::list_devices_merged();
            let rows = devices.as_array().map(Vec::as_slice).unwrap_or(&[]);
            if rows.is_empty() { None } else {
                Some(super::settings_patch::with_save_queue(|| {
                    let result = super::device_selection::device_set_or_none(context.store, rows, args);
                    if result.as_ref().is_some_and(|reply| reply.is_ok()) {
                        // The selected (deviceId, deviceKey) pair is the Arc
                        // Sleep routing/cache identity; a selection write
                        // invalidates the cached target/session immediately.
                        super::graphics::invalidate_arc_sleep_caches();
                    }
                    match result {
                        Some(result) => result.and_then(|value| encode_json(&value)),
                        None => Err("device-set: inventory is unavailable".into()),
                    }
                }))
            }
        }
        "advanced-mode-accepted-get" => Some((|| {
            no_payload(channel, args)?;
            let settings = native_json(context.store, "load-settings", json!([]))?;
            encode_json(&json!({"accepted": settings["advancedModeAccepted"].as_bool() == Some(true)}))
        })()),
        "advanced-mode-accepted-set" => Some(super::settings_patch::with_save_queue(|| {
            no_payload(channel, args)?;
            let mut settings = native_json(context.store, "load-settings", json!([]))?;
            if !settings.is_object() { settings = json!({}); }
            settings["advancedModeAccepted"] = json!(true);
            native_json(context.store, "save-settings", json!([settings]))?;
            encode_json(&json!({"accepted": true}))
        })),
        // OC mode is written to the native settings store, while in a mock run
        // the capability surface (including caps.ocMode) comes from Electron's
        // MockBackend. Keeping the writer native would let the two surfaces
        // disagree and the Tuning page's post-toggle caps re-read would snap
        // the toggle back. Both channels therefore delegate to the broker in
        // mock mode so the mode and its capability surface share one owner.
        "oc-mode-get" if !context.mock_mode => Some((|| {
            let items = args_array(channel, args)?;
            if items.len() != 1 { return Err("oc-mode-get takes one device id".into()); }
            let device_id = optional_device_id(&items[0], "oc-mode-get")?;
            let settings = native_json(context.store, "load-settings", json!([]))?;
            if device_id.is_none() {
                return encode_json(&json!({"ocMode": settings["ocMode"].as_str().unwrap_or("stock")}));
            }
            let device_key = resolve_device_key(device_id.unwrap(), "oc-mode-get")?;
            match device_key {
                Some(device_key) => encode_json(&oc_mode_get(&settings, Some(&device_key))),
                None => encode_json(&json!({"ocMode":"stock","deviceKey":Value::Null,"identityConflict":true})),
            }
        })()),
        "oc-mode-set" if !context.mock_mode => Some(super::settings_patch::with_save_queue(|| {
            let items = args_array(channel, args)?;
            if items.len() != 4 { return Err("oc-mode-set expects mode, device id, device key and current mode".into()); }
            let WireValue::String(mode) = &items[0] else { return Err("oc-mode-set: ocMode must be stock or advanced".into()); };
            if mode != "stock" && mode != "advanced" { return Err("oc-mode-set: ocMode must be stock or advanced".into()); }
            let device_id = optional_device_id(&items[1], "oc-mode-set")?;
            let expected_key = optional_string(&items[2], "oc-mode-set")?;
            let expected_mode = optional_string(&items[3], "oc-mode-set")?;
            if expected_mode.as_deref().is_some_and(|mode| mode != "stock" && mode != "advanced") {
                return Err("oc-mode-set: expected current mode must be stock, advanced or null".into());
            }
            let mut settings = native_json(context.store, "load-settings", json!([]))?;
            if !settings.is_object() { settings = json!({}); }
            let device_key = match device_id {
                Some(device_id) => {
                    let device_key = match resolve_device_key(device_id, "oc-mode-set")? {
                        Some(device_key) => device_key,
                        None => return Err("oc-mode-set: selected GPU identity changed; refresh and try again".into()),
                    };
                    if expected_key.as_deref().is_some_and(|expected| expected != device_key) {
                        return Err("oc-mode-set: device key mismatch".into());
                    }
                    let current = oc_mode_get(&settings, Some(&device_key));
                    let current = current["ocMode"].as_str().unwrap_or("stock");
                    if expected_mode.as_deref().is_some_and(|expected| expected != current) {
                        return Err("oc-mode-set: current mode changed".into());
                    }
                    Some(device_key)
                }
                None => None,
            };
            let result = oc_mode_set(&mut settings, mode, device_key.as_deref());
            native_json(context.store, "save-settings", json!([settings]))?;
            encode_json(&result)
        })),
        "waiver-get" if !context.mock_mode => {
            let device_id = match device_id_arg(channel, args) {
                Ok(device_id) => device_id,
                Err(error) => return Some(Err(error)),
            };
            // No IGCL adapter, no OC waiver: answer successfully without
            // touching the runtime so the read surface is not an error.
            if super::gpu_devices::denied_igcl_row(device_id).is_some() {
                return Some(encode_json(&json!({"accepted": false, "required": false})));
            }
            let path = match super::gpu_devices::locate_dll() {
                Some(path) => path,
                None => return waiver_read_failure(context.build_kind, "Intel graphics runtime was not found"),
            };
            let identity = match refusal_cache_identity_for_device_id(&path, device_id) {
                Ok(identity) => identity,
                Err(error) => return waiver_read_failure(context.build_kind, &error),
            };
            let (mode, waiver) = match native_mode_waiver_for_key(context.store, &identity.device_key) {
                Some(value) => value,
                None => return waiver_read_failure(context.build_kind, "GPU identity or mode settings are unavailable"),
            };
            let caps = match super::gpu_capabilities::capabilities_for_identity_without_fan_probe(&path, &identity, &mode, waiver) {
                Ok(caps) => caps,
                Err(error) => return waiver_read_failure(context.build_kind, &error),
            };
            Some(if caps["overclockingSupported"].as_bool() == Some(false) {
                encode_json(&json!({"accepted": false, "required": false}))
            } else {
                encode_json(&json!({"accepted": caps["waiverAccepted"].as_bool() == Some(true), "required": true}))
            })
        }
        "waiver-accept" if !context.mock_mode => {
            let (device_id, expected) = match waiver_accept_args(args, context.build_kind) {
                Ok(value) => value,
                Err(error) => return Some(Err(error)),
            };
            if super::gpu_devices::denied_igcl_row(device_id).is_some() {
                return Some(encode_json(&json!({"accepted": false, "required": false})));
            }
            let path = match super::gpu_devices::locate_dll() { Some(path) => path, None => return waiver_read_failure(context.build_kind, "Intel graphics runtime was not found") };
            let identity = match refusal_cache_identity_for_device_id(&path, device_id) {
                Ok(identity) => identity,
                Err(error) => return waiver_read_failure(context.build_kind, &error),
            };
            if let Some(expected) = expected {
                if let Err(error) = super::gpu_apply_identity::ensure_same_target(&expected, &identity) {
                    return Some(Err(error));
                }
            }
            let (mode, waiver) = match native_mode_waiver_for_key(context.store, &identity.device_key) {
                Some(value) => value,
                None => return waiver_read_failure(context.build_kind, "GPU identity or mode settings are unavailable"),
            };
            let caps = match super::gpu_capabilities::capabilities_for_identity_without_fan_probe(&path, &identity, &mode, waiver) {
                Ok(caps) => caps,
                Err(error) => return waiver_read_failure(context.build_kind, &error),
            };
            if caps["overclockingSupported"].as_bool() == Some(false) {
                return Some(encode_json(&json!({"accepted": false, "required": false})));
            }
            // D-PTL: accepting the OC waiver is itself a tuning write (the
            // IGCL waiver setter plus the persisted waiverAccepted flag), so
            // Panther Lake is held before either. This channel's reply shape
            // {accepted, required} cannot carry the held ok/errorCode/message
            // verdict, so the held refusal uses this channel's existing
            // Err(String) refusal shape (the same one an apply_waiver failure
            // or waiver_read_failure already returns): the exact held message
            // as the error text. The renderer treats a waiverAccept error as
            // a cancelled gate and proceeds with no write. The identity and
            // caps already resolved above prove PTL here. Non-PTL success
            // reply {accepted: true, required: true} is unchanged.
            let panther_lake = is_panther_lake_target(&caps, &identity);
            let (mut igcl, raw_index, _) = match super::gpu_capabilities::open_for_identity(&path, &identity) {
                Ok(session) => session,
                Err(error) => return waiver_read_failure(context.build_kind, &error),
            };
            let store = context.store;
            match gated_waiver_accept(panther_lake, || {
                let status = igcl.apply_waiver(raw_index);
                let _ = igcl.close();
                status.map_err(|error| error.to_string())?;
                super::settings_patch::with_save_queue(|| {
                    let mut settings = native_json(store, "load-settings", json!([]))?;
                    if !settings.is_object() { settings = json!({}); }
                    settings["waiverAccepted"] = json!(true);
                    native_json(store, "save-settings", json!([settings]))?;
                    Ok(())
                })
            }) {
                Ok(reply) => Some(encode_json(&reply)),
                Err(error) => Some(Err(error)),
            }
        }
        "apply-settings" if !context.mock_mode && !process_is_elevated() => {
            match native_apply_payload(args) {
                Err(error) => Some(Err(error)),
                // B-1: a PTL proof is held here too; None would forward the
                // write to the compatibility broker (no PTL predicate).
                Ok(_) => panther_lake_held_decline(panther_lake_identity_in_args(args)),
            }
        }
        "apply-settings" if !context.mock_mode && process_is_elevated() => {
            // A profile apply claims the native seam only with the renderer's
            // complete target proof; its proof errors must match the direct
            // apply's exactly.
            let profile_payload = match native_profile_apply_candidate(args) {
                Ok(payload) => payload,
                Err(error) => return Some(Err(error)),
            };
            let profile_apply = matches!(profile_payload, Some(_));
            let NativeApplyPayload { device_id, settings: requested_settings, expected_identity, .. } = match profile_payload {
                Some(payload) => payload,
                None => match native_apply_payload_with_temperature(args, temperature_lease.is_some()) {
                    Ok(Some(payload)) => payload,
                    Ok(None) => {
                        // B-1: shape-declined payloads whose proof is PTL are
                        // held here; the compat broker has no PTL predicate.
                        if panther_lake_identity_in_args(args) {
                            return Some(Err(super::device_limits::PANTHER_LAKE_TUNING_HELD_MESSAGE.to_owned()));
                        }
                        if !matches!(context.build_kind, BuildKind::Dev) {
                            if let Some(reason) = native_direct_apply_decline_reason(args) { return Some(Err(reason.into())); }
                        }
                        return None;
                    }
                    Err(error) => return Some(Err(error)),
                },
            };
            // B-1: PTL PCI proof from the payload identity, computed before
            // any early broker delegation below can return None.
            let panther_lake_early = is_panther_lake_identity(&expected_identity);
            let requested_temperature = requested_settings.get("tempLimitC")
                .and_then(Value::as_f64).filter(|value| value.is_finite());
            let leased_temperature = temperature_lease.is_some() && requested_temperature.is_some();
            if temperature_lease.is_some() && !leased_temperature { return panther_lake_held_decline(panther_lake_early); }
            // A profile is never an excuse for a second, unleased temperature
            // writer: an unleased profile temperature keeps its compatibility
            // broker route (lease begin/finish publication included).
            if profile_apply && requested_temperature.is_some() && temperature_lease.is_none() {
                return panther_lake_held_decline(panther_lake_early);
            }
            // The caller's selected key and PCI/BDF proof must match this
            // inventory snapshot before any capability read or write.
            if expected_identity.vendor != 0x8086 { return None; }
            let _apply_lock = if leased_temperature { None } else {
                match super::apply_lock::acquire() {
                    Ok(lock) => Some(lock),
                    Err(error) => return Some(Err(error)),
                }
            };
            let path = match super::gpu_devices::locate_dll() { Some(path) => path, None => return panther_lake_held_decline(panther_lake_early) };
            if let Err(error) = validate_apply_target(&path, device_id, &expected_identity) {
                return if leased_temperature { panther_lake_held_decline(panther_lake_early) } else { Some(Err(error)) };
            }
            if leased_temperature || profile_apply {
                // Duplicate rows or a conflicting LUID are ambiguous identity:
                // delegate (no native write) instead of risking the wrong
                // adapter.
                let fresh_identity = match refusal_cache_identity_for_device_id(&path, device_id) {
                    Ok(identity) => identity,
                    Err(_) => return panther_lake_held_decline(panther_lake_early),
                };
                if super::gpu_apply_identity::ensure_same_target(&expected_identity, &fresh_identity).is_err() {
                    return panther_lake_held_decline(panther_lake_early);
                }
            }
            let (stored_mode, waiver) = match native_mode_waiver_for_key(context.store, &expected_identity.device_key) {
                Some(value) => value,
                None => return Some(Err("GPU mode settings are unavailable".into())),
            };
            // M4O: a profile apply always GATES as advanced (the stock/advanced
            // mode is the interactive slider gate only - a saved profile
            // applies as saved against the driver's TRUE limits), while its
            // capability read keeps the stored mode like the broker's
            // getCapabilities does.
            let mode = if profile_apply { "advanced".to_owned() } else { stored_mode.clone() };
            let mut caps = match super::gpu_capabilities::capabilities_for_identity(&path, &expected_identity, &stored_mode, waiver) {
                Ok(caps) => caps,
                Err(error) if native_only_capabilities_fallback_allowed(context.build_kind, &error) => {
                    match native_capabilities_with_probe_or_read_only(
                        &path, &expected_identity, &stored_mode, waiver,
                    ) {
                        Ok(caps) => caps,
                        Err(error) => return Some(Err(error)),
                    }
                }
                Err(error) if native_capability_error_deferable(&error) => return panther_lake_held_decline(panther_lake_early),
                Err(_error) if leased_temperature => return panther_lake_held_decline(panther_lake_early),
                Err(error) => return Some(Err(error)),
            };
            if leased_temperature {
                let lease = match validate_temperature_lease_snapshot(
                    temperature_lease.expect("leased temperature has a snapshot"),
                    device_id,
                    &requested_settings,
                    &expected_identity,
                ) {
                    Ok(lease) => lease,
                    Err(error) => return Some(Err(format!("native-temperature-preflight-declined: {error}"))),
                };
                let cache_identity = match refusal_cache_identity_for_device_id(&path, device_id) {
                    Ok(identity) => identity,
                    Err(_) => return panther_lake_held_decline(panther_lake_early),
                };
                if super::gpu_apply_identity::ensure_same_target(&expected_identity, &cache_identity).is_err() {
                    return panther_lake_held_decline(panther_lake_early);
                }
                let cache = match super::profile_apply_preflight::ProfileTempCeilings::snapshot_for_device(
                    &cache_identity.device_key,
                ) {
                    Ok(cache) => cache,
                    Err(_) => return panther_lake_held_decline(panther_lake_early),
                };
                let current_ceiling = cache.get("ceilings").and_then(|ceilings| ceilings.get("tempLimitC"))
                    .and_then(Value::as_f64);
                let cache_generation = cache.get("generation").and_then(Value::as_u64);
                if cache.get("status").and_then(Value::as_str) != Some("available")
                    || cache_generation != Some(lease.cache_generation)
                    || current_ceiling != lease.learned_ceiling {
                    return panther_lake_held_decline(panther_lake_early);
                }
                // The lease snapshots capabilities using the stored mode;
                // profile applies separately use advanced mode for write gating.
                if !temperature_lease_mode_matches_stored(lease.oc_mode.as_deref(), &stored_mode)
                    || !temperature_ranges_compatible(
                        caps.get("ranges").and_then(|ranges| ranges.get("tempLimitC")),
                        &lease.range,
                    ) {
                    return panther_lake_held_decline(panther_lake_early);
                }
                caps["ranges"]["tempLimitC"] = lease.range.clone();
                if let Some(ceiling) = lease.learned_ceiling {
                    if !caps.get("learnedCeilings").is_some_and(Value::is_object) {
                        caps["learnedCeilings"] = json!({});
                    }
                    caps["learnedCeilings"]["tempLimitC"] = json!(ceiling);
                } else if let Some(learned) = caps.get_mut("learnedCeilings").and_then(Value::as_object_mut) {
                    learned.remove("tempLimitC");
                }
                let _lease_ordering = (&lease.epoch, lease.transaction_sequence, lease.cache_generation, &lease.target);
            }
            let request_has_fan = ["fanMode", "fanCurve", "fixedFanPct"].iter()
                .any(|key| requested_settings.get(*key).is_some_and(|value| !value.is_null()));
            if caps.get("overclockingSupported") == Some(&Value::Bool(false)) {
                let mut per_control = Map::new();
                if let Some(entries) = requested_settings.as_object() {
                    for key in entries.keys() {
                        per_control.insert(key.clone(), json!({
                            "ok": false,
                            "errorCode": "unsupported",
                            "message": "overclocking is not supported on this GPU",
                        }));
                    }
                }
                let result = json!({"ok": per_control.is_empty(), "perControl": per_control});
                let state = super::gpu_capabilities::current_settings_for_identity(&path, &expected_identity).ok().unwrap_or(Value::Null);
                if request_has_fan {
                    super::fan_resume::notify_native_apply(&expected_identity, &requested_settings, &json!({"result": result, "state": state}));
                }
                return Some(encode_json(&json!({"result": result, "state": state})));
            }
            let ranges = caps.get("ranges");
            let apply_ranges = ranges;
            // Owned copies: the profile plan below rewrites caps["ranges"],
            // so no live borrow of caps may cross the plan block.
            let limits_pci_device_id = caps.get("pciDeviceId").and_then(Value::as_str).map(str::to_owned);
            let limits_aib_vendor = caps.get("aibVendor").and_then(Value::as_str).map(str::to_owned);
            let limits = super::apply_gates::LimitsKey {
                pci_device_id: limits_pci_device_id.as_deref(),
                aib_vendor: limits_aib_vendor.as_deref(),
            };
            // D-PTL follow-up: the caps row plus the inventory-validated
            // expected identity identify a Panther Lake target once for every
            // services-owned routing gate below (Sysman power pair, Sysman
            // voltage apply/clear, legacy extended W/C, and the in-transaction
            // IGCL waiver). Reads are unaffected; only tuning writes are held.
            let panther_lake = is_panther_lake_target(&caps, &expected_identity);
            if let Some(refusal) = super::apply_gates::oc_mode_refusal(&mode, &requested_settings, ranges, Some(limits)) {
                let state = super::gpu_capabilities::current_settings_for_identity(&path, &expected_identity).ok().unwrap_or(Value::Null);
                let result = json!({"ok": false, "perControl": super::apply_gates::refusal_per_control(&refusal)});
                if request_has_fan { super::fan_resume::notify_native_apply(&expected_identity, &requested_settings, &json!({"result": result, "state": state})); }
                return Some(encode_json(&json!({"result": result, "state": state, "ocModeRefused": true})));
            }
            // A profile temperature refusal is owned by the shared refusal
            // cache plan below (the broker's M50 gate): its ceiling is the
            // learned cache ceiling, never the mode-gated broker range.
            if leased_temperature && !profile_apply {
                let mut effective_ranges = super::apply_gates::extended_ranges_for(&caps);
                if let (Some(broker_range), Some(effective_range)) = (
                    caps.get("ranges").and_then(|ranges| ranges.get("tempLimitC")),
                    effective_ranges.get_mut("tempLimitC"),
                ) {
                    if let (Some(broker_max), Some(effective_max)) = (
                        broker_range.get("max").and_then(Value::as_f64),
                        effective_range.get("max").and_then(Value::as_f64),
                    ) {
                        if broker_max < effective_max {
                            effective_range["max"] = json!(broker_max);
                            if effective_range.get("default").and_then(Value::as_f64).is_some_and(|default| default > broker_max) {
                                effective_range["default"] = json!(broker_max);
                            }
                        }
                    }
                }
                if let Some(refusal) = super::apply_gates::temp_capability_refusal(&requested_settings, Some(&effective_ranges)) {
                    let state = super::gpu_capabilities::current_settings_for_identity(&path, &expected_identity).ok().unwrap_or(Value::Null);
                    let result = json!({"ok": false, "perControl": super::apply_gates::temp_capability_per_control(&refusal)});
                    return Some(encode_json(&json!({"result": result, "state": state})));
                }
            }
            // Keep the requested controls unchanged here. The scalar IGCL
            // backend performs its own range clamp at the setter boundary.
            let mut settings = requested_settings.clone();
            let mut profile_vf_bracket = false;
            let mut stock_vf_profile = profile_apply
                && settings.get("vfCurveProfileStock") == Some(&Value::Bool(true));
            let profile_has_vf = profile_apply && settings.get("vfCurve").is_some();
            if stock_vf_profile || profile_has_vf {
                match resolve_profile_vf_settings(&settings, &caps, &path, &expected_identity) {
                    Ok((resolved, is_stock, bracketed)) => {
                        settings = resolved;
                        stock_vf_profile = is_stock;
                        profile_vf_bracket = bracketed;
                    }
                    Err(reply) => return Some(encode_json(&reply)),
                }
            }
            let has_vf = settings.get("vfCurve").is_some();
            let has_fan = ["fanMode", "fanCurve", "fixedFanPct"].iter()
                .any(|key| settings.get(*key).is_some_and(|value| !value.is_null()));
            let has_lock = settings.get("gpuLock").is_some_and(|value| !value.is_null());
            let voltage_units_v = apply_ranges
                .and_then(|ranges| ranges.get("gpuVoltOffsetV"))
                .and_then(|range| range.get("units"))
                .and_then(Value::as_str) == Some("V");
            let voltage_request = if profile_vf_bracket { None } else {
                voltage_units_v
                    .then(|| settings.get("gpuVoltOffsetV").and_then(Value::as_f64))
                    .flatten()
            };
            let negative_voltage = voltage_request.is_some_and(|value| value < -0.0005);
            let zero_voltage = voltage_request.is_some_and(|value| value.abs() <= 0.0005);
            let positive_voltage = voltage_request.is_some_and(|value| value > 0.0005);
            let power_value = settings.get("powerLimitW").and_then(Value::as_f64);
            let sysman_power_requested = mode == "advanced"
                && apply_ranges.and_then(|ranges| ranges.get("powerLimitW")).and_then(|range| range.get("units")).and_then(Value::as_str) == Some("W")
                && power_value.is_some_and(|value| value > 315.0);
            let profile_driver_ranges = caps.get("driverRanges").cloned();
            let profile_legacy = if profile_apply {
                match super::apply_gates::split_profile_by_driver_witness(
                    &settings, profile_driver_ranges.as_ref(), sysman_power_requested,
                ) {
                    Ok((_, legacy)) => Some(legacy),
                    Err(error) => return Some(Err(error)),
                }
            } else { None };
            let mut unavailable_caps = caps.clone();
            if profile_apply {
                // M4O: a profile keys the extended-unavailable probe on the
                // bundled 2023 runtime's own capability (the broker's
                // oldIgcl.isCapable override), never on the stored mode the
                // caps read used.
                if let Some(map) = unavailable_caps.as_object_mut() {
                    let (legacy_power, legacy_temp) = super::legacy_igcl::capability();
                    map.insert("extendedRanges".into(), json!(legacy_power || legacy_temp));
                }
            }
            let mut plan_refusals = json!({});
            let mut extended_unavailable_partial = false;
            if profile_apply {
                let (routed_settings, refused) = native_profile_extended_unavailable_plan(
                    &settings,
                    &unavailable_caps,
                    profile_legacy.as_ref().expect("profile routing is preflighted"),
                );
                if refused.as_object().is_some_and(|entries| !entries.is_empty()) {
                    let routed_count = routed_settings.as_object().map(|entries| entries.len()).unwrap_or(0);
                    if routed_count == 0 {
                        let state = super::gpu_capabilities::current_settings_for_identity(&path, &expected_identity).ok().unwrap_or(Value::Null);
                        let reply = json!({"result":{"ok":false,"perControl":refused},"state":state,"extendedUnavailable":true});
                        return Some(encode_json(&reply));
                    }
                    plan_refusals = refused;
                    settings = routed_settings;
                    extended_unavailable_partial = true;
                }
                // M50: the shared process refusal cache owns the learned
                // temperature ceiling for profile applies. A cache error
                // declines (the broker reproduces the refusal-cache
                // envelope); a refused temperature is routed out of the
                // native write exactly like the broker's clamp step.
                let plan = match super::profile_apply_preflight::ProfileTempCeilings::plan_session_profile_apply(
                    &expected_identity.device_key, &settings, &caps,
                ) {
                    Ok(plan) => plan,
                    Err(_) => return panther_lake_held_decline(panther_lake),
                };
                let refused_count = plan.refused_per_control.as_object().map(|map| map.len()).unwrap_or(0);
                let routed_count = plan.routed_settings.as_object().map(|map| map.len()).unwrap_or(0);
                if refused_count > 0 && routed_count == 0 {
                    let state = super::gpu_capabilities::current_settings_for_identity(&path, &expected_identity).ok().unwrap_or(Value::Null);
                    let cache_unavailable = plan.refused_per_control.as_object().is_some_and(|map| map.values().any(|entry| {
                        entry.get("errorCode").and_then(Value::as_str) == Some("refusal-cache-unavailable")
                    }));
                    let mut all_refusals = plan.refused_per_control;
                    if let (Some(merged), Some(extended)) = (all_refusals.as_object_mut(), plan_refusals.as_object()) {
                        for (key, value) in extended { merged.insert(key.clone(), value.clone()); }
                    }
                    let mut envelope = json!({"result": {"ok": false, "perControl": all_refusals}, "state": state});
                    if cache_unavailable {
                        envelope["temperatureRefusalCacheUnavailable"] = json!(true);
                    } else {
                        envelope["capabilityCeilingRefused"] = json!(true);
                    }
                    return Some(encode_json(&envelope));
                }
                let mut merged_refusals = plan.refused_per_control;
                if let (Some(merged), Some(extended)) = (
                    merged_refusals.as_object_mut(),
                    plan_refusals.as_object(),
                ) {
                    for (key, value) in extended { merged.insert(key.clone(), value.clone()); }
                }
                plan_refusals = merged_refusals;
                settings = plan.routed_settings;
                // M4O (NEW-1): a profile clamps against the driver's TRUE
                // limits (extendedRangesFor), never the mode-gated
                // caps.ranges that would silently reduce a saved value.
                let shaped_ranges = super::apply_gates::extended_ranges_for(&caps);
                if let Some(map) = caps.as_object_mut() {
                    map.insert("ranges".into(), shaped_ranges);
                }
            }
            let ranges = caps.get("ranges");
            let mut sysman_context = if sysman_power_requested || voltage_request.is_some() {
                let (bus, device, function) = (expected_identity.bus, expected_identity.slot, expected_identity.function);
                let mut session = match super::sysman::SysmanSession::load() { Ok(session) => session, Err(_) => return panther_lake_held_decline(panther_lake) };
                let bdf = super::sysman::Bdf { domain: 0, bus, device, function };
                let Some(mut device) = session.device(bdf) else {
                    return Some(Err("the requested GPU has no unique Sysman domain match".into()));
                };
                if voltage_request.is_some()
                    && super::sysman_voltage::SysmanVoltage::read_voltage(&mut device).is_err() {
                    return Some(Err("Sysman could not read the selected GPU voltage before apply; no GPU settings were changed".into()));
                }
                if sysman_power_requested
                    && super::sysman_power::SysmanPower::read_limits(&mut device).is_err() {
                    return Some(Err("Sysman could not read the selected GPU power limits before apply; no GPU settings were changed".into()));
                }
                drop(device);
                Some((session, bdf))
            } else { None };
            let a380_power_identity = expected_identity.vendor == 0x8086
                && expected_identity.device == 0x56a5
                && settings.get("powerLimitW").and_then(Value::as_f64).is_some();
            let (mut igcl, raw_index, _device, a380_v2_evidence) = if a380_power_identity {
                match super::gpu_capabilities::open_a380_v2_identity(&path, &expected_identity) {
                    Ok(opened) => (opened.igcl, opened.raw_index, opened.device, Some(opened.evidence)),
                    Err(error) => {
                        return a380_power_preflight_reply(&path, &expected_identity,
                            format!("A380 full-domain PCI identity is unavailable: {error}. No settings were written."),
                            "pci-identity-unavailable");
                    }
                }
            } else {
                match super::gpu_capabilities::open_for_identity(&path, &expected_identity) {
                    Ok((igcl, raw_index, device)) => (igcl, raw_index, device, None),
                    Err(error) => return Some(Err(error)),
                }
            };
            let snapshot = match igcl.controls_snapshot(raw_index) {
                Ok(snapshot) => snapshot,
                Err(_) => { let _ = igcl.close(); return panther_lake_held_decline(panther_lake); }
            };
            // The legacy Sysman undervolt extends the V/F curve and can make
            // the IGCL frequency-offset getter report a derived positive value
            // (for example +172 MHz) even though the user requested 0 MHz.
            // Preserve the user's requested/pre-apply offset in the returned
            // state so that value is never captured into a profile or sent by
            // the next apply.
            let pre_frequency_offset = snapshot.frequency_offset.filter(|value| value.is_finite());
            let fresh_driver_ranges = super::gpu_capabilities::raw_limit_ranges(&snapshot);
            if profile_apply && !super::apply_gates::profile_driver_witness_still_matches(
                &settings, profile_driver_ranges.as_ref().unwrap_or(&Value::Null), &fresh_driver_ranges,
            ) {
                let _ = igcl.close();
                return Some(Err("DriverStore limits changed during profile preflight; no settings were written".into()));
            }
            let mut a380_v1_power = false;
            let mut a380_w_companion = false;
            let mut a380_power_before_range: Option<Value> = None;
            if expected_identity.vendor == 0x8086 && expected_identity.device == 0x56a5 {
                if let Some(requested_w) = settings.get("powerLimitW").and_then(Value::as_f64) {
                    let before_range = profile_driver_ranges.as_ref()
                        .and_then(|ranges| ranges.get("powerLimitW"));
                    let fresh_range = fresh_driver_ranges.get("powerLimitW");
                    let (Some(before_range), Some(fresh_range)) = (before_range, fresh_range) else {
                        let _ = igcl.close();
                        return a380_power_preflight_reply(&path, &expected_identity,
                            "A380 power apply requires a same-device raw DriverStore W range. No settings were written.",
                            "driver-witness-unavailable");
                    };
                    if !super::apply_gates::a380_power_witness_still_matches(before_range, fresh_range) {
                        let _ = igcl.close();
                        return a380_power_preflight_reply(&path, &expected_identity,
                            "A380 raw DriverStore units/min/max/step changed during preflight. No settings were written.",
                            "stale-target");
                    }
                    // Profiles gate as advanced for ordinary ranges, but that
                    // does not change the device's persisted interactive mode.
                    let pair_above_stock = match a380_should_apply_w_pair(&stored_mode, fresh_range, requested_w) {
                        Ok(needed) => needed,
                        Err(message) => {
                            let _ = igcl.close();
                            return a380_power_preflight_reply(&path, &expected_identity, message, "driver-witness-unavailable");
                        }
                    };
                    let pci_device_id = format!("0x{:08x}", expected_identity.device);
                    match super::apply_gates::a380_power_exception_route(
                        Some(&pci_device_id), &stored_mode, waiver, None, Some(before_range), requested_w,
                    ) {
                        Ok(super::apply_gates::A380PowerRoute::LegacyV1 { .. }) => {
                            let evidence = a380_v2_evidence.as_ref()
                                .expect("A380 power identity uses the strict V2 opener");
                            match evidence.target {
                                super::igcl_read_only::PciAddressObservation::Known(address)
                                    if address.matches_apply_identity(&expected_identity) => {}
                                super::igcl_read_only::PciAddressObservation::Known(_) => {
                                    let _ = igcl.close();
                                    return a380_power_preflight_reply(&path, &expected_identity,
                                        "ctlPciGetProperties did not match the selected A380 ApplyIdentity. No settings were written.",
                                        "stale-target");
                                }
                                super::igcl_read_only::PciAddressObservation::Unsupported => {
                                    let _ = igcl.close();
                                    return a380_power_preflight_reply(&path, &expected_identity,
                                        "A380 full-domain PCI identity is unavailable: ctlPciGetProperties: IGCL returned 0x4000000a. No settings were written.",
                                        "pci-identity-unavailable");
                                }
                            }
                            a380_v1_power = true;
                            a380_w_companion = pair_above_stock;
                            a380_power_before_range = Some(before_range.clone());
                        }
                        Ok(super::apply_gates::A380PowerRoute::DriverStore) => { a380_w_companion = pair_above_stock; }
                        Ok(super::apply_gates::A380PowerRoute::NotApplicable) => {
                            let _ = igcl.close();
                            return a380_power_preflight_reply(&path, &expected_identity,
                                "The A380 V1 power route could not bind its PCI identity. No settings were written.",
                                "stale-target");
                        }
                        Err(error) => {
                            let _ = igcl.close();
                            let code = error.error_code();
                            return a380_power_preflight_reply(
                                &path, &expected_identity, error.message, code,
                            );
                        }
                    }
                }
            }
            let units = super::gpu_apply::ScalarUnits::from_oc(&snapshot.oc);
            let mut legacy_targets: Vec<(&'static str, f64)> = Vec::new();
            let mut split_legacy = if profile_apply {
                match super::apply_gates::split_profile_by_driver_witness(
                    &settings, profile_driver_ranges.as_ref(), sysman_power_requested,
                ) {
                    Ok((_, legacy)) => legacy,
                    Err(error) => { let _ = igcl.close(); return Some(Err(error)); }
                }
            } else {
                super::apply_gates::split_by_runtime(
                    &settings, ranges, Some(&mode), sysman_power_requested, Some(limits),
                ).1
            };
            if a380_v1_power {
                if let (Some(map), Some(value)) = (split_legacy.as_object_mut(), settings.get("powerLimitW")) {
                    map.insert("powerLimitW".into(), value.clone());
                }
            }
            for key in ["powerLimitW", "tempLimitC"] {
                if let Some(value) = split_legacy.get(key).and_then(Value::as_f64) {
                    legacy_targets.push((if key == "powerLimitW" { "powerLimitW" } else { "tempLimitC" }, value));
                }
            }
            if a380_w_companion {
                legacy_targets.retain(|(key, _)| *key != "powerLimitW");
            }
            let target_names = legacy_targets.iter().map(|(key, _)| *key).collect::<Vec<_>>();
            let unsupported_legacy = super::apply_gates::unsupported_legacy_targets(&target_names, &caps);
            if !panther_lake && !unsupported_legacy.is_empty() {
                let _ = igcl.close();
                if a380_v1_power && unsupported_legacy.contains(&"powerLimitW") {
                    let message = "The A380 V1 power exception is unavailable on this driver; the power limit was not applied.";
                    let state = super::gpu_capabilities::current_settings_for_identity(&path, &expected_identity).ok().unwrap_or(Value::Null);
                    return Some(encode_json(&json!({"result":{"ok":false,"perControl":{
                        "powerLimitW":{"ok":false,"errorCode":"unsupported","message":message}
                    }},"state":state})));
                }
                return None;
            }
            // PTL legacy targets are held below without loading the legacy
            // runtime (or delegating to the broker, which could write): the
            // targets stay in legacy_targets so scalar routing still removes
            // them, and the synthetic held verdict is emitted at the legacy
            // apply point.
            let mut a380_identity_proof: Option<super::legacy_igcl::A380IdentityProof> = None;
            let legacy_context = if panther_lake || (legacy_targets.is_empty() && !a380_v1_power) { None } else {
                let legacy_path = match super::legacy_igcl::locate_dll() {
                    Some(path) => path,
                    None if a380_v1_power => {
                        let _ = igcl.close();
                        return a380_power_preflight_reply(&path, &expected_identity,
                            "The bundled V1 runtime is unavailable for the A380 power exception; no power setter was called.", "unsupported");
                    }
                    None => return None,
                };
                let mut legacy = match super::legacy_igcl::LegacyIgcl::load(&legacy_path) {
                    Ok(legacy) => legacy,
                    Err(_) if a380_v1_power => {
                        let _ = igcl.close();
                        return a380_power_preflight_reply(&path, &expected_identity,
                            "The bundled V1 runtime could not verify the A380 target; no power setter was called.", "unsupported");
                    }
                    Err(_) => return None,
                };
                // The A380 exception never authorizes a legacy handle from a
                // PCI-only, ordinal, name, LUID or single-device assumption.
                // The pure resolver consumes the complete V1 enumeration and
                // the preserved V2 full-domain evidence before the legacy
                // waiver and every legacy write.
                let (index, proof) = if a380_v1_power {
                    let v2 = a380_v2_evidence.as_ref()
                        .expect("A380 V1 exception has strict V2 evidence");
                    let observations = match legacy.complete_observations() {
                        Ok(rows) => rows,
                        Err(error) => {
                            let _ = igcl.close();
                            return a380_power_preflight_reply(
                                &path, &expected_identity,
                                format!("A380 V1 full-domain identity proof failed: {error}. No settings were written."),
                                "stale-target",
                            );
                        }
                    };
                    let pnp = a380_pnp_evidence(&expected_identity);
                    match super::legacy_igcl::resolve_a380_identity(
                        &expected_identity, v2, &observations, true, Some(pnp),
                        super::legacy_igcl::LuidPolicy::NotRequested,
                    ) {
                        Ok(proof) => (proof.index(), Some(proof)),
                        Err(refusal) => {
                            let _ = igcl.close();
                            return a380_identity_refusal_reply(&path, &expected_identity, &refusal);
                        }
                    }
                } else {
                    let (index, pci_fallback) = match bind_legacy_preflight(
                        None,
                        &expected_identity,
                        &mut legacy,
                        |legacy| legacy.complete_observations(),
                        |legacy| legacy.unique_index_for_identity(&expected_identity),
                    ) {
                        Ok(bound) => bound,
                        Err(error) => return Some(Err(error)),
                    };
                    if pci_fallback {
                        let current = match igcl.enumerate_adapters() { Ok(rows) => rows, Err(error) => return Some(Err(error.to_string())) };
                        if !super::legacy_igcl::current_identity_is_unique(&current, &expected_identity, raw_index) {
                            return Some(Err("legacy IGCL PCI fallback cannot uniquely prove the current GPU".into()));
                        }
                    }
                    (index, None)
                };
                if let Some(proof) = proof { a380_identity_proof = Some(proof); }
                Some((legacy, index))
            };
            let temp_legacy_requested = legacy_targets.iter().any(|(key, _)| *key == "tempLimitC");
            let leased_temperature_control = leased_temperature && settings.get("tempLimitC").is_some();
            if leased_temperature_control && !temp_legacy_requested
                && caps.get("controls").and_then(|controls| controls.get("tempLimit")) != Some(&Value::Bool(true)) {
                let _ = igcl.close();
                return panther_lake_held_decline(panther_lake);
            }
            if leased_temperature_control && !temp_legacy_requested && igcl.scalar_backend(raw_index).is_none() {
                let _ = igcl.close();
                return panther_lake_held_decline(panther_lake);
            }
            // The broker FIFO is already held. Acquire the cross-process GPU
            // mutex only after every identity/capability/runtime preflight.
            // Keep it through every setter and read-back in a mixed profile;
            // the guard drops when this invocation returns, before lease finish.
            let _temperature_apply_lock = if leased_temperature {
                match super::apply_lock::acquire() {
                    Ok(lock) => Some(lock),
                    Err(error) => { let _ = igcl.close(); return Some(Err(error)); }
                }
            } else { None };
            if a380_w_companion {
                if let Err(refusal) = a380_sysman_preflight_for_identity(&expected_identity) {
                    let _ = igcl.close();
                    let state = super::gpu_capabilities::current_settings_for_identity(&path, &expected_identity)
                        .ok().unwrap_or(Value::Null);
                    return Some(encode_json(&json!({
                        "result": {"ok": false, "perControl": {"powerLimitW": refusal}},
                        "state": state,
                    })));
                }
            }
            // Every runtime/adapter/read availability check above completes
            // before the waiver setters. Once a setter is attempted, errors
            // return an error to this caller and never replay through the
            // compatibility broker.
            if let Some((legacy, index)) = legacy_context.as_ref() {
                if let Err(error) = legacy.apply_waiver(*index) {
                    let _ = igcl.close();
                    return Some(Err(error));
                }
            }
            // A PTL apply sends no tuning write at all, including the waiver
            // setter that normally precedes them in this transaction.
            if waiver && !panther_lake {
                if let Err(error) = igcl.apply_waiver(raw_index) {
                    let _ = igcl.close();
                    return Some(Err(error.to_string()));
                }
            }
            let lock_nonzero = has_lock && (
                settings["gpuLock"]["voltageV"].as_f64().unwrap_or(0.0) != 0.0
                || settings["gpuLock"]["freqMhz"].as_f64().unwrap_or(0.0) != 0.0);
            // A positive V-unit write must not land on top of a stale legacy
            // Sysman undervolt. Verify the Sysman offset is zero first; a
            // failed clear blocks the IGCL voltage write instead of applying
            // an ambiguous pair.
            let mut voltage_cleanup_failure: Option<Value> = None;
            if positive_voltage {
                if let Some((session, bdf)) = sysman_context.as_mut() {
                    let result = sysman_voltage_clear(session, *bdf, waiver, panther_lake);
                    if result.get("ok") != Some(&Value::Bool(true)) {
                        voltage_cleanup_failure = Some(result);
                    }
                }
            }
            let mut scalar_settings = settings.clone();
            if profile_vf_bracket {
                // The legacy VF bracket owns both offset writes. Keep them out
                // of the normal scalar pass so the order is zero -> curve ->
                // restore offsets.
                if let Some(map) = scalar_settings.as_object_mut() {
                    map.remove("gpuFreqOffsetMhz");
                    map.remove("gpuVoltOffsetV");
                }
            }
            if lock_nonzero {
                scalar_settings["gpuFreqOffsetMhz"] = json!(0);
                scalar_settings["gpuVoltOffsetV"] = json!(0);
            }
            // The negative Alchemist offset is owned by the Sysman target API.
            // Clear the IGCL offset first (and report its result) so the two
            // writers never stack.
            if negative_voltage {
                scalar_settings["gpuVoltOffsetV"] = json!(0);
            }
            if positive_voltage && voltage_cleanup_failure.is_some() {
                if let Some(map) = scalar_settings.as_object_mut() { map.remove("gpuVoltOffsetV"); }
            }
            if let Some(map) = scalar_settings.as_object_mut() {
                for (key, _) in &legacy_targets { map.remove(*key); }
                if sysman_power_requested || a380_w_companion { map.remove("powerLimitW"); }
            }
            let mut applied = json!({"ok": true, "perControl": {}});
            if let Some(failure) = voltage_cleanup_failure {
                applied["perControl"]["gpuVoltOffsetV"] = failure;
            }
            let mut sysman_power_applied: Option<f64> = None;
            let mut a380_companion_entry: Option<Value> = None;
            let lock_first = has_lock && !lock_nonzero
                && ["gpuFreqOffsetMhz", "gpuVoltOffsetV"].iter()
                    .any(|key| settings.get(*key).is_some_and(|value| !value.is_null()));
            if lock_first {
                let lock = match igcl.lock_backend(raw_index) {
                    Some(mut backend) => super::lock_apply::apply_gpu_lock(&settings, &caps, &mut backend),
                    None => json!({"ok": false, "perControl": {"gpuLock": {"ok": false, "errorCode": "unsupported", "message": "GPU lock API unavailable"}}}),
                };
                merge_per_control(&mut applied, &lock);
            }
            let scalar = match igcl.scalar_backend(raw_index) {
                Some(mut backend) => {
                    if leased_temperature_control && !temp_legacy_requested {
                        *attempted_temperature = super::gpu_apply::clamped_scalar(
                            &scalar_settings, &caps, super::gpu_apply::ScalarControl::TempLimit, true,
                        );
                    }
                    super::gpu_apply::apply_scalars(&scalar_settings, &caps, &units, &mut backend, true)
                }
                None => json!({"ok": false, "perControl": {}}),
            };
            merge_per_control(&mut applied, &scalar);
            if a380_w_companion && !a380_v1_power {
                if let Some(watts) = power_value {
                    a380_companion_entry = Some(match igcl.scalar_backend(raw_index) {
                        Some(mut backend) => {
                            let mut igcl_io = A380V2PowerIo { backend: &mut backend, units, caps: &caps };
                            let mut unused_driver = || Err("V2 route reads the scalar backend directly".into());
                            apply_a380_companion_on_device(&expected_identity, watts, A380CompanionRoute::DriverStore, &mut igcl_io, &mut unused_driver)
                        }
                        None => a380_power_refusal(
                            "A380 V2 power setter is unavailable; no power write was sent",
                            "io-failed",
                        ),
                    });
                }
            }
            if let Some((session, bdf)) = sysman_context.as_mut() {
                if negative_voltage && !lock_nonzero {
                    if applied["perControl"]["gpuVoltOffsetV"].get("readBackEqual") == Some(&Value::Bool(true)) {
                        let offset_v = settings.get("gpuVoltOffsetV").and_then(Value::as_f64).unwrap_or(0.0);
                        let mut result = sysman_voltage_apply(session, *bdf, offset_v, waiver, panther_lake);
                        if result.get("ok") != Some(&Value::Bool(true)) {
                            // The IGCL offset was already cleared and verified
                            // before entering Sysman. Even a Sysman preflight
                            // read failure can therefore leave the requested
                            // negative offset unapplied with the previous
                            // IGCL value removed; do not hide that partial
                            // state or attempt an unverified automatic restore.
                            result["stateMayHaveChanged"] = json!(true);
                            result["igclOffsetCleared"] = json!(true);
                            let detail = result["message"].as_str().unwrap_or("Sysman voltage offset was not applied.");
                            result["message"] = json!(format!("{detail}{}", igcl_cleared_note(detail)));
                        }
                        applied["perControl"]["gpuVoltOffsetV"] = result;
                    }
                } else if zero_voltage || (negative_voltage && lock_nonzero) {
                    // A zero request resets both writers. A lock-owned pair
                    // also clears any stale Sysman undervolt instead of
                    // layering the requested offset under the lock.
                    let result = sysman_voltage_clear(session, *bdf, waiver, panther_lake);
                    let ok = result.get("ok") == Some(&Value::Bool(true));
                    if negative_voltage && lock_nonzero {
                        applied["perControl"]["gpuVoltOffsetV"] = if ok {
                            json!({"ok": true, "readBackEqual": true})
                        } else { result };
                    } else if !ok {
                        applied["perControl"]["gpuVoltOffsetV"] = result;
                    } else if applied["perControl"].get("gpuVoltOffsetV").is_none() {
                        applied["perControl"]["gpuVoltOffsetV"] = json!({"ok": true, "readBackEqual": true});
                    }
                }
            }
            let mut a380_power_applied: Option<f64> = None;
            if let Some((mut legacy, legacy_index)) = legacy_context {
                let mut sibling_index = legacy_index;
                let mut sibling_target_valid = true;
                let mut io = NativeLegacyTargetIo {
                    legacy: &mut legacy,
                    expected: &expected_identity,
                    proof: a380_identity_proof,
                    refreshed_observations: Vec::new(),
                    stored_mode: &stored_mode,
                    waiver,
                    before_range: a380_power_before_range.as_ref(),
                    dll_path: &path,
                    device_id,
                    store: context.store,
                    leased_temperature,
                    attempted_temperature: &mut *attempted_temperature,
                };
                if a380_v1_power {
                    if let Some(watts) = power_value {
                        // A pair write can precede V1 re-enumeration. Until the
                        // dispatch proves the legacy handle again, do not send
                        // sibling writes on the old index.
                        let mut igcl_io = A380V1PowerIo { io: &mut io, index: legacy_index, target_valid: false };
                        let mut read_driver = || match igcl.scalar_backend(raw_index) {
                            Some(mut backend) => super::gpu_apply::ScalarBackend::get_scalar(&mut backend, super::gpu_apply::ScalarControl::PowerLimit)
                                .map(|raw| super::gpu_units::igcl_to_canonical(raw, f64::from(units.power_limit)))
                                .map_err(|code| format!("0x{code:08x}")),
                            None => Err("A380 V2 power getter is unavailable".into()),
                        };
                        a380_companion_entry = Some(apply_a380_companion_on_device(
                            &expected_identity, watts, A380CompanionRoute::LegacyV1, &mut igcl_io, &mut read_driver,
                        ));
                        sibling_index = igcl_io.index;
                        sibling_target_valid = igcl_io.target_valid;
                    }
                }
                if !legacy_targets.is_empty() {
                    let dispatch = dispatch_legacy_targets_with_validity(
                        &mut io, sibling_index, &legacy_targets,
                        if a380_w_companion { None } else { a380_v1_power.then_some("powerLimitW") },
                        sibling_target_valid,
                    );
                    if !a380_w_companion {
                        a380_power_applied = dispatch.exception_power_applied;
                    }
                    merge_per_control(&mut applied, &dispatch.result);
                }
            } else if panther_lake && !legacy_targets.is_empty() {
                // D-PTL: split/profile routing generated legacy W/C targets
                // the scalar/Sysman gates do not own. Hold each with the
                // shared message; no legacy runtime is loaded and no setter
                // runs. The leased-temperature attempted value mirrors the
                // legacy loop above minus the setter.
                let mut legacy_result = json!({"ok": false, "perControl": {}});
                for (key, value) in &legacy_targets {
                    if *key == "tempLimitC" && leased_temperature {
                        *attempted_temperature = Some(super::gpu_units::clamp_and_snap(*value, super::gpu_units::Range {
                            min: super::legacy_igcl::EXTENDED_TL_MIN_C,
                            max: super::legacy_igcl::EXTENDED_TL_MAX_C,
                            step: 1.0,
                        }));
                    }
                    legacy_result["perControl"][*key] = panther_lake_held();
                }
                merge_per_control(&mut applied, &legacy_result);
            }
            if let Some(entry) = a380_companion_entry.as_ref() {
                merge_a380_companion(&mut applied, entry);
                a380_power_applied = a380_state_power_watts(entry);
            }
            if let (Some((mut session, bdf)), Some(watts)) = (
                sysman_context.take(),
                sysman_power_requested.then(|| power_value.unwrap_or(315.0)),
            ) {
                let result = match session.device(bdf) {
                    Some(mut device) => gated_sysman_power_apply(&mut device, watts, panther_lake),
                    None => json!({"ok": false, "errorCode": "unsupported", "message": "the requested GPU has no unique Sysman power-domain match"}),
                };
                let mut sysman_result = json!({"ok": true, "perControl": {}});
                if result.get("ok") != Some(&Value::Bool(true)) { sysman_result["ok"] = json!(false); }
                else { sysman_power_applied = result.get("sustainedW").and_then(Value::as_f64); }
                sysman_result["perControl"]["powerLimitW"] = result;
                merge_per_control(&mut applied, &sysman_result);
            }
            if has_lock && !lock_first {
                let lock = match igcl.lock_backend(raw_index) {
                    Some(mut backend) => super::lock_apply::apply_gpu_lock(&settings, &caps, &mut backend),
                    None => json!({"ok": false, "perControl": {"gpuLock": {"ok": false, "errorCode": "unsupported", "message": "GPU lock API unavailable"}}}),
                };
                merge_per_control(&mut applied, &lock);
            }
            if has_fan {
                let fan = match igcl.fan_backend(raw_index) {
                    Some(mut backend) => super::fan_apply::apply_fan(&settings, &caps, &mut backend),
                    None => json!({"ok": false, "perControl": {"fanMode": {
                        "ok": false, "errorCode": "unsupported", "message": "no fans enumerated on this device",
                    }}}),
                };
                merge_per_control(&mut applied, &fan);
            }
            if has_vf {
                let search_admission = settings.get("vfCurveSearchAdmission") == Some(&Value::Bool(true))
                    || settings.get("vfCurveAutoTuned") == Some(&Value::Bool(true));
                // B1: the marker leg is authorized only by the native
                // journal for THIS device (read fail-closed: no journal
                // or a read error means unauthorized).
                let restore_journal = if settings.get("vfCurveRestoreWrite") == Some(&Value::Bool(true)) {
                    context.store.auto_oc_journal().read().ok().flatten()
                } else { None };
                let restore_provenance = restore_journal.as_ref().and_then(|journal| {
                    context.store.auto_oc_journal().restore_provenance(
                        &expected_identity.device_key, &journal.run_id, &journal.started_at)
                });
                let options = super::vf_apply::VfVerifyOptions {
                    driver_authoritative: super::vf_apply::is_battlemage(&caps),
                    search_admission,
                    manual_adaptive_normalization: vf_manual_adaptive_normalization(
                        &settings, profile_apply, search_admission,
                    ),
                    manual_strict_normalization: vf_manual_strict_normalization(
                        &settings, profile_apply, search_admission,
                    ),
                    restore_normalization: vf_restore_normalization(
                        &settings, profile_apply, search_admission,
                        restore_journal.as_ref(),
                        restore_provenance.as_ref(),
                        &expected_identity.device_key,
                    ),
                    ..Default::default()
                };
                let backend_unavailable = || json!({"ok": false, "perControl": {"vfCurve": {
                    "ok": false, "errorCode": "unsupported", "message": "VF backend unavailable",
                }}});
                let mut vf = if profile_vf_bracket {
                    match igcl.vf_backend(raw_index, units) {
                        Some(mut backend) => {
                            let mut validate = || validate_apply_target(&path, device_id, &expected_identity).is_ok();
                            let mut backend = RetryBoundVfBackend { inner: &mut backend, validate: &mut validate };
                            let mut apply_offsets = |frequency: f64, voltage: f64| {
                                match igcl.scalar_backend(raw_index) {
                                    Some(mut scalar) => super::gpu_apply::apply_scalars(
                                        &json!({"gpuFreqOffsetMhz": frequency, "gpuVoltOffsetV": voltage}),
                                        &caps, &units, &mut scalar, true,
                                    ),
                                    None => json!({"ok": false, "perControl": {}}),
                                }
                            };
                            super::vf_apply::apply_vf_curve_with_offsets(
                                &settings, &caps, &mut backend, &mut apply_offsets, &options,
                            )
                        }
                        None => backend_unavailable(),
                    }
                } else {
                    match igcl.vf_backend(raw_index, units) {
                        Some(mut backend) => {
                            let mut validate = || validate_apply_target(&path, device_id, &expected_identity).is_ok();
                            let mut backend = RetryBoundVfBackend { inner: &mut backend, validate: &mut validate };
                            super::vf_apply::apply_vf_curve(&settings, &caps, &mut backend, &options)
                        },
                        None => backend_unavailable(),
                    }
                };
                if stock_vf_profile && vf["ok"] == Value::Bool(true)
                    && !stock_vf_readback_matches(&settings, &vf) {
                    vf = json!({"ok": false, "perControl": {"vfCurve": {
                        "ok": false, "errorCode": "readback-unverified",
                        "message": "The applied VF curve did not match the verified STOCK curve.",
                        "readBackEqual": false, "silentNoop": false,
                        "readBackCurve": vf["perControl"]["vfCurve"]["readBackCurve"],
                        "applyTrace": vf["perControl"]["vfCurve"]["applyTrace"],
                    }}});
                }
                // Authoritative per-device latch state on the existing
                // vfCurve envelope. vf_apply stamps its own key first;
                // fill only what a replacement/unavailable envelope lacks,
                // and never touch the retained diagnostic.
                if let Some(entry) = vf["perControl"]["vfCurve"].as_object_mut() {
                    entry
                        .entry("deviceKey")
                        .or_insert_with(|| json!(expected_identity.device_key));
                    entry.entry("cleanupPending").or_insert_with(|| {
                        json!(super::vf_apply::cleanup_latched_for_device(
                            &expected_identity.device_key,
                        ))
                    });
                }
                super::vf_apply::append_apply_diagnostic(context.store.root(), &settings, &vf, options.search_admission);
                if let Some(entry) = vf["perControl"]["vfCurve"].as_object_mut() {
                    entry.remove("applyTrace");
                }
                merge_per_control(&mut applied, &vf);
            }
            let _ = igcl.close();
            let candidates: Vec<_> = super::gpu_apply::SCALAR_CONTROLS.iter().copied()
                .filter(|control| super::gpu_apply::is_momentary_lie_candidate(
                    &applied["perControl"][control.canonical()]))
                .collect();
            let mut state = None;
            if !candidates.is_empty() {
                std::thread::sleep(std::time::Duration::from_millis(400));
                state = super::gpu_capabilities::current_settings_for_identity(&path, &expected_identity).ok();
                if let Some(current) = state.as_ref() {
                    for control in candidates {
                        let Some(wanted) = super::gpu_apply::clamped_scalar(&settings, &caps, control, true) else { continue; };
                        let got = current.get(control.canonical()).and_then(Value::as_f64);
                        if got.is_some_and(|got| super::gpu_units::nearly_equal(got, wanted, 1e-9)) {
                            applied["perControl"][control.canonical()] = json!({"ok": true, "readBackEqual": true});
                        }
                    }
                }
            }
            let mut result = super::gpu_apply::finalize_apply_result(applied);
            if let Some(entry) = a380_companion_entry.as_ref() {
                reattach_a380_power_message(&mut result, entry);
            }
            if state.is_none() {
                state = super::gpu_capabilities::current_settings_for_identity(&path, &expected_identity).ok();
            }
            if let (Some(state), Some(watts)) = (state.as_mut(), sysman_power_applied) {
                if state.is_object() { state["powerLimitW"] = json!(watts); }
            }
            if let (Some(state), Some(watts)) = (state.as_mut(), a380_power_applied) {
                if state.is_object() && state.get("powerLimitW").and_then(Value::as_f64).is_none() {
                    state["powerLimitW"] = json!(watts);
                }
            }
            if negative_voltage {
                preserve_requested_frequency_offset(
                    &mut state,
                    settings.get("gpuFreqOffsetMhz").and_then(Value::as_f64),
                    pre_frequency_offset,
                );
            }
            // A voltage-only Alchemist apply must not expose the driver's
            // derived frequency offset on any later read. Keep the user's
            // effective value for this session (an explicit frequency change
            // replaces it; a zero/positive voltage clears the guard).
            if let Some(requested) = settings.get("gpuFreqOffsetMhz").and_then(Value::as_f64) {
                let accepted = result.get("perControl").and_then(|per| per.get("gpuFreqOffsetMhz"))
                    .and_then(|entry| entry.get("ok")).and_then(Value::as_bool) == Some(true);
                if accepted { remember_frequency_offset_guard(&expected_identity.device_key, requested); }
            } else if negative_voltage {
                if frequency_offset_guard(&expected_identity.device_key).is_none() {
                    if let Some(effective) = state.as_ref()
                        .and_then(|state| state.get("gpuFreqOffsetMhz")).and_then(Value::as_f64) {
                        remember_frequency_offset_guard(&expected_identity.device_key, effective);
                    }
                }
            } else if settings.get("gpuVoltOffsetV").and_then(Value::as_f64).is_some() {
                forget_frequency_offset_guard(&expected_identity.device_key);
            }
            if let Some(state) = state.as_mut() {
                apply_frequency_offset_guard(state, &expected_identity.device_key);
            }
            if profile_apply {
                // The broker merges capabilityPerControl AFTER runApply so the
                // refusal message survives finalize's hard-error-code
                // stripping; the native merge mirrors that order.
                super::gpu_apply::merge_planned_refusals(&mut result, &plan_refusals);
            }
            let mut reply = json!({"result": result, "state": state});
            if profile_apply && plan_refusals.as_object().is_some_and(|map| !map.is_empty()) {
                // withCapabilityFlags parity: the flags are derived from the
                // final per-control results only.
                let (refused, partial) = super::gpu_apply::capability_ceiling_flags(&reply["result"]);
                if refused {
                    reply["capabilityCeilingRefused"] = json!(true);
                    if partial { reply["capabilityCeilingPartial"] = json!(true); }
                }
            }
            if extended_unavailable_partial {
                reply["extendedUnavailable"] = json!(true);
                reply["extendedUnavailablePartial"] = json!(true);
            }
            if has_fan { super::fan_resume::notify_native_apply(&expected_identity, &settings, &reply); }
            Some(encode_json(&reply))
        }
        "games-scan" if !context.mock_mode => Some((|| {
            no_payload(channel, args)?;
            let mut scan = super::game_scan::scan();
            if scan.get("error").is_none() {
                let apps = scan.get("apps").cloned().unwrap_or_else(|| json!([]));
                match native_json(context.store, "game-sync-catalog", json!([apps, {"authoritative": true}])) {
                    Ok(catalog) => scan["catalog"] = catalog,
                    Err(error) => scan["sidecarError"] = json!(format!("Game catalog unavailable: {error}")),
                }
            }
            encode_json(&scan)
        })()),
        "game-catalog-list" => Some((|| {
            no_payload(channel, args)?;
            encode_json(&native_json(context.store, "game-load-catalog", json!([]))?)
        })()),
        "game-profiles-list" => Some((|| {
            no_payload(channel, args)?;
            let profiles = native_json(context.store, "load-profiles", json!([]))?;
            let ids: Vec<Value> = profiles.as_array().into_iter().flatten()
                .filter_map(|profile| profile.get("id").filter(|id| id.is_string()).cloned()).collect();
            let associations = native_json(context.store, "game-load", json!([ids]))?;
            encode_json(&json!({"associations": associations}))
        })()),
        "game-catalog-sync" if !context.mock_mode => Some((|| {
            let payload = single_json_payload(channel, args)?;
            let rows = payload.as_array().ok_or("game-catalog-sync: payload must be an array")?;
            let current_exe = std::env::current_exe().ok().map(|path| json!(path.to_string_lossy())).unwrap_or(Value::Null);
            for row in rows {
                let path = row.get("exePath").or_else(|| row.get("ExecutablePath")).cloned().unwrap_or(Value::Null);
                if super::game_candidate::validate_safe_game_candidate(&path, &current_exe, &[], true).is_none() {
                    return Err("game-catalog-sync: executable is not a safe existing game candidate".into());
                }
            }
            let apps = super::game_scan::normalize_scanned_apps(&Value::Array(rows.clone()), true);
            let catalog = native_json(context.store, "game-sync-catalog", json!([apps, {"authoritative": true}]))?;
            encode_json(&json!({"catalog": catalog}))
        })()),
        "game-profile-save" if !context.mock_mode => Some((|| {
            let payload = single_json_payload(channel, args)?;
            let object = payload.as_object().ok_or("game-profile-save: payload must be an object")?;
            let profile_id = object.get("profileId").and_then(Value::as_str)
                .ok_or("game-profile-save: profile not found")?;
            let profiles = native_json(context.store, "load-profiles", json!([]))?;
            let profile = profiles.as_array().into_iter().flatten()
                .find(|profile| profile.get("id").and_then(Value::as_str) == Some(profile_id))
                .ok_or("game-profile-save: profile not found")?;
            let exe_path = canonical_exe_path(object.get("exePath").unwrap_or(&Value::Null))
                .ok_or("game-profile-save: exePath must be an absolute Windows path")?;
            let mut association = payload.clone();
            association["profileId"] = profile.get("id").cloned().unwrap_or_else(|| json!(profile_id));
            association["exePath"] = json!(exe_path);
            let ids: Vec<Value> = profiles.as_array().into_iter().flatten()
                .filter_map(|profile| profile.get("id").filter(|id| id.is_string()).cloned()).collect();
            let associations = native_json(context.store, "game-upsert", json!([association, ids]))?;
            encode_json(&json!({"associations": associations}))
        })()),
        "game-profile-capabilities" if !context.mock_mode => Some((|| {
            let items = args_array(channel, args)?;
            if items.is_empty() || items.len() > 2 { return Err("game-profile-capabilities takes a device id and optional executable path".into()); }
            let WireValue::Number(device_id) = &items[0] else { return Err("game-profile-capabilities: invalid device id".into()); };
            let device_id = device_id.as_u64().ok_or("game-profile-capabilities: invalid device id")?;
            let exe_path = match items.get(1) {
                None | Some(WireValue::Undefined) | Some(WireValue::Null) => None,
                Some(WireValue::String(value)) => Some(value.as_str()),
                _ => return Err("game-profile-capabilities: exePath must be an absolute Windows executable path".into()),
            };
            let dll_path = super::gpu_devices::locate_dll().ok_or("IntelControlLib.dll was not found")?;
            encode_json(&super::game_profile_capabilities::capabilities(&dll_path, device_id, exe_path)?)
        })()),
        "game-settings-save" if !context.mock_mode => Some((|| {
            let payload = single_json_payload(channel, args)?;
            let dll_path = super::gpu_devices::locate_dll().ok_or("IntelControlLib.dll was not found")?;
            encode_json(&super::game_settings::save(context.store, &dll_path, &payload)?)
        })()),
        "game-settings-delete" if !context.mock_mode => Some((|| {
            let payload = single_json_payload(channel, args)?;
            let dll_path = super::gpu_devices::locate_dll().ok_or("IntelControlLib.dll was not found")?;
            encode_json(&super::game_settings::delete(context.store, &dll_path, &payload)?)
        })()),
        "game-profile-delete" if !context.mock_mode => Some((|| {            let payload = single_json_payload(channel, args)?;
            let object = payload.as_object().ok_or("game-profile-delete: payload must be an object")?;
            let profile_id = object.get("profileId").and_then(Value::as_str)
                .ok_or("game-profile-delete: profile not found")?;
            let profiles = native_json(context.store, "load-profiles", json!([]))?;
            if !profiles.as_array().into_iter().flatten()
                .any(|profile| profile.get("id").and_then(Value::as_str) == Some(profile_id)) {
                return Err("game-profile-delete: profile not found".into());
            }
            let ids: Vec<Value> = profiles.as_array().into_iter().flatten()
                .filter_map(|profile| profile.get("id").filter(|id| id.is_string()).cloned()).collect();
            let associations = native_json(context.store, "game-delete",
                json!([profile_id, object.get("exePath").cloned().unwrap_or(Value::Null), ids]))?;
            encode_json(&json!({"associations": associations}))
        })()),
        "game-session-list" if !context.mock_mode => Some((|| {
            no_payload(channel, args)?;
            encode_json(&native_json(context.store, "game-session-load", json!([]))?)
        })()),
        "game-session-latest" if !context.mock_mode => Some((|| {
            no_payload(channel, args)?;
            encode_json(&native_json(context.store, "game-session-latest", json!([]))?)
        })()),
        // Auto Tuning is native in every host, including the mock harness: the
        // live gate is elevation on a real host. Mock mode only reports a preview.
        "auto-oc-gate" => Some((|| {
            no_payload(channel, args)?;
            let mock = context.mock_mode;
            let dev = cfg!(debug_assertions);
            let elevated = process_is_elevated();
            let enabled = super::auto_oc::auto_oc_live_enabled(mock, elevated);
            let preview = mock;
            let build = if dev { "dev" } else { "release" };
            let reason = if mock {
                "Mock host: Auto Tuning preview only (no GPU writes)."
            } else if !elevated {
                "Restart Arc Power as administrator to enable the Auto Tuning live sweep."
            } else {
                "Auto Tuning live sweep is enabled."
            };
            encode_json(&json!({ "enabled": enabled, "build": build, "elevated": elevated, "reason": reason, "scope": "staged-pl-voltage-core+vf-curve", "preview": preview }))
        })()),
        "auto-oc-journal-get" => Some((|| {
            no_payload(channel, args)?;
            encode_json(&context.store.auto_oc_journal().get()?)
        })()),
        "auto-oc-journal-write" => Some((|| {
            let WireValue::Array(items) = decode(args)? else { return Err("Expected argument array".into()); };
            if items.len() != 1 { return Err("auto-oc-journal-write expects one journal record".into()); }
            let value = items[0].clone().into_json()?;
            encode_json(&context.store.auto_oc_journal().write(&value)?)
        })()),
        "auto-oc-journal-clear" => Some((|| {
            no_payload(channel, args)?;
            context.store.auto_oc_journal().clear()?;
            encode_json(&Value::Null)
        })()),
        "stability-reports-list" => Some((|| {
            no_payload(channel, args)?;
            encode_json(&native_json(context.store, "stability-list", json!([]))?)
        })()),
        "stability-report-latest" => Some((|| {
            no_payload(channel, args)?;
            encode_json(&native_json(context.store, "stability-latest", json!([]))?)
        })()),
        "registry-catalog" if !context.mock_mode => Some((|| {
            no_payload_exact(channel, args)?;
            let mut catalog = super::registry_catalog::read_catalog(super::registry_catalog::ApplyCapability {
                available: cfg!(windows),
                elevated: process_is_elevated(),
            })?;
            // Read-only TDR verdict for the renderer gate. `verdict()` is the
            // per-request assessment and fails closed: a missing launch record
            // is "unknown", never "safe". Nothing on this path writes HKLM.
            let verdict = super::tdr_policy::TdrPolicy::system(context.store.root()).cached();
            let policy = super::stability_contract::tdr_policy_view(Some(&verdict));
            encode_json(&registry_catalog_with_tdr_policy(catalog, policy))
        })()),
        // One native dispatcher serializes layout snapshots, mutations, cache
        // publication and the apply reaction. The store side is a single
        // settings+sidecar transaction; the host publishes the committed
        // settings snapshot afterwards. Mock runs, and payloads the tagged
        // codec cannot reduce to ordinary JSON, stay with the broker.
        "overlay-layouts-list" | "overlay-layout-rename" | "overlay-layout-save"
            | "overlay-layout-select" | "overlay-layout-delete" if !context.mock_mode => {
                match super::settings_patch::with_save_queue(|| {
                    Ok(super::overlay_layout_channels::handle(context.store, channel, args))
                }) {
                    Ok(Some(result)) => Some(result),
                    Ok(None) => None,
                    Err(error) => Some(Err(error)),
                }
            }
        "overlay-layouts-list" | "overlay-layout-rename" | "overlay-layout-save"
            | "overlay-layout-select" | "overlay-layout-delete" => None,
        "list-devices" if !context.mock_mode => {
            if let Err(error) = no_payload(channel, args) { Some(Err(error)) } else {
                let devices = super::gpu_devices::list_devices_merged();
                if devices.as_array().is_some_and(|devices| !devices.is_empty()) {
                    Some(encode_json(&devices))
                } else { None }
            }
        }
        "get-capabilities" if !context.mock_mode => {
            let device_id = match device_id_arg(channel, args) {
                Ok(device_id) => device_id,
                Err(error) => return Some(Err(error)),
            };
            // IGCL can only own an Intel adapter. A proven non-Intel row gets
            // its own read-only capability document instead of a driver load
            // that can only fail (ctlInit on an AMD adapter).
            if let Some(row) = super::gpu_devices::denied_igcl_row(device_id) {
                return Some(encode_json(&unsupported_vendor_capabilities(row.as_ref())));
            }
            let Some(path) = super::gpu_devices::locate_dll() else {
                return gpu_read_failure(context.build_kind, channel, "Intel graphics runtime was not found");
            };
            let identity = match refusal_cache_identity_for_device_id(&path, device_id) {
                Ok(identity) => identity,
                Err(error) => return gpu_read_failure(context.build_kind, channel, &error),
            };
            let Some((mode, waiver)) = native_mode_waiver_for_key(context.store, &identity.device_key) else {
                return gpu_read_failure(context.build_kind, channel, "GPU mode settings are unavailable");
            };
            let mut caps = match super::gpu_capabilities::capabilities_for_identity(&path, &identity, &mode, waiver) {
                Ok(caps) => caps,
                Err(error) if native_only_capabilities_fallback_allowed(context.build_kind, &error) => {
                    match native_capabilities_with_probe_or_read_only(
                        &path, &identity, &mode, waiver,
                    ) {
                        Ok(caps) => caps,
                        Err(error) => return gpu_read_failure(context.build_kind, channel, &error),
                    }
                }
                Err(error) => return gpu_read_failure(context.build_kind, channel, &error),
            };
            let cache_identity = match refusal_cache_identity_for_device_id(&path, device_id) {
                Ok(identity) => identity,
                Err(error) => return gpu_read_failure(context.build_kind, channel, &error),
            };
            if let Err(error) = super::gpu_apply_identity::ensure_same_target(&identity, &cache_identity) {
                return gpu_read_failure(context.build_kind, channel, &error);
            }
            let cache = match super::profile_apply_preflight::ProfileTempCeilings::snapshot_for_device(&cache_identity.device_key) {
                Ok(cache) => cache,
                Err(error) => return gpu_read_failure(context.build_kind, channel, &error),
            };
            merge_temperature_refusal_cache(&mut caps, &cache, &identity.device_key);
            Some(encode_json(&caps))
        }
        "get-current-settings" if !context.mock_mode => {
            let device_id = match device_id_arg(channel, args) {
                Ok(device_id) => device_id,
                Err(error) => return Some(Err(error)),
            };
            if let Some(row) = super::gpu_devices::denied_igcl_row(device_id) {
                return Some(encode_json(&unsupported_vendor_state(row.as_ref())));
            }
            let Some(path) = super::gpu_devices::locate_dll() else {
                return gpu_read_failure(context.build_kind, channel, "Intel graphics runtime was not found");
            };
            if native_mode_waiver(context.store, &path, device_id).is_none() {
                return gpu_read_failure(context.build_kind, channel, "GPU identity or mode settings are unavailable");
            }
            let identity = match refusal_cache_identity_for_device_id(&path, device_id) {
                Ok(identity) => identity,
                Err(error) => return gpu_read_failure(context.build_kind, channel, &error),
            };
            match super::gpu_capabilities::current_settings(&path, device_id) {
                Ok(mut state) => {
                    apply_accepted_temperature(&mut state, &identity.device_key);
                    apply_frequency_offset_guard(&mut state, &identity.device_key);
                    Some(encode_json(&state))
                }
                Err(error) => gpu_read_failure(context.build_kind, channel, &error),
            }
        }
        // M8 native Graphics surface. The arm only exists on an elevated,
        // non-mock host; `graphics::get`/`apply` additionally return `None`
        // before any driver or registry access when the narrowed Arc Sleep
        // gate says the Electron controller could own the limiter.
        "graphics:get" if graphics_native_available(context.mock_mode, process_is_elevated()) => {
            let (device_id, key) = match graphics_args(channel, args) {
                Ok(parsed) => parsed,
                Err(error) => return Some(Err(error)),
            };
            // IGCL can only own an Intel adapter. A resolved non-Intel row
            // gets a successful state document (with `unavailable`) instead of
            // entering the graphics read path, which would open that adapter
            // only to fail.
            let denied = super::gpu_devices::denied_igcl_row(device_id);
            match graphics_read_or_deny(denied, device_id, key.as_deref(), || {
                super::graphics::get(context.store, device_id, key.as_deref())
            }) {
                Ok(Some(state)) => Some(encode_json(&state)),
                Ok(None) => None,
                Err(error) => Some(Err(error)),
            }
        }
        "graphics:apply" if graphics_native_available(context.mock_mode, process_is_elevated()) => {
            let (device_id, payload, key) = match graphics_apply_args(channel, args) {
                Ok(parsed) => parsed,
                Err(error) => return Some(Err(error)),
            };
            let denied = super::gpu_devices::denied_igcl_row(device_id);
            match graphics_apply_or_deny(denied, device_id, &payload, key.as_deref(), || {
                super::graphics::apply(context.store, device_id, &payload, key.as_deref())
            }) {
                Ok(Some(reply)) => {
                    // Exactly one post-apply read-back push (even when the
                    // apply reported ok:false) - never for a delegated call.
                    super::graphics::emit_state_updated(device_id, &reply);
                    Some(encode_json(&reply))
                }
                Ok(None) => None,
                Err(error) => Some(Err(error)),
            }
        }
        // The native Display read owns only complete candidates whose output
        // list cannot differ through Electron's Windows timing fallback. A
        // pre-reconciliation decline delegates to the broker, which validates
        // the expected key under its own Display lock. Any decline/error after
        // reconciliation starts stays fail-closed. The separate apply arm
        // below routes only isolated, fully verified Display controls.
        "display:get" if graphics_native_available(context.mock_mode, process_is_elevated()) => {
            route_display_get(channel, args, true, |device_id, expected_key| {
                let guard = match super::display_lock::acquire() {
                    Ok(guard) => guard,
                    // Nothing has been read or reconciled yet. Let the broker
                    // retry under the same shared mutex and revalidate key.
                    Err(_) => return Ok(None),
                };
                super::display::get_if_owned_under_lock(&guard, device_id, expected_key)
            })
        }
        // Every control the shipped phases own, composed in Electron's order
        // under one Display transaction: isolated quantization, Retro Scaling,
        // wire-format, VRR, Scaling Mode (including the Custom pair), color and
        // a floating "Apply all". Unknown keys still decline whole to Electron.
        "display:apply" if graphics_native_available(context.mock_mode, process_is_elevated()) => {
            route_display_apply(channel, args, true, |device_id, device_key, display_key, plan| {
                let guard = match super::display_lock::acquire() {
                    Ok(guard) => guard,
                    // No reads or writes have occurred, so broker retry is safe.
                    Err(_) => return Ok(None),
                };
                apply_display_plan_under_lock(
                    &guard, device_id, device_key, display_key, plan, Some(context.store),
                )
            })
        }
        // `arc-sleep-base-cap-get` is the Arc Sleep panel's fast, independent
        // Base FPS Cap read. The native controller owns the limiter in this
        // host; `graphics::base_cap_get` answers from it (RTSS-only when the
        // controller owns RTSS, IGCL-only and device-scoped when it owns IGCL)
        // and runs inside the controller transaction with a forced cheap
        // provider probe for the page-open/base check.
        "arc-sleep-base-cap-get" if graphics_native_available(context.mock_mode, process_is_elevated()) => {
            let (device_id, key) = match graphics_args(channel, args) {
                Ok(parsed) => parsed,
                Err(error) => return Some(Err(error)),
            };
            match super::graphics::base_cap_get(context.store, device_id, key.as_deref()) {
                Ok(Some(state)) => Some(encode_json(&state)),
                Ok(None) => None,
                Err(error) => Some(Err(error)),
            }
        }
        // Unelevated native runs get an explicit error response instead of a
        // fail-closed/delegated channel: the Base Cap needs the elevated host's
        // limiter ownership, so the UI shows the actionable elevation message.
        "arc-sleep-base-cap-get" if !context.mock_mode && !process_is_elevated() => Some((|| {
            let (device_id, key) = graphics_args(channel, args)?;
            let _ = (device_id, key);
            Err(super::arc_sleep_controller::ELEVATION_REQUIRED_MESSAGE.to_owned())
        })()),
        // Live in-memory controller snapshot, refreshed with a cheap forced
        // provider/selection probe for the page open. Mock runs are served by
        // the native mock first; unelevated runs get the explicit
        // elevation-required snapshot below instead of a failed-closed channel.
        "arc-sleep-state-get" if super::arc_sleep_system::controller().is_some() => Some((|| {
            no_payload_exact(channel, args)?;
            let snapshot = match super::arc_sleep_system::controller() {
                Some(controller) => controller.refresh_for_inspection(),
                None => super::arc_sleep_controller::unavailable_snapshot(),
            };
            encode_json(&snapshot)
        })()),
        "arc-sleep-state-get" if !context.mock_mode && !process_is_elevated() => Some((|| {
            no_payload_exact(channel, args)?;
            encode_json(&super::arc_sleep_controller::elevation_required_snapshot())
        })()),
        "vendor-info:get" if !context.mock_mode => Some((|| {
            let items = args_array(channel, args)?;
            if items.len() > 1 { return Err("vendor-info:get takes at most a device id".into()); }
            let rows = super::gpu_devices::list_devices_merged();
            let rows = rows.as_array().cloned().unwrap_or_default();
            let explicit = !items.is_empty();
            let row = if explicit {
                match &items[0] {
                    WireValue::Undefined | WireValue::Null => None,
                    WireValue::Number(number) => number.as_u64().and_then(|id| rows.get(id as usize)).cloned(),
                    _ => None,
                }
            } else {
                let vendor_rows: Vec<&Value> = rows.iter()
                    .filter(|row| matches!(row["gpuVendor"].as_str(), Some("nvidia" | "amd"))).collect();
                (vendor_rows.len() == 1).then(|| vendor_rows[0].clone())
            };
            let nulls = json!({"vramBytes":Value::Null,"computeCores":Value::Null,"computeUnits":Value::Null});
            let Some(row) = row else { return encode_json(&nulls); };
            let vendor = row["gpuVendor"].as_str();
            if !matches!(vendor, Some("nvidia" | "amd")) { return encode_json(&nulls); }
            let info = super::vendor_telemetry::VendorTelemetry::start_for_target(Some(&row), vendor)
                .map(|adapter| adapter.device_info()).unwrap_or_default();
            let compute_units = if vendor == Some("amd") {
                amd_compute_units_of(row["name"].as_str().unwrap_or(""))
            } else { None };
            encode_json(&json!({
                "vramBytes": info.vram_bytes,
                "computeCores": info.compute_cores,
                "computeUnits": compute_units,
            }))
        })()),
        "power-limits:read" if !context.mock_mode => {
            let device_id = match device_id_arg(channel, args) {
                Ok(device_id) => device_id,
                Err(error) => return Some(Err(error)),
            };
            Some(encode_json(&read_power_limits_for_device(device_id)))
        }
        "voltage-offset:read" if !context.mock_mode => {
            let device_id = match device_id_arg(channel, args) {
                Ok(device_id) => device_id,
                Err(error) => return Some(Err(error)),
            };
            let null = Value::Null;
            if super::gpu_devices::denied_igcl_row(device_id).is_some() {
                return Some(encode_json(&null));
            }
            let value = match super::gpu_devices::locate_dll().and_then(|path| current_bdf(&path, device_id)) {
                Some((bus, device, function)) => match super::sysman::SysmanSession::load() {
                    Ok(mut session) => match session.device(super::sysman::Bdf { domain: 0, bus, device, function }) {
                        Some(mut target) => super::sysman_voltage::read_voltage_offset(&mut target),
                        None => json!({"ok": false, "errorCode": "unsupported",
                            "message": "the Sysman legacy GPU frequency voltage-target API is unavailable on this GPU"}),
                    },
                    Err(_) => null,
                },
                None => null,
            };
            Some(encode_json(&value))
        }
        _ => None,
    };
    if reply.is_none() && context.mock_mode {
        return Some(Err(format!("{channel} is not available in mock mode")));
    }
    reply
}

fn optional_object(args: &Value) -> Result<Option<Value>, String> {
    let WireValue::Array(items) = decode(args)? else { return Err("Expected argument array".into()); };
    if items.len() > 1 { return Err("Expected at most one payload object".into()); }
    match items.into_iter().next() {
        None | Some(WireValue::Undefined) | Some(WireValue::Null) => Ok(None),
        Some(WireValue::Object(entries)) => {
            let mut object = Map::new();
            for (key, value) in entries { object.insert(key, value.into_json()?); }
            Ok(Some(Value::Object(object)))
        }
        Some(_) => Err("Expected a payload object".into()),
    }
}

/// Read a single non-negative integer device id from the wire argument array.
/// `JSON.stringify` for an argument value, matching the `assertValidDeviceId`
/// message (`invalid device id: ${JSON.stringify(v)}`).
fn js_stringify(value: Option<&WireValue>) -> String {
    match value {
        None | Some(WireValue::Undefined) => "undefined".into(),
        Some(value) => value
            .clone()
            .into_json()
            .map(|value| value.to_string())
            .unwrap_or_else(|_| "undefined".into()),
    }
}

fn invalid_device_id(value: Option<&WireValue>) -> String {
    format!("invalid device id: {}", js_stringify(value))
}

/// The Graphics channels are native only when this host owns the write (it is
/// elevated) and the mock backend is not in charge. The delegate-before-write
/// contract depends on both.
fn graphics_native_available(mock_mode: bool, elevated: bool) -> bool {
    !mock_mode && elevated
}

fn graphics_device_id(value: Option<&WireValue>) -> Result<u64, String> {
    match value {
        Some(WireValue::Number(number)) => number
            .as_u64()
            .filter(|id| *id <= 9_007_199_254_740_991)
            .ok_or_else(|| invalid_device_id(value)),
        _ => Err(invalid_device_id(value)),
    }
}

/// `graphics:get(deviceId, expectedDeviceKey?)`.
fn graphics_args(channel: &str, args: &Value) -> Result<(u64, Option<String>), String> {
    let items = args_array(channel, args)?;
    if items.len() > 2 {
        return Err(format!("{channel} takes at most a device id and an expected device key"));
    }
    let device_id = graphics_device_id(items.first())?;
    let key = graphics_expected_key(items.get(1))?;
    Ok((device_id, key))
}

/// `display:get(deviceId, expectedDeviceKey?)` argument validation for the
/// staged native read. The optional key keeps Electron compatibility callers
/// valid; native routing will require it before opening an adapter.
fn display_get_args(channel: &str, args: &Value) -> Result<(u64, Option<String>), String> {
    let items = args_array(channel, args)?;
    if items.len() > 2 { return Err(format!("{channel} expects one device id and an optional expected device key")); }
    let device_id = graphics_device_id(items.first())?;
    let expected_device_key = graphics_expected_key(items.get(1))?;
    Ok((device_id, expected_device_key))
}

/// The routing outcome of one native Display IPC call, printed once per call by
/// the `[display]` attribution line. It is a classification only: the routed
/// result is returned independently, so logging can never change the flow.
///
/// `Declined`/`Delegated` mean the route returned `None`, so the broker really
/// does own the call. `Error` means the route returned `Some(Err(..))`: the
/// renderer sees the native error and no broker fallback happens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplayRouteOutcome {
    /// The native path produced the payload.
    Native,
    /// The route returned `None`; the documented broker fallback owns the call.
    Declined(&'static str),
    /// The route returned `None` before any write; Electron retries it.
    Delegated(&'static str),
    /// The route returned `Some(Err(..))`; the broker never sees this call.
    Error(&'static str),
}

impl DisplayRouteOutcome {
    fn label(self) -> String {
        match self {
            Self::Native => "native".into(),
            Self::Declined(reason) => format!("declined:{reason}"),
            Self::Delegated(reason) => format!("delegated:{reason}"),
            Self::Error(code) => format!("error:{code}"),
        }
    }
}

/// Electron's Display control order, used only to keep the one attribution line
/// readable: the request map's own iteration order is not execution order.
const DISPLAY_LOG_CONTROL_ORDER: [&str; 13] = [
    "quantizationRange",
    "wireFormat",
    "scalingMode",
    "displayScalingMethod",
    "scalingMethod",
    "hue",
    "saturation",
    "brightness",
    "contrast",
    "variableRefreshRate",
    "arcSyncRange",
    "globalVrrMode",
    "vrrMode",
];

/// Most control keys the attribution line considers for one request. A wider
/// patch is summarised as `all(16)+N`: the remainder is only counted, never
/// stored or sorted, so a huge renderer-supplied patch stays cheap to log.
const DISPLAY_LOG_MAX_CONTROL_KEYS: usize = 16;

/// The control keys a `display:apply` patch names, for the attribution line.
/// The colour acknowledgement flag and the Custom pair are companions, never
/// controls, and each key is escaped and capped before it is joined.
fn display_control_summary<'a>(keys: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let mut selected: Vec<(usize, Cow<'a, str>)> =
        Vec::with_capacity(DISPLAY_LOG_MAX_CONTROL_KEYS);
    let mut remainder = 0usize;
    for key in keys {
        if key == DISPLAY_COLOR_FLAG || key == "scalingCustom" { continue; }
        if selected.len() == DISPLAY_LOG_MAX_CONTROL_KEYS { remainder += 1; continue; }
        let rank = DISPLAY_LOG_CONTROL_ORDER
            .iter()
            .position(|owned| *owned == key)
            .unwrap_or(usize::MAX);
        selected.push((rank, display_log_text(key)));
    }
    if selected.is_empty() { return None; }
    // Only the capped set is ever sorted.
    selected.sort_by_key(|(rank, _)| *rank);
    let shown = if selected.len() <= 3 {
        selected.iter().map(|(_, key)| key.as_ref()).collect::<Vec<_>>().join("+")
    } else {
        format!("all({})", selected.len())
    };
    Some(if remainder > 0 { format!("{shown}+{remainder}") } else { shown })
}

/// Render one IPC-supplied key for the attribution line. Control characters are
/// escaped (`\n`, `\r`, `\t`, `\u{..}`) so a forged key cannot start a second
/// line, and the cap applies to the escaped text that is actually written.
fn display_log_text(value: &str) -> Cow<'_, str> {
    const MAX_CHARS: usize = 96;
    if !value.chars().any(char::is_control) && value.chars().count() <= MAX_CHARS {
        return Cow::Borrowed(value);
    }
    let mut out = String::with_capacity(MAX_CHARS);
    let mut written = 0usize;
    for ch in value.chars() {
        let mut piece = String::new();
        match ch {
            '\n' => piece.push_str("\\n"),
            '\r' => piece.push_str("\\r"),
            '\t' => piece.push_str("\\t"),
            ch if ch.is_control() => piece.push_str(&format!("\\u{{{:x}}}", ch as u32)),
            ch => piece.push(ch),
        }
        let piece_chars = piece.chars().count();
        // An escape sequence is never split; the cap is on the written text.
        if written + piece_chars > MAX_CHARS { break; }
        out.push_str(&piece);
        written += piece_chars;
    }
    Cow::Owned(out)
}

fn display_log_key(value: &str) -> String {
    display_log_text(value).into_owned()
}

/// Bounded, log-only view of one Display call. The classifier fills it from the
/// values it already parsed, so logging needs no second `decode`, no second
/// traversal of the request and no unbounded allocation. Every string in it is
/// escaped, capped, and at most 16 control keys are ever considered.
#[derive(Default)]
struct DisplayLogSummary {
    device: Option<String>,
    device_key: Option<String>,
    display_key: Option<String>,
    controls: Option<String>,
}

/// Write the one attribution line without ever panicking: a failed stderr write
/// (detached console, closed pipe) must not change a Display call.
fn display_log_write(line: std::fmt::Arguments<'_>) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{line}");
}

/// The exact `display:get` line. Split from the writer so a test can prove one
/// call still produces one line. `display:get` carries no display key, so that
/// field is `n/a`.
fn display_get_line(summary: &DisplayLogSummary, outcome: DisplayRouteOutcome) -> String {
    let device = summary.device.as_deref().unwrap_or("-");
    let device_key = summary.device_key.as_deref().unwrap_or("-");
    format!(
        "[display] get device={device} deviceKey={device_key} displayKey=n/a outcome={}",
        outcome.label(),
    )
}

/// The exact `display:apply` line: requested control keys and the outcome, never
/// a payload dump.
fn display_apply_line(summary: &DisplayLogSummary, outcome: DisplayRouteOutcome) -> String {
    let device = summary.device.as_deref().unwrap_or("-");
    let device_key = summary.device_key.as_deref().unwrap_or("-");
    let display_key = summary.display_key.as_deref().unwrap_or("-");
    let controls = summary.controls.as_deref().unwrap_or("-");
    format!(
        "[display] apply device={device} deviceKey={device_key} displayKey={display_key} controls={controls} outcome={}",
        outcome.label(),
    )
}

fn log_display_get(summary: &DisplayLogSummary, outcome: DisplayRouteOutcome) {
    display_log_write(format_args!("{}", display_get_line(summary, outcome)));
}

fn log_display_apply(summary: &DisplayLogSummary, outcome: DisplayRouteOutcome) {
    display_log_write(format_args!("{}", display_apply_line(summary, outcome)));
}

/// Keep mock/unelevated calls on Electron. An eligible native host requires a
/// stable physical adapter key. `None` is reserved for a decline before native
/// reconciliation, so the broker can revalidate the expected key under its
/// own Display lock after the native guard is released. Errors from or after
/// reconciliation fail closed.
fn route_display_get(
    channel: &str,
    args: &Value,
    native_available: bool,
    native_get: impl FnOnce(u64, &str) -> Result<Option<Value>, String>,
) -> Option<Result<Value, String>> {
    let (outcome, summary, routed) =
        classify_display_get(channel, args, native_available, native_get);
    log_display_get(&summary, outcome);
    routed
}

/// The routing decisions of `display:get`, split out so the attribution line
/// can classify every exit without duplicating them. The log summary is filled
/// here, once, from the values this parse already produced.
fn classify_display_get(
    channel: &str,
    args: &Value,
    native_available: bool,
    native_get: impl FnOnce(u64, &str) -> Result<Option<Value>, String>,
) -> (DisplayRouteOutcome, DisplayLogSummary, Option<Result<Value, String>>) {
    let mut summary = DisplayLogSummary::default();
    if !native_available { return (DisplayRouteOutcome::Declined("host"), summary, None); }
    let (device_id, expected_key) = match display_get_args(channel, args) {
        Ok(parsed) => parsed,
        // Argument parsing answered with an error; the broker never receives it.
        Err(error) => return (DisplayRouteOutcome::Error("shape"), summary, Some(Err(error))),
    };
    summary.device = Some(device_id.to_string());
    summary.device_key = expected_key.as_deref().map(display_log_key);
    let Some(expected_key) = expected_key else {
        // Also an error answer: no fallback, so it must not read as a decline.
        return (
            DisplayRouteOutcome::Error("identity"),
            summary,
            Some(Err("The selected graphics adapter identity is unavailable; refresh Display and try again.".into())),
        );
    };
    match native_get(device_id, &expected_key) {
        Ok(Some(payload)) => {
            // The returned value stays exactly `Some(encode_json(&payload))`;
            // only the label distinguishes an encode failure.
            let routed = encode_json(&payload);
            let outcome = if routed.is_ok() {
                DisplayRouteOutcome::Native
            } else {
                DisplayRouteOutcome::Error("encode")
            };
            (outcome, summary, Some(routed))
        }
        // A pre-write ownership/preflight decline releases the native guard;
        // the broker revalidates the same key under its own Display lock.
        Ok(None) => (DisplayRouteOutcome::Declined("ownership"), summary, None),
        Err(error) => (DisplayRouteOutcome::Error("fail-closed"), summary, Some(Err(error))),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum NativeDisplayApplyField {
    QuantizationRange(i32),
    RetroScaling(super::display_retro_scaling_apply::RetroScalingWrite),
    /// The UI's coupled Retro entry request is one adapter-level write. Raw
    /// identity selects this branch but is never set; Electron adds identity
    /// and alias response mirrors only when the optional legacy alias is sent.
    RetroScalingEntry {
        write: super::display_retro_scaling_apply::RetroScalingWrite,
        has_method_alias: bool,
    },
    WireFormat(super::display_wire_format_apply::WireFormatPair),
    GlobalVrrMode(&'static str),
    ArcSyncProfile(super::display_arc_sync_apply::ArcSyncProfile),
    /// The custom Arc Sync refresh window (`arcSyncRange`), or its `null`
    /// restore. The frame-time bounds are never part of the request: the
    /// transaction reads the driver's own values immediately before its SET.
    ArcSyncRange(super::display_arc_sync_apply::ArcSyncRangeRequest),
    VariableRefreshRate(bool),
    ScalingMode(super::display_scaling_apply::DisplayScalingPatch),
    Color(super::display_color_apply::DisplayColorPatch),
}

impl NativeDisplayApplyField {
    /// Every `perControl` key this one field answers for. The colour
    /// acknowledgement is a flag, never a control; the entry step and Scaling
    /// Mode transaction each own their response mirrors.
    fn control_keys(self) -> Vec<&'static str> {
        match self {
            Self::QuantizationRange(_) => vec!["quantizationRange"],
            Self::RetroScaling(_) => vec!["scalingMethod"],
            Self::RetroScalingEntry { has_method_alias, .. } => {
                let mut keys = vec!["scalingMethod"];
                if has_method_alias {
                    keys.push("displayScalingMethod");
                    keys.push("scalingMode");
                }
                keys
            }
            Self::WireFormat(_) => vec!["wireFormat"],
            Self::GlobalVrrMode(_) => vec!["globalVrrMode"],
            Self::ArcSyncProfile(_) => vec!["vrrMode"],
            Self::ArcSyncRange(_) => vec!["arcSyncRange"],
            Self::VariableRefreshRate(_) => vec!["variableRefreshRate"],
            Self::ScalingMode(patch) => {
                let mut keys = vec!["scalingMode"];
                if patch.has_method_alias { keys.push("displayScalingMethod"); }
                if patch.retro_disable.is_some() { keys.push("scalingMethod"); }
                keys
            }
            Self::Color(patch) => patch.requested_keys().map(|key| key.name()).collect(),
        }
    }
}

/// The ordered keyed sequence one routed `display:apply` request executes:
/// Electron's control order (`igcl-backend.js:4613-5120`) with
/// `displayScalingMethod` riding on the Scaling Mode transaction it mirrors.
/// One step is the shipped single-control request; several are a floating
/// "Apply all".
#[derive(Clone, Debug, PartialEq)]
struct NativeDisplayApplyPlan {
    steps: Vec<NativeDisplayApplyField>,
}

impl NativeDisplayApplyPlan {
    fn steps(&self) -> &[NativeDisplayApplyField] { &self.steps }

    /// A copy of the keyed sequence, for assertions that must not borrow.
    #[cfg(test)]
    fn fields(&self) -> Vec<NativeDisplayApplyField> { self.steps.clone() }

    fn len(&self) -> usize { self.steps.len() }

    /// One entry per requested control key, in execution order, with the
    /// acknowledgement flag and the pre-SET companions excluded - exactly the
    /// keys `perControl` must answer for.
    #[cfg(test)]
    fn control_keys(&self) -> Vec<&'static str> {
        let mut keys = Vec::new();
        for step in &self.steps {
            for key in step.control_keys() {
                if !keys.contains(&key) { keys.push(key); }
            }
        }
        keys
    }
}

/// One routed control's verdict inside the plan.
#[derive(Debug)]
enum DisplayStepOutcome {
    /// The transaction owns this control's verdict. `ok` already folds every
    /// group/setter result the control has.
    Applied { ok: bool, per_control: Map<String, Value> },
    /// The control applied and its own transaction also handled the coupled
    /// Retro exit: it disabled the adapter surface and then put the previous
    /// state back. `restored` is that restore's verified outcome (`false` when
    /// the driver state is unknown, never a claim of success).
    ///
    /// The transaction owns `scalingMethod` from here on, so the later
    /// standalone Retro step must not write: after a verified restore a second
    /// disable would undo a failure, and after an unverified restore it would
    /// write on a state we cannot prove. Only a composed request can reach this
    /// verdict, because a single-control Scaling Mode request has no standalone
    /// Retro step to suppress.
    AppliedWithRetroRestore {
        ok: bool,
        per_control: Map<String, Value>,
        restored: bool,
    },
    /// The transaction stopped before its first SET. Delegating is only safe
    /// while no sibling has mutated anything.
    Declined,
}

struct DisplayPlanRun {
    ok: bool,
    per_control: Map<String, Value>,
}

/// Run the composer's keyed sequence under the caller's single Display
/// transaction.
///
/// A control failure is recorded and the remaining controls still run in order:
/// Electron does not roll a sibling back. A pre-SET decline is only delegable
/// before the first applied control; after it the request stays native-owned,
/// because retrying on the broker could run the same driver writes twice.
///
/// A Scaling Mode transaction that already handled the coupled Retro exit also
/// owns `scalingMethod`: the later standalone Retro step is skipped entirely, so
/// a failed apply can never re-disable the state its own restore just put back.
/// A skipped write is not a control failure - the coupled record already carries
/// the verdict, and the top-level `ok` is untouched by the skip.
fn run_display_plan(
    plan: &NativeDisplayApplyPlan,
    mut apply: impl FnMut(&NativeDisplayApplyField) -> DisplayStepOutcome,
) -> Option<DisplayPlanRun> {
    let mut run = DisplayPlanRun { ok: true, per_control: Map::new() };
    let mut mutated = false;
    let mut retro_owned = false;
    for step in plan.steps() {
        if retro_owned && matches!(step, NativeDisplayApplyField::RetroScaling(_)) {
            // Suppressed, never attempted: no SET and no verdict of its own.
            continue;
        }
        match apply(step) {
            DisplayStepOutcome::Applied { ok, per_control } => {
                // Any applied control may have reached a setter, so from here
                // the request can never fall back to Electron.
                mutated = true;
                run.ok &= ok;
                for (key, value) in per_control {
                    // The first control to answer for a key owns the entry: the
                    // coupled Retro record outranks the later standalone
                    // confirmation of the same control.
                    run.per_control.entry(key).or_insert(value);
                }
            }
            DisplayStepOutcome::AppliedWithRetroRestore { ok, per_control, restored } => {
                mutated = true;
                retro_owned = true;
                run.ok &= ok;
                for (key, value) in per_control {
                    run.per_control.entry(key).or_insert(value);
                }
                if !restored {
                    // The restore did not verify: the adapter's Retro tuple is
                    // unknown, so say that instead of inheriting the coupled
                    // "was restored" record.
                    if let Some(Value::Object(entry)) = run.per_control.get_mut("scalingMethod") {
                        entry.insert("message".into(), json!(RETRO_SCALING_UNVERIFIED_MESSAGE));
                    }
                }
            }
            DisplayStepOutcome::Declined if !mutated => return None,
            DisplayStepOutcome::Declined => {
                run.ok = false;
                for key in step.control_keys() {
                    run.per_control.entry(key.to_owned()).or_insert(json!({
                        "ok": false,
                        "errorCode": "io-failed",
                        "message": DISPLAY_CONTROL_NOT_ATTEMPTED_MESSAGE,
                    }));
                }
            }
        }
    }
    Some(run)
}

/// One apply envelope. `displayState` comes from a fresh read taken under the
/// same guard after the plan ran: a state that read cannot prove is an error,
/// never a fabricated or stale `displayState`. Absent optionals are omitted,
/// never `null`.
fn display_apply_envelope(
    run: DisplayPlanRun,
    read_state: impl FnOnce() -> Result<Option<Value>, String>,
) -> Result<Value, String> {
    let display_state = read_state()?
        .ok_or_else(|| super::display::DISPLAY_READ_UNPROVEN_ERROR.to_owned())?;
    Ok(json!({
        "ok": run.ok,
        "perControl": Value::Object(run.per_control),
        "displayState": display_state,
    }))
}

/// Shape gate for native Scaling Mode. Only the renderer's verified shapes
/// pass: the raw flag, the GPU method alias, the Custom pair (`scalingCustom`
/// only alongside `scalingMode: 'custom'`) and the coupled Retro-disable
/// companion. Retro entry is parsed separately because its raw identity value
/// identifies the Retro branch, not an ordinary scaling write. It is handed the
/// request's four scaling keys only; owning the
/// rest of the patch (a foreign key declines the whole request) is the plan
/// allowlist's job, and every decline happens before any write so Electron
/// keeps its exact multi-write and alias semantics.
fn display_scaling_patch(
    patch: &Map<String, Value>,
) -> Option<super::display_scaling_apply::DisplayScalingPatch> {
    const OWNED: [&str; 4] = ["scalingMode", "displayScalingMethod", "scalingMethod", "scalingCustom"];
    if patch.keys().any(|key| !OWNED.contains(&key.as_str())) { return None; }
    let scaling_type = super::display_scaling_apply::scaling_type_from_name(
        patch.get("scalingMode")?.as_str()?,
    )?;
    let has_method_alias = match patch.get("displayScalingMethod") {
        None => false,
        Some(value) => {
            let alias = value.as_str()?;
            if !super::display_scaling_apply::scaling_alias_matches(scaling_type, alias) { return None; }
            true
        }
    };
    let retro_disable = match patch.get("scalingMethod") {
        None => None,
        Some(value) => {
            let method = value.as_object()?;
            // Only the disable companion is coupled here. Retro entry is
            // parsed as its own adapter-level step in `display_apply_plan`.
            if method.len() != 2 || method.get("enabled")?.as_bool()? { return None; }
            Some(match method.get("method")?.as_str()? {
                "integer" => super::display_retro_scaling_apply::RetroScalingMethod::Integer,
                "nearest-neighbour" => super::display_retro_scaling_apply::RetroScalingMethod::NearestNeighbour,
                _ => return None,
            })
        }
    };
    // Custom coordinates travel only with `scalingMode: 'custom'`; the renderer
    // always sends the pair with that raw flag (`graphics.ts:2282`, `:2308`).
    // A pairless Custom request stays broker-owned because Electron derives the
    // retained pair itself (`igcl-display-scaling.js:113-119`).
    let custom = match patch.get("scalingCustom") {
        None if scaling_type == 16 => return None,
        None => None,
        Some(value) => {
            if scaling_type != 16 { return None; }
            let object = value.as_object()?;
            // Only Electron's own pair keys are accepted; a foreign key is a
            // shape `ipc-core.js:428-435` refuses itself.
            if object.len() < 2
                || object.keys().any(|key| !matches!(key.as_str(), "x" | "y" | "hardwareModeSet"))
            {
                return None;
            }
            let x = object.get("x")?.as_u64()?;
            let y = object.get("y")?.as_u64()?;
            if x > 100 || y > 100 { return None; }
            // The flag stays type-checked (`igcl-display-scaling.js:104`). The
            // native write couples hardware-mode to type 16, so an explicit
            // `false` is a shape this transaction cannot represent and stays
            // Electron-owned.
            match object.get("hardwareModeSet") {
                None | Some(Value::Bool(true)) => {}
                Some(_) => return None,
            }
            Some((x as u32, y as u32))
        }
    };
    Some(super::display_scaling_apply::DisplayScalingPatch {
        scaling_type,
        custom,
        has_method_alias,
        retro_disable,
    })
}

/// Parse Electron's Retro-entry pair as one adapter-level operation. The raw
/// `identity` selector is not sent to `ctlSetCurrentScaling` when Retro is
/// being entered; Electron uses it to identify this branch and mirrors it only with the legacy alias.
fn display_retro_entry_patch(
    patch: &Map<String, Value>,
) -> Option<(super::display_retro_scaling_apply::RetroScalingWrite, bool)> {
    if patch.keys().any(|key| !matches!(key.as_str(),
        "scalingMode" | "displayScalingMethod" | "scalingMethod"))
        || patch.get("scalingMode")?.as_str()? != "identity"
    {
        return None;
    }
    let write = retro_scaling_write(patch.get("scalingMethod")?)?;
    if !write.enabled { return None; }
    let has_method_alias = match patch.get("displayScalingMethod") {
        None => false,
        Some(value) => {
            let alias = value.as_str()?;
            let expected = match write.method {
                super::display_retro_scaling_apply::RetroScalingMethod::Integer => "integer",
                super::display_retro_scaling_apply::RetroScalingMethod::NearestNeighbour => "nearest-neighbour",
            };
            if alias != expected { return None; }
            true
        }
    };
    Some((write, has_method_alias))
}

const DISPLAY_COLOR_FLAG: &str = "replaceExistingColorSettings";

/// The four patch keys the Scaling Mode transaction owns: the raw selector, the
/// IGS method alias, the Retro exit companion and the Custom pair.
const DISPLAY_SCALING_PATCH_KEYS: [&str; 4] =
    ["scalingMode", "displayScalingMethod", "scalingMethod", "scalingCustom"];

/// Shape gate for one `quantizationRange` value.
fn quantization_range_value(value: &Value) -> Option<i32> {
    match value.as_str()? {
        "default" => Some(0),
        "limited" => Some(1),
        "full" => Some(2),
        _ => None,
    }
}

/// Shape gate for one `wireFormat` pair.
fn wire_format_pair(value: &Value) -> Option<super::display_wire_format_apply::WireFormatPair> {
    let wire = value.as_object()?;
    if wire.len() != 2 { return None; }
    let color_model = match wire.get("model")?.as_str()? {
        "RGB" => 0,
        "YCbCr420" => 1,
        "YCbCr422" => 2,
        "YCbCr444" => 3,
        _ => return None,
    };
    let color_depth = match wire.get("depth")?.as_u64()? {
        6 => 1,
        8 => 2,
        10 => 4,
        12 => 8,
        _ => return None,
    };
    Some(super::display_wire_format_apply::WireFormatPair { color_model, color_depth })
}

/// Shape gate for one adapter-wide `globalVrrMode` value.
fn global_vrr_mode(value: &Value) -> Option<&'static str> {
    match value.as_str()? {
        "fullscreen" => Some("fullscreen"),
        "fullscreen-windowed" => Some("fullscreen-windowed"),
        "disabled" => Some("disabled"),
        _ => None,
    }
}

/// Shape gate for one adapter-level `scalingMethod` write. The entry pair is
/// handled separately by `display_retro_entry_patch`; this parser also accepts
/// standalone enable/disable writes and the coupled Scaling Mode disable.
fn retro_scaling_write(
    value: &Value,
) -> Option<super::display_retro_scaling_apply::RetroScalingWrite> {
    let method = value.as_object()?;
    if method.len() != 2 { return None; }
    let enabled = method.get("enabled")?.as_bool()?;
    let method = match method.get("method")?.as_str()? {
        "integer" => super::display_retro_scaling_apply::RetroScalingMethod::Integer,
        "nearest-neighbour" => super::display_retro_scaling_apply::RetroScalingMethod::NearestNeighbour,
        _ => return None,
    };
    Some(super::display_retro_scaling_apply::RetroScalingWrite { enabled, method })
}

/// SD-5 allowlist: build the ordered keyed sequence for one `display:apply`
/// patch, or decline the whole request.
///
/// Every control key this build owns appears here in Electron's execution
/// order (`igcl-backend.js:4613-5120`): quantization, wire format, Scaling Mode
/// (with its method mirror and Retro exit companion), the Retro write, the two
/// colour groups, Variable Refresh Rate, the Arc Sync custom refresh window and
/// the global VRR mode. A key outside that set - including `scalingCustom`
/// without `scalingMode: 'custom'`, a pairless Custom request, an
/// acknowledgement-only flag and any unknown key - returns `None`, so an owned
/// subset is never applied on its own.
fn display_apply_plan(patch: &Map<String, Value>) -> Option<NativeDisplayApplyPlan> {
    // The acknowledgement flag and the Custom pair are companions, not
    // controls: they never count toward a request's control keys.
    let controls = patch.keys()
        .filter(|key| key.as_str() != DISPLAY_COLOR_FLAG && key.as_str() != "scalingCustom")
        .count();
    if controls == 0 { return None; }
    for key in patch.keys() {
        let owned = DISPLAY_SCALING_PATCH_KEYS.contains(&key.as_str())
            || matches!(key.as_str(),
                "quantizationRange" | "wireFormat" | "variableRefreshRate" | "arcSyncRange"
                    | "globalVrrMode" | "vrrMode" | "hue" | "saturation" | "brightness" | "contrast")
            || key == DISPLAY_COLOR_FLAG;
        if !owned { return None; }
    }
    // The acknowledgement is only meaningful beside a colour control; alone it
    // stays broker-owned rather than becoming an empty native apply.
    if patch.contains_key(DISPLAY_COLOR_FLAG) && !names_a_display_color_control(patch) {
        return None;
    }
    let single_control = controls == 1;
    // A composed request is a floating "Apply all": it names a control outside
    // the Scaling Mode group, so each control answers for its own `perControl`
    // entry. A request made only of the Scaling Mode group keeps the shipped
    // single-control envelope, where the Retro exit is a companion of that one
    // transaction and never a second step.
    let composed = patch.keys().any(|key| {
        !DISPLAY_SCALING_PATCH_KEYS.contains(&key.as_str()) && key != DISPLAY_COLOR_FLAG
    });
    let mut steps = Vec::new();
    let mut retro_entry = false;

    // 1. quantizationRange
    if let Some(value) = patch.get("quantizationRange") {
        steps.push(NativeDisplayApplyField::QuantizationRange(quantization_range_value(value)?));
    }
    // 2. wireFormat
    if let Some(value) = patch.get("wireFormat") {
        steps.push(NativeDisplayApplyField::WireFormat(wire_format_pair(value)?));
    }
    // 3. scalingMode, with its `displayScalingMethod` mirror and the coupled
    // Retro exit companion validated by the shipped P2/P4 shape gate. The UI's
    // Retro-entry pair occupies this order slot but has no raw scaling SET.
    let names_scaling_patch = patch.contains_key("scalingMode")
        || patch.contains_key("displayScalingMethod")
        || patch.contains_key("scalingCustom");
    if names_scaling_patch {
        let subset: Map<String, Value> = patch.iter()
            .filter(|(key, _)| DISPLAY_SCALING_PATCH_KEYS.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        if let Some((write, has_method_alias)) = display_retro_entry_patch(&subset) {
            retro_entry = true;
            steps.push(NativeDisplayApplyField::RetroScalingEntry { write, has_method_alias });
        } else {
            steps.push(NativeDisplayApplyField::ScalingMode(display_scaling_patch(&subset)?));
        }
    }
    // 4. the adapter-level Retro write of a composed request. The disable pair is
    // also the companion consumed by step 3, so a composed "Apply all" carries it
    // twice by design: the coupled exit runs inside the Scaling Mode transaction
    // first, and this step then observes an already-disabled surface and writes
    // nothing. A request made only of the Scaling Mode group keeps the companion
    // inside that one transaction, exactly as shipped. Retro entry is already
    // represented by its coupled step above; a standalone enable paired with
    // another control remains broker-owned.
    if let Some(value) = patch.get("scalingMethod") {
        let write = retro_scaling_write(value)?;
        if write.enabled && !single_control && !retro_entry { return None; }
        if !retro_entry && (composed || !names_scaling_patch) {
            steps.push(NativeDisplayApplyField::RetroScaling(write));
        }
    }
    // 5. the colour groups, one transaction in Electron's hueSaturation then
    // brightnessContrast order.
    if names_a_display_color_control(patch) {
        let subset: Map<String, Value> = patch.iter()
            .filter(|(key, _)| key.as_str() == DISPLAY_COLOR_FLAG
                || super::display_color_apply::DisplayColorKey::from_name(key).is_some())
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        steps.push(NativeDisplayApplyField::Color(display_color_patch(&subset)?));
    }
    // 6. variableRefreshRate
    if let Some(value) = patch.get("variableRefreshRate") {
        steps.push(NativeDisplayApplyField::VariableRefreshRate(value.as_bool()?));
    }
    // 7. the Arc Sync custom refresh window (`arcSyncRange`). `null` is the
    // defined restore, so a request without bounds of its own still routes; the
    // staged gate proves the row is writable and has an admitted window before
    // this step runs.
    if let Some(value) = patch.get("arcSyncRange") {
        steps.push(NativeDisplayApplyField::ArcSyncRange(
            super::display_arc_sync_apply::arc_sync_range_request(value)?,
        ));
    }
    // 8. globalVrrMode
    if let Some(value) = patch.get("globalVrrMode") {
        steps.push(NativeDisplayApplyField::GlobalVrrMode(global_vrr_mode(value)?));
    }
    // The legacy Arc Sync profile write is not part of the composed order, so it
    // stays a single-control request.
    if let Some(value) = patch.get("vrrMode") {
        if !single_control { return None; }
        steps.push(NativeDisplayApplyField::ArcSyncProfile(
            super::display_arc_sync_apply::ArcSyncProfile::from_name(value.as_str()?)?,
        ));
    }
    (!steps.is_empty()).then(|| NativeDisplayApplyPlan { steps })
}

/// Shape gate for native Display color. Only a patch made of 1..4 color
/// controls plus the optional `replaceExistingColorSettings` acknowledgement
/// passes. The acknowledgement is a flag, never a control: it produces no
/// `perControl` entry and never counts as a control key, so a flag-only patch
/// declines to Electron. It is handed the request's colour keys (and the flag)
/// only; a mistyped value or a foreign key still declines the whole request
/// before any write because the plan allowlist runs first.
fn display_color_patch(
    patch: &Map<String, Value>,
) -> Option<super::display_color_apply::DisplayColorPatch> {
    let mut requested = super::display_color_apply::DisplayColorPatch::default();
    let mut controls = 0;
    for (name, value) in patch {
        if name == DISPLAY_COLOR_FLAG {
            requested.replace_existing = value.as_bool()?;
            continue;
        }
        let key = super::display_color_apply::DisplayColorKey::from_name(name)?;
        requested.set(key, value.as_f64()?);
        controls += 1;
    }
    (controls > 0).then_some(requested)
}

/// True when the patch names at least one color control. The color branch must
/// be chosen before the single-control fallbacks so a color patch is either
/// served whole or declined whole.
fn names_a_display_color_control(patch: &Map<String, Value>) -> bool {
    patch.keys().any(|name| super::display_color_apply::DisplayColorKey::from_name(name).is_some())
}

/// Route every request the shipped phases own, composed in Electron's order:
/// quantization, wire format, Scaling Mode (with its method mirror and Retro
/// exit companion), the Retro write, the colour groups, Variable Refresh Rate,
/// the Arc Sync custom refresh window and the global VRR mode - plus the
/// single-control Arc Sync profile write.
/// A patch naming any control this build does not own declines whole before any
/// write; the owned subset is never applied alone.
fn route_display_apply(
    channel: &str,
    args: &Value,
    native_available: bool,
    native_apply: impl FnOnce(
        u64,
        &str,
        &str,
        NativeDisplayApplyPlan,
    ) -> Result<Option<Value>, String>,
) -> Option<Result<Value, String>> {
    let (outcome, summary, routed) =
        classify_display_apply(channel, args, native_available, native_apply);
    log_display_apply(&summary, outcome);
    routed
}

/// The routing decisions of `display:apply`, split out so the attribution line
/// can classify every exit without duplicating them. The log summary is filled
/// here, once, from the values this parse already produced. `delegated` always
/// means "no control ran", because every decline below happens before the first
/// SET; `error:fail-closed` and `error:encode` are the outcomes the broker must
/// not retry.
fn classify_display_apply(
    channel: &str,
    args: &Value,
    native_available: bool,
    native_apply: impl FnOnce(
        u64,
        &str,
        &str,
        NativeDisplayApplyPlan,
    ) -> Result<Option<Value>, String>,
) -> (DisplayRouteOutcome, DisplayLogSummary, Option<Result<Value, String>>) {
    let mut summary = DisplayLogSummary::default();
    if !native_available { return (DisplayRouteOutcome::Delegated("host"), summary, None); }
    let Ok(items) = args_array(channel, args) else { return (DisplayRouteOutcome::Delegated("shape"), summary, None); };
    summary.device = Some(match items.first() {
        Some(WireValue::Number(number)) => number.to_string(),
        Some(_) => "?".into(),
        None => "-".into(),
    });
    if items.len() != 2 { return (DisplayRouteOutcome::Delegated("shape"), summary, None); }
    let Ok(device_id) = graphics_device_id(items.first()) else { return (DisplayRouteOutcome::Delegated("shape"), summary, None); };
    let Ok(request) = items[1].clone().into_json() else { return (DisplayRouteOutcome::Delegated("shape"), summary, None); };
    let Some(object) = request.as_object() else { return (DisplayRouteOutcome::Delegated("shape"), summary, None); };
    if object.len() != 3 { return (DisplayRouteOutcome::Delegated("shape"), summary, None); }
    summary.device_key = object.get("deviceKey").and_then(Value::as_str).map(display_log_key);
    summary.display_key = object.get("displayKey").and_then(Value::as_str).map(display_log_key);
    let Some(device_key) = object.get("deviceKey").and_then(Value::as_str) else { return (DisplayRouteOutcome::Delegated("identity"), summary, None); };
    let Some(display_key) = object.get("displayKey").and_then(Value::as_str) else { return (DisplayRouteOutcome::Delegated("identity"), summary, None); };
    // The current native reader emits canonical PCI/BDF keys. PNP aliases,
    // malformed namespaces and other compatibility keys remain broker-owned.
    if !device_key.starts_with("pci:")
        || device_key.trim().is_empty()
        || !super::display_apply::display_key_belongs_to_device(device_key, display_key)
    {
        return (DisplayRouteOutcome::Delegated("identity"), summary, None);
    }
    let Some(patch) = object.get("patch").and_then(Value::as_object) else { return (DisplayRouteOutcome::Delegated("shape"), summary, None); };
    // The only walk of the patch: at most 16 keys are kept, the rest counted.
    summary.controls = display_control_summary(patch.keys().map(String::as_str));
    let Some(plan) = display_apply_plan(patch) else { return (DisplayRouteOutcome::Delegated("shape"), summary, None); };
    match native_apply(device_id, device_key, display_key, plan) {
        Ok(Some(payload)) => {
            // The returned value stays exactly `Some(encode_json(&payload))`;
            // only the label distinguishes an encode failure.
            let routed = encode_json(&payload);
            let outcome = if routed.is_ok() {
                DisplayRouteOutcome::Native
            } else {
                DisplayRouteOutcome::Error("encode")
            };
            (outcome, summary, Some(routed))
        }
        // A pre-write decline: staging, the support gate, target proof or the
        // transaction's first step all decline before any SET, so the broker
        // can safely own the request.
        Ok(None) => (DisplayRouteOutcome::Delegated("ownership"), summary, None),
        Err(error) => (DisplayRouteOutcome::Error("fail-closed"), summary, Some(Err(error))),
    }
}

/// The one staged read a native apply is allowed to act on: ownership-eligible,
/// no pending scaling invalidation, the same adapter key, and exactly one
/// active, identity-verified output for the requested display key.
fn staged_display_row<'a>(
    staged: &'a super::display::StagedDisplayRead,
    device_key: &str,
    display_key: &str,
) -> Option<&'a Value> {
    if !staged.native_ownership_eligible || !staged.scaling_invalidations.is_empty()
        || staged.payload["deviceKey"].as_str() != Some(device_key)
    {
        return None;
    }
    let displays = staged.payload["displays"].as_array()?;
    let matches: Vec<_> = displays.iter().filter(|display| {
        display["displayKey"].as_str() == Some(display_key)
            && display["identityVerified"].as_bool() == Some(true)
            && display["flags"]["active"].as_bool() == Some(true)
    }).collect();
    let [display] = matches.as_slice() else { return None; };
    Some(display)
}

/// The pre-write support proof for one routed control, decided against the same
/// staged projection for every control in the request.
fn staged_field_supported(display: &Value, field: &NativeDisplayApplyField) -> bool {
    let supported = match field {
        NativeDisplayApplyField::QuantizationRange(value) => {
            let name = match value { 0 => "default", 1 => "limited", 2 => "full", _ => return false };
            display["supportedOptions"]["quantizationRanges"].as_array()
                .is_some_and(|options| options.iter().any(|option| option.as_str() == Some(name)))
        }
        NativeDisplayApplyField::RetroScaling(requested)
        | NativeDisplayApplyField::RetroScalingEntry { write: requested, .. } => {
            let name = match requested.method {
                super::display_retro_scaling_apply::RetroScalingMethod::Integer => "integer",
                super::display_retro_scaling_apply::RetroScalingMethod::NearestNeighbour => "nearest-neighbour",
            };
            display["scalingMethod"]["controllable"].as_bool() == Some(true)
                && display["supportedOptions"]["scalingMethods"].as_array()
                    .is_some_and(|options| options.iter().any(|option| option.as_str() == Some(name)))
        }
        NativeDisplayApplyField::WireFormat(requested) => {
            let model = match requested.color_model {
                0 => "RGB",
                1 => "YCbCr420",
                2 => "YCbCr422",
                3 => "YCbCr444",
                _ => return false,
            };
            let depth = match requested.color_depth {
                1 => 6,
                2 => 8,
                4 => 10,
                8 => 12,
                _ => return false,
            };
            display["supportedOptions"]["wireFormats"].as_array()
                .is_some_and(|options| options.iter().any(|option| option.as_str() == Some(model)))
                && display["supportedOptions"]["bpcDepths"].as_array()
                    .is_some_and(|options| options.iter().any(|option| option.as_u64() == Some(depth)))
        }
        NativeDisplayApplyField::GlobalVrrMode(requested) => {
            display["globalVrrMode"]["controllable"].as_bool() == Some(true)
                && display["supportedOptions"]["globalVrrModes"].as_array()
                    .is_some_and(|options| options.iter().any(|option| option.as_str() == Some(requested)))
        }
        NativeDisplayApplyField::ArcSyncProfile(requested) => {
            display["vrrMode"]["controllable"].as_bool() == Some(true)
                && display["supportedOptions"]["vrrModes"].as_array()
                    .is_some_and(|options| options.iter().any(|option| option.as_str() == Some(requested.name())))
        }
        // The range control's advertised write contract is exactly the two
        // renderer conditions (`graphics.ts` `isDisplayControlSupported`):
        // `arcSync.writable` (which already folds `supported` and the setter,
        // `display.rs:1137`) and an admitted `rangeBounds` window. `null`
        // restore requests have no bounds of their own and are admitted on the
        // same row proof.
        NativeDisplayApplyField::ArcSyncRange(_) => {
            let arc_sync = &display["arcSync"];
            arc_sync["writable"].as_bool() == Some(true)
                && arc_sync["rangeBounds"].as_object().is_some_and(|bounds| {
                    let min_hz = bounds.get("minHz").and_then(Value::as_f64);
                    let max_hz = bounds.get("maxHz").and_then(Value::as_f64);
                    matches!((min_hz, max_hz), (Some(min_hz), Some(max_hz))
                        if min_hz.is_finite() && max_hz.is_finite() && max_hz > min_hz)
                })
        }
        NativeDisplayApplyField::VariableRefreshRate(_) => {
            display["variableRefreshRate"]["controllable"].as_bool() == Some(true)
                && display["arcSync"]["supported"].as_bool() == Some(true)
                && display["arcSync"]["profile"].as_str()
                    .and_then(super::display_arc_sync_apply::ArcSyncProfile::from_name).is_some()
        }
        NativeDisplayApplyField::ScalingMode(requested) => {
            let Some(name) = super::display_scaling_apply::scaling_name(requested.scaling_type) else {
                return false;
            };
            // A Custom selection has no agreed pair without `scalingCustom`.
            if requested.scaling_type == 16 && requested.custom.is_none() { return false; }
            display["supportedOptions"]["scalingModes"].as_array()
                .is_some_and(|options| options.iter().any(|option| option.as_str() == Some(name)))
        }
        // Electron requires a unique supported block for every requested color
        // control before its first SET. The native projection marks a control
        // controllable only when its block resolved unambiguously, the setter
        // exists and the stored intent is readable; anything else is a
        // pre-write decline that Electron must answer.
        NativeDisplayApplyField::Color(requested) => {
            !requested.is_empty()
                && requested.requested_keys().all(|key| {
                    display[key.name()]["controllable"].as_bool() == Some(true)
                })
        }
    };
    supported
}

fn retro_scaling_apply_outcome(
    applied: &super::display_retro_scaling_apply::RetroScalingApplyResult,
) -> Value {
    let mut result = Map::new();
    result.insert("ok".into(), Value::Bool(applied.ok));
    if applied.ok || applied.read_back.is_some() || applied.silent_noop.is_some() {
        result.insert("readBackEqual".into(), json!(applied.read_back_equal));
    }
    if !applied.ok {
        if let Some(code) = applied.error_code { result.insert("errorCode".into(), json!(code)); }
        if let Some(message) = &applied.message { result.insert("message".into(), json!(message)); }
    }
    if applied.ok || applied.silent_noop.is_some() {
        result.insert("silentNoop".into(), json!(applied.silent_noop.unwrap_or(false)));
        result.insert("warning".into(), json!(RETRO_SCALING_FLASH_WARNING));
    }
    Value::Object(result)
}

/// Electron mirrors the adapter-level Retro result under `displayScalingMethod`
/// and `scalingMode` only when the legacy method alias was included. The current
/// renderer sends the entry pair without that alias and receives only the
/// `scalingMethod` result.
fn retro_scaling_entry_per_control(
    applied: &super::display_retro_scaling_apply::RetroScalingApplyResult,
    has_method_alias: bool,
) -> Map<String, Value> {
    let retro = retro_scaling_apply_outcome(applied);
    let mut controls = per_control_single("scalingMethod", retro.clone());
    if has_method_alias {
        let mut mirror = retro;
        if let Value::Object(fields) = &mut mirror {
            fields.insert("internal".into(), Value::Bool(true));
        }
        controls.insert("displayScalingMethod".into(), mirror.clone());
        controls.insert("scalingMode".into(), mirror);
    }
    controls
}

fn wire_format_apply_outcome(
    applied: &super::display_wire_format_apply::WireFormatApplyResult,
) -> Value {
    let mut result = Map::new();
    result.insert("ok".into(), Value::Bool(applied.ok));
    // Electron emits these fields only after its SET returned success. Keep
    // that boundary explicit so a setter error is not mislabeled a silent
    // no-op, while an unavailable or mismatched read-back is.
    if applied.setter_succeeded == Some(true) {
        result.insert("readBackEqual".into(), json!(applied.read_back_equal));
        result.insert("silentNoop".into(), json!(!applied.read_back_equal));
    }
    if !applied.ok {
        if let Some(code) = applied.error_code { result.insert("errorCode".into(), json!(code)); }
        if let Some(message) = &applied.message { result.insert("message".into(), json!(message)); }
    }
    Value::Object(result)
}

fn arc_sync_apply_outcome(
    applied: &super::display_arc_sync_apply::ArcSyncApplyResult,
) -> Value {
    let mut result = Map::new();
    result.insert("ok".into(), Value::Bool(applied.ok));
    if !applied.ok {
        if let Some(code) = applied.error_code { result.insert("errorCode".into(), json!(code)); }
        if let Some(message) = &applied.message { result.insert("message".into(), json!(message)); }
    }
    // Electron emits these two fields only after SET succeeded. A failed SET
    // has no read-back fields; a successful SET with a mismatch or failed GET
    // is reported as a silent no-op.
    if applied.readback_reported {
        result.insert("readBackEqual".into(), json!(applied.read_back_equal));
        result.insert("silentNoop".into(), json!(!applied.read_back_equal));
    }
    Value::Object(result)
}

fn variable_refresh_rate_apply_outcome(
    applied: &super::display_arc_sync_apply::ArcSyncApplyResult,
    requested: bool,
) -> Value {
    let mut result = arc_sync_apply_outcome(applied);
    let requested_profile = if requested {
        super::display_arc_sync_apply::ArcSyncProfile::Recommended
    } else {
        super::display_arc_sync_apply::ArcSyncProfile::Off
    };
    if applied.readback_reported {
        if let Some(actual) = applied.read_back {
            if actual != requested_profile {
                result["message"] = json!(format!(
                    "read-back profile {} != requested {}",
                    actual.igcl_value(), requested_profile.igcl_value(),
                ));
            }
        }
    }
    result
}

/// The `perControl.arcSyncRange` payload. It reuses the profile verdict fields
/// and adds the transaction's own evidence, so a driver clamp is a visible
/// mismatch (`ok: false`, `matched: false`, the observed window) instead of an
/// `ok: true` with a silently different range.
fn arc_sync_range_apply_outcome(
    applied: &super::display_arc_sync_apply::ArcSyncRangeApplyResult,
) -> Value {
    let mut result = match arc_sync_apply_outcome(&applied.result) {
        Value::Object(fields) => fields,
        _ => Map::new(),
    };
    if let Some(evidence) = applied.evidence {
        result.insert("matched".into(), json!(evidence.matched));
        result.insert("requestedMinHz".into(), json!(evidence.requested_min_hz));
        result.insert("requestedMaxHz".into(), json!(evidence.requested_max_hz));
        result.insert("readBackMinHz".into(), json!(evidence.read_back_min_hz));
        result.insert("readBackMaxHz".into(), json!(evidence.read_back_max_hz));
    }
    Value::Object(result)
}

/// The plan verdict for one Arc Sync range transaction. `None` means the
/// transaction stopped before its first SET, so the request is still open to
/// the broker.
fn arc_sync_range_step_outcome(
    applied: &super::display_arc_sync_apply::ArcSyncRangeApplyResult,
) -> Option<DisplayStepOutcome> {
    if applied.setter_succeeded().is_none() { return None; }
    Some(DisplayStepOutcome::Applied {
        ok: applied.ok(),
        per_control: per_control_single("arcSyncRange", arc_sync_range_apply_outcome(applied)),
    })
}

/// One guarded Arc Sync range step. The transaction is injected so tests can
/// prove this seam hands it the exact parsed request and shapes its verdict;
/// the driver semantics (bounds, exact window, frame-time passthrough) are the
/// transaction's own fake-backend tests.
fn apply_arc_sync_range_step(
    requested: super::display_arc_sync_apply::ArcSyncRangeRequest,
    apply: impl FnOnce(
        super::display_arc_sync_apply::ArcSyncRangeRequest,
    ) -> super::display_arc_sync_apply::ArcSyncRangeApplyResult,
) -> DisplayStepOutcome {
    match arc_sync_range_step_outcome(&apply(requested)) {
        Some(outcome) => outcome,
        None => DisplayStepOutcome::Declined,
    }
}

/// Everything one guarded Display apply shares across its controls: the lock
/// proof, the one physical target derived from a single fresh inventory, and the
/// pre-write Retro state the coupled exit decision needs.
struct DisplayApplySession<'a> {
    guard: &'a super::display_lock::DisplayLockGuard,
    device_id: u64,
    device_key: &'a str,
    display_key: &'a str,
    physical_target: &'a Value,
    dll_path: &'a std::path::Path,
    /// Retro Scaling was enabled in the one staged read.
    retro_enabled: bool,
    /// The routed request carries exactly one control, so the shipped
    /// single-control transaction semantics apply verbatim.
    single_control: bool,
}

impl<'a> DisplayApplySession<'a> {
    fn target(&self) -> super::display_apply::DisplayApplyTarget<'a> {
        super::display_apply::DisplayApplyTarget {
            device_id: self.device_id,
            device_key: self.device_key,
            physical_target: self.physical_target,
            display_key: self.display_key,
        }
    }
}

/// Electron only writes the coupled Retro exit when an active scaler actually
/// has to be left (`igcl-backend.js:4666-4669`). A single-control request keeps
/// the shipped transaction verbatim - it declines to Electron rather than
/// guessing - while the composer must decide here, because a pre-SET decline can
/// no longer be delegated once a sibling has written.
fn coupled_retro_disable(
    patch: &super::display_scaling_apply::DisplayScalingPatch,
    retro_enabled: bool,
    single_control: bool,
) -> Option<super::display_retro_scaling_apply::RetroScalingMethod> {
    if single_control { return patch.retro_disable; }
    patch.retro_disable.filter(|_| retro_enabled)
}

/// Apply one step of the plan. Each arm runs one guarded transaction; only its
/// stop-before-SET signal is translated into the plan's `Declined` verdict.
fn apply_display_step(
    session: &DisplayApplySession<'_>,
    field: &NativeDisplayApplyField,
) -> DisplayStepOutcome {
    let guard = session.guard;
    let (device_id, device_key, display_key) =
        (session.device_id, session.device_key, session.display_key);
    match *field {
        NativeDisplayApplyField::QuantizationRange(requested) => {
            let applied = super::display_apply::apply_quantization_range_native(
                guard, &session.target(), requested,
            );
            let per_control = if applied.ok {
                json!({
                    "ok": true,
                    "readBackEqual": applied.read_back_equal,
                    "silentNoop": applied.silent_noop.unwrap_or(false),
                })
            } else {
                let mut result = Map::new();
                result.insert("ok".into(), Value::Bool(false));
                if let Some(code) = applied.error_code { result.insert("errorCode".into(), json!(code)); }
                if let Some(message) = applied.message { result.insert("message".into(), json!(message)); }
                if applied.read_back.is_some() { result.insert("readBackEqual".into(), json!(applied.read_back_equal)); }
                if let Some(silent_noop) = applied.silent_noop { result.insert("silentNoop".into(), json!(silent_noop)); }
                Value::Object(result)
            };
            DisplayStepOutcome::Applied {
                ok: applied.ok,
                per_control: per_control_single("quantizationRange", per_control),
            }
        }
        NativeDisplayApplyField::RetroScaling(requested) => {
            let applied = super::display_retro_scaling_apply::apply_retro_scaling_native(
                guard, &session.target(), requested,
            );
            let per_control = retro_scaling_apply_outcome(&applied);
            DisplayStepOutcome::Applied {
                ok: applied.ok,
                per_control: per_control_single("scalingMethod", per_control),
            }
        }
        NativeDisplayApplyField::RetroScalingEntry { write, has_method_alias } => {
            let applied = super::display_retro_scaling_apply::apply_retro_scaling_native(
                guard, &session.target(), write,
            );
            DisplayStepOutcome::Applied {
                ok: applied.ok,
                per_control: retro_scaling_entry_per_control(&applied, has_method_alias),
            }
        }
        NativeDisplayApplyField::WireFormat(requested) => {
            let applied = super::display_wire_format_apply::apply_wire_format_native(
                guard, &session.target(), requested,
            );
            // `None` proves the private wire transaction stopped before its
            // first SET. The broker may retry this candidate under its own
            // lock and expected-key check; once a SET was attempted, keep the
            // native result closed to avoid double writes.
            if applied.setter_succeeded.is_none() { return DisplayStepOutcome::Declined; }
            let per_control = wire_format_apply_outcome(&applied);
            DisplayStepOutcome::Applied {
                ok: applied.ok,
                per_control: per_control_single("wireFormat", per_control),
            }
        }
        NativeDisplayApplyField::GlobalVrrMode(requested) => {
            let applied = super::display_global_vrr_apply::apply_global_vrr_mode_native(
                guard, session.dll_path, device_id, device_key, requested,
            );
            // Pre-SET declines are safe to delegate after releasing this lock;
            // all direct or registry SET attempts return a native result and
            // are never broker-retried.
            if applied.setter_succeeded.is_none() { return DisplayStepOutcome::Declined; }
            let per_control = applied.per_control_value();
            DisplayStepOutcome::Applied {
                ok: applied.ok,
                per_control: per_control_single("globalVrrMode", per_control),
            }
        }
        NativeDisplayApplyField::ArcSyncProfile(requested) => {
            let applied = super::display_arc_sync_apply::apply_arc_sync_profile_native(
                guard, &session.target(), requested,
            );
            if applied.setter_succeeded.is_none() { return DisplayStepOutcome::Declined; }
            let per_control = arc_sync_apply_outcome(&applied);
            DisplayStepOutcome::Applied {
                ok: applied.ok,
                per_control: per_control_single("vrrMode", per_control),
            }
        }
        NativeDisplayApplyField::ArcSyncRange(requested) => {
            apply_arc_sync_range_step(requested, |requested| {
                super::display_arc_sync_apply::apply_arc_sync_range_native(
                    guard, &session.target(), requested,
                )
            })
        }
        NativeDisplayApplyField::VariableRefreshRate(enabled) => {
            let requested = if enabled {
                super::display_arc_sync_apply::ArcSyncProfile::Recommended
            } else {
                super::display_arc_sync_apply::ArcSyncProfile::Off
            };
            let applied = super::display_arc_sync_apply::apply_arc_sync_profile_native(
                guard, &session.target(), requested,
            );
            if applied.setter_succeeded.is_none() { return DisplayStepOutcome::Declined; }
            let per_control = variable_refresh_rate_apply_outcome(&applied, enabled);
            DisplayStepOutcome::Applied {
                ok: applied.ok,
                per_control: per_control_single("variableRefreshRate", per_control),
            }
        }
        NativeDisplayApplyField::ScalingMode(requested) => {
            let target = super::display_scaling_apply::DisplayScalingTarget {
                device_key: device_key.to_owned(),
                display_key: display_key.to_owned(),
            };
            let write = super::display_scaling_apply::DisplayScalingWrite {
                enabled: true,
                scaling_type: requested.scaling_type,
                custom: requested.custom,
                hardware_mode_set: requested.scaling_type == 16,
            };
            let retro_disable = coupled_retro_disable(
                &requested, session.retro_enabled, session.single_control,
            );
            let applied = match super::display_scaling_apply::apply_display_scaling_mode_native(
                guard, session.physical_target, &target, &write, retro_disable,
            ) {
                // No SET was issued by this control, so it may still be
                // delegated while no sibling has written.
                super::display_scaling_apply::DisplayScalingModeApplyOutcome::Declined =>
                    return DisplayStepOutcome::Declined,
                super::display_scaling_apply::DisplayScalingModeApplyOutcome::Applied(applied) => applied,
            };
            let controls = display_scaling_step_per_control(&applied, &requested);
            scaling_mode_step_outcome(&applied, controls, session.single_control)
        }
        NativeDisplayApplyField::Color(requested) => {
            // Every group in this transaction is a deliberate verdict (an
            // unsent-group refusal, a driver rejection, a store failure or a
            // lost identity) and the staged preflight already proved the
            // target, so the result is never delegated back for a second
            // Electron SET.
            let outcome = super::display_color_apply::apply_display_color_patch_native(
                guard, &session.target(), &requested,
            );
            let controls = display_color_per_control(&requested, &outcome);
            DisplayStepOutcome::Applied { ok: outcome.ok(), per_control: controls }
        }
    }
}

/// Private native transaction for the whole routed plan: one staged read, one
/// physical target, every control in Electron's order, and one fresh public
/// Display read under the same lock. All declines happen against the staged read
/// before reconciliation or a driver setter. Once a setter seam is entered,
/// errors are returned as errors and can never fall back to Electron.
fn apply_display_plan_under_lock(
    guard: &super::display_lock::DisplayLockGuard,
    device_id: u64,
    device_key: &str,
    display_key: &str,
    plan: NativeDisplayApplyPlan,
    store: Option<&NativeStore>,
) -> Result<Option<Value>, String> {
    if !guard.is_held() {
        return Err("The Display transaction lock is no longer held.".into());
    }
    let staged = match super::display::get_staged_under_lock(guard, device_id, device_key) {
        Ok(staged) => staged,
        // This staging path is read-only. Let the broker retry if the native
        // reader cannot prove the same complete response it would return.
        Err(_) => return Ok(None),
    };
    // One staged read answers every control in the request: each support gate is
    // decided against this same pre-write projection, never a re-stage per
    // control, and any unsupported control declines the whole request before the
    // first SET so an owned subset is never applied alone.
    let Some(display) = staged_display_row(&staged, device_key, display_key) else {
        return Ok(None);
    };
    if plan.steps().iter().any(|field| !staged_field_supported(display, field)) {
        return Ok(None);
    }

    // The public renderer request intentionally carries stable keys, not the
    // broker's physicalTarget helper output. Derive proof from a fresh native
    // inventory, then the private setter independently re-enumerates and
    // checks that exact ordinal/key/proof before its first SET.
    let Some(dll_path) = super::display_igcl_dll::locate_dll() else { return Ok(None); };
    let inventory = match super::gpu_devices::list_devices(&dll_path) {
        Ok(inventory) => inventory,
        Err(_) => return Ok(None),
    };
    let Some(rows) = inventory.as_array() else { return Ok(None); };
    let rows: Vec<_> = rows.iter().filter(|row| {
        row["id"].as_u64() == Some(device_id)
            && row["deviceKey"].as_str() == Some(device_key)
            && row["synthetic"].as_bool() != Some(true)
            && row["backendKind"].as_str() != Some("os")
    }).collect();
    let [physical_target] = rows.as_slice() else { return Ok(None); };

    let session = DisplayApplySession {
        guard,
        device_id,
        device_key,
        display_key,
        physical_target,
        dll_path: &dll_path,
        retro_enabled: display["scalingMethod"]["value"]["enabled"].as_bool() == Some(true),
        single_control: plan.len() == 1,
    };
    let Some(run) = run_display_plan(&plan, |field| apply_display_step(&session, field)) else {
        // Only reachable while no control has written anything.
        return Ok(None);
    };
    // The complete fresh public payload must be produced while the same lock is
    // still held. A post-set failure is hard and must not trigger broker retry
    // because the driver may already have changed.
    let envelope = display_apply_envelope(run, || {
        super::display::get_if_owned_under_lock(guard, device_id, device_key)
    })?;
    if let Some(store) = store {
        remember_arc_sync_range(store, device_key, display_key, &plan, &envelope)?;
    }
    Ok(Some(envelope))
}

fn arc_sync_range_store(store: &NativeStore) -> Result<super::sidecar_file::SidecarFile, String> {
    use super::sidecar_file::{Sidecar, SidecarFile};
    SidecarFile::new(store.root().to_path_buf(), Sidecar::ArcSyncRanges)
}

fn saved_arc_sync_ranges(value: Option<Value>) -> Result<Map<String, Value>, String> {
    let Some(value) = value else { return Ok(Map::new()); };
    if value["version"].as_u64() != Some(1) {
        return Err("Unsupported saved Arc Sync range format.".into());
    }
    value["ranges"].as_object().cloned().ok_or_else(|| "Invalid saved Arc Sync ranges.".into())
}

fn durable_arc_sync_device_key(display_key: &str) -> Option<&str> {
    let (device_key, output) = display_key.split_once("|display|")?;
    let (encoder, edid) = output.split_once("|edid|")?;
    (device_key.starts_with("pci:") && !encoder.is_empty()
        && edid.len() == 8 && edid.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then_some(device_key)
}

fn remember_arc_sync_range(
    store: &NativeStore,
    device_key: &str,
    display_key: &str,
    plan: &NativeDisplayApplyPlan,
    envelope: &Value,
) -> Result<(), String> {
    let requested_profile = plan.steps().iter().rev().find_map(|step| match step {
        NativeDisplayApplyField::ArcSyncRange(request) => Some(("arcSyncRange", request.profile())),
        NativeDisplayApplyField::ArcSyncProfile(profile) => Some(("vrrMode", *profile)),
        NativeDisplayApplyField::VariableRefreshRate(enabled) => Some(("variableRefreshRate", if *enabled {
            super::display_arc_sync_apply::ArcSyncProfile::Recommended
        } else {
            super::display_arc_sync_apply::ArcSyncProfile::Off
        })),
        _ => None,
    });
    let Some((control, requested_profile)) = requested_profile else { return Ok(()); };
    if durable_arc_sync_device_key(display_key) != Some(device_key) {
        return Ok(());
    }
    let per = &envelope["perControl"];
    let result = &per[control];
    if result["ok"].as_bool() != Some(true) || result["readBackEqual"].as_bool() != Some(true) {
        return Ok(());
    }
    let state = &envelope["displayState"];
    if state["deviceKey"].as_str() != Some(device_key) {
        return Ok(());
    }
    let Some(displays) = state["displays"].as_array() else { return Ok(()); };
    let mut matches = displays.iter().filter(|row| {
        row["displayKey"].as_str() == Some(display_key)
            && row["identityVerified"].as_bool() == Some(true)
            && row["flags"]["active"].as_bool() == Some(true)
    });
    let Some(display) = matches.next() else { return Ok(()); };
    if matches.next().is_some() { return Ok(()); }
    let profile = display["arcSync"]["profile"].as_str();
    if profile != Some(requested_profile.name()) { return Ok(()); }
    let next = if control == "arcSyncRange" && result["matched"].as_bool() == Some(true) {
        match profile {
            Some("custom") => {
                let current = &display["arcSync"]["currentRange"];
                if current["minHz"] != result["readBackMinHz"] || current["maxHz"] != result["readBackMaxHz"]
                    || !matches!(super::display_arc_sync_apply::arc_sync_range_request(current),
                        Some(super::display_arc_sync_apply::ArcSyncRangeRequest::Custom(_)))
                {
                    return Ok(());
                }
                Some(current.clone())
            }
            Some("recommended") => None,
            _ => return Ok(()),
        }
    } else if control != "arcSyncRange" {
        if requested_profile == super::display_arc_sync_apply::ArcSyncProfile::Custom {
            let current = &display["arcSync"]["currentRange"];
            if !matches!(super::display_arc_sync_apply::arc_sync_range_request(current),
                Some(super::display_arc_sync_apply::ArcSyncRangeRequest::Custom(_)))
            {
                return Ok(());
            }
            Some(current.clone())
        } else {
            Some(json!(requested_profile.name()))
        }
    } else {
        return Ok(());
    };
    arc_sync_range_store(store)?.transaction_optional(|old| {
        let mut ranges = saved_arc_sync_ranges(old)?;
        if ranges.get(display_key) == next.as_ref() { return Ok((None, ())); }
        match next {
            Some(value) => { ranges.insert(display_key.to_owned(), value); }
            None => { ranges.remove(display_key); }
        }
        Ok((Some(json!({ "version": 1, "ranges": ranges })), ()))
    })
}

/// Reapply previously verified Arc Sync intent once to currently proven outputs.
/// Both the saved intent and the hardware transaction share the Display lock
/// with interactive writes, so startup cannot replay a superseded setting.
pub fn restore_arc_sync_ranges(store: &NativeStore) -> Result<(), String> {
    use super::display_arc_sync_apply::{arc_sync_range_request, ArcSyncProfile, ArcSyncRangeRequest};
    let guard = super::display_lock::acquire()?;
    let ranges = saved_arc_sync_ranges(arc_sync_range_store(store)?.read()?)?;
    if ranges.is_empty() { return Ok(()); }
    let dll = super::display_igcl_dll::locate_dll().ok_or("Display driver runtime is unavailable.")?;
    let inventory = super::gpu_devices::list_devices(&dll)?;
    let inventory = inventory.as_array().ok_or("Display adapter inventory is unavailable.")?;
    for (display_key, intent) in ranges {
        let Some(device_key) = durable_arc_sync_device_key(&display_key) else { continue; };
        let (step, control) = match arc_sync_range_request(&intent) {
            Some(request @ ArcSyncRangeRequest::Custom(_)) => (
                NativeDisplayApplyField::ArcSyncRange(request), "arcSyncRange",
            ),
            _ => {
                let Some(profile) = intent.as_str().and_then(ArcSyncProfile::from_name) else { continue; };
                if profile == ArcSyncProfile::Custom { continue; }
                (NativeDisplayApplyField::ArcSyncProfile(profile), "vrrMode")
            }
        };
        let mut adapters = inventory.iter().filter(|row| {
            row["deviceKey"].as_str() == Some(device_key)
                && row["synthetic"].as_bool() != Some(true)
                && row["backendKind"].as_str() != Some("os")
        });
        let Some(device_id) = adapters.next().and_then(|row| row["id"].as_u64()) else { continue; };
        if adapters.next().is_some() { continue; }
        let staged = match super::display::get_staged_under_lock(&guard, device_id, device_key) {
            Ok(staged) => staged,
            Err(_) => continue,
        };
        let Some(display) = staged_display_row(&staged, device_key, &display_key) else { continue; };
        let current = &display["arcSync"];
        let already_applied = match step {
            NativeDisplayApplyField::ArcSyncRange(request) => {
                current["profile"].as_str() == Some("custom")
                    && arc_sync_range_request(&current["currentRange"]) == Some(request)
            }
            NativeDisplayApplyField::ArcSyncProfile(profile) => current["profile"].as_str() == Some(profile.name()),
            _ => unreachable!("saved Arc Sync intent has only range and profile forms"),
        };
        if already_applied { continue; }
        let plan = NativeDisplayApplyPlan { steps: vec![step] };
        match apply_display_plan_under_lock(&guard, device_id, device_key, &display_key, plan, None) {
            Ok(Some(result)) if result["perControl"][control]["ok"].as_bool() == Some(true) => {}
            Ok(_) => eprintln!("[display] saved Arc Sync setting could not be restored"),
            Err(error) => eprintln!("[display] saved Arc Sync setting could not be restored: {error}"),
        }
    }
    Ok(())
}

/// Electron's `perControl` entries for one Scaling Mode step: the ordinary
/// selection, the IGS method mirror when the alias travelled, and the coupled
/// Retro record (restored / not restored) when that transaction had to put the
/// previous state back.
fn display_scaling_step_per_control(
    applied: &super::display_scaling_apply::DisplayScalingModeApplyResult,
    requested: &super::display_scaling_apply::DisplayScalingPatch,
) -> Map<String, Value> {
    // Electron keys the ordinary entry under `scalingMode`; the shared helper
    // returns that entry's own fields, so wrap it here - the mirror below reads
    // it back and must never index a missing key.
    let mut controls = per_control_single(
        "scalingMode",
        Value::Object(display_scaling_mode_per_control(applied, requested.scaling_type)),
    );
    if requested.has_method_alias {
        // The IGS method alias mirrors the same native transaction.
        let mut alias = controls["scalingMode"].clone();
        if let Value::Object(alias) = &mut alias {
            alias.insert("internal".into(), Value::Bool(true));
        }
        controls.insert("displayScalingMethod".into(), alias);
    }
    if let Some(restore) = retro_restore_per_control(applied.retro_restore_ok) {
        controls.insert("scalingMethod".into(), restore);
    }
    controls
}

fn per_control_single(control: &str, value: Value) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert(control.to_owned(), value);
    map
}

/// The sole verdict gate for one Scaling Mode step.
///
/// A composed request hands the coupled-Retro verdict to the plan so the later
/// standalone Retro step is suppressed. A single-control request has no such
/// step and keeps the shipped envelope verbatim, including Electron's own
/// message for the same record.
///
/// Extracted so tests can exercise the gate production actually runs instead of
/// hand-building the variant, which would keep passing if this choice changed.
fn scaling_mode_step_outcome(
    applied: &super::display_scaling_apply::DisplayScalingModeApplyResult,
    per_control: Map<String, Value>,
    single_control: bool,
) -> DisplayStepOutcome {
    if !single_control {
        if let Some(restored) = applied.retro_restore_ok {
            return DisplayStepOutcome::AppliedWithRetroRestore {
                ok: applied.scaling.ok,
                per_control,
                restored,
            };
        }
    }
    DisplayStepOutcome::Applied { ok: applied.scaling.ok, per_control }
}

/// Electron's `perControl` entries for one color patch: exactly one entry per
/// requested control, in Electron's group order, and none for the
/// acknowledgement flag. An accepted entry carries the honest
/// `readback-unavailable` verification and Electron's message verbatim; absent
/// optionals are omitted, never `null`.
fn display_color_per_control(
    requested: &super::display_color_apply::DisplayColorPatch,
    applied: &super::display_color_apply::DisplayColorApplyOutcome,
) -> Map<String, Value> {
    let mut per_control = Map::new();
    for (group, result) in &applied.groups {
        for key in group.fields() {
            if requested.value(key).is_none() { continue; }
            let entry = if result.ok {
                json!({
                    "ok": true,
                    "verification": "readback-unavailable",
                    "message": super::display_color_apply::DISPLAY_COLOR_SENT_MESSAGE,
                })
            } else {
                let mut entry = Map::new();
                entry.insert("ok".into(), Value::Bool(false));
                if let Some(code) = result.error_code { entry.insert("errorCode".into(), json!(code)); }
                if let Some(message) = &result.message { entry.insert("message".into(), json!(message)); }
                Value::Object(entry)
            };
            per_control.insert(key.name().to_owned(), entry);
        }
    }
    per_control
}

/// Electron's `perControl.scalingMode` shape. Absent optional fields are
/// omitted rather than emitted as `null`: the renderer reads `errorCode ?? ...`
/// and treats the presence of the entry itself as read-back proof.
fn display_scaling_mode_per_control(
    applied: &super::display_scaling_apply::DisplayScalingModeApplyResult,
    scaling_type: u32,
) -> Map<String, Value> {
    let scaling = &applied.scaling;
    let mut result = Map::new();
    result.insert("ok".into(), Value::Bool(scaling.ok));
    if !scaling.ok {
        if let Some(code) = scaling.error_code { result.insert("errorCode".into(), json!(code)); }
    }
    // Electron reports the verification source of the accepted tuple. A
    // refusal never reached a driver read-back, so it stays `unverified`.
    let verification = if scaling.active_read_back_equal {
        "native-active"
    } else if scaling.deferred {
        "native-preference"
    } else {
        "unverified"
    };
    result.insert("readBackEqual".into(), json!(scaling.read_back_equal));
    result.insert("activeReadBackEqual".into(), json!(scaling.active_read_back_equal));
    result.insert("preferredReadBackEqual".into(), json!(scaling.preferred_read_back_equal));
    result.insert("deferred".into(), json!(scaling.deferred));
    result.insert("verification".into(), json!(verification));
    let message = match &scaling.message {
        Some(message) => Some(message.clone()),
        None if scaling.ok && scaling.deferred => Some(DEFERRED_GPU_SCALING_MESSAGE.to_owned()),
        None if scaling.ok && scaling_type == 1 => Some(IDENTITY_SCALING_MESSAGE.to_owned()),
        None => None,
    };
    if let Some(message) = message { result.insert("message".into(), json!(message)); }
    if scaling.ok {
        result.insert("selectionSaved".into(), json!(scaling.selection_saved));
        result.insert("warning".into(), json!(DISPLAY_SCALING_FLASH_WARNING));
    }
    // Electron reports a silent no-op only after the *requested* SET returned
    // success. A first-time Custom entry that failed its neutral initialization
    // never issued that SET, so it must not claim a silent no-op either.
    if let Some(requested_set) = scaling.requested_set {
        result.insert("silentNoop".into(), json!(!scaling.ok && requested_set));
    }
    if scaling.rollback_attempted {
        result.insert("nativePreferenceRestoreOk".into(), json!(scaling.rollback_verified));
    }
    if let Some(restore_ok) = applied.retro_restore_ok {
        result.insert("retroRestoreOk".into(), json!(restore_ok));
        if !restore_ok {
            // Electron appends this to the ordinary failure message so the one
            // visible Scaling Mode entry explains the residual Retro state.
            let base = result.get("message").and_then(Value::as_str)
                .unwrap_or("Scaling failed.").to_owned();
            result.insert("message".into(), json!(format!("{base} {RETRO_SCALING_RESTORE_FAILED_MESSAGE}")));
        }
    }
    result
}

/// Electron replaces the coupled Retro entry with this internal record after it
/// restores (or fails to restore) the previous Retro state.
fn retro_restore_per_control(retro_restore_ok: Option<bool>) -> Option<Value> {
    retro_restore_ok.map(|ok| json!({
        "ok": false,
        "errorCode": "io-failed",
        "message": if ok { RETRO_SCALING_RESTORED_MESSAGE } else { RETRO_SCALING_RESTORE_FAILED_MESSAGE },
        "readBackEqual": false,
        "internal": true,
    }))
}

/// `graphics:apply(deviceId, settings, expectedDeviceKey?)`.
fn graphics_apply_args(channel: &str, args: &Value) -> Result<(u64, Value, Option<String>), String> {
    let items = args_array(channel, args)?;
    if items.len() < 2 || items.len() > 3 {
        return Err(format!("{channel} expects a device id, a settings payload and an optional expected device key"));
    }
    let device_id = graphics_device_id(items.first())?;
    let payload = items[1].clone().into_json()?;
    let key = graphics_expected_key(items.get(2))?;
    Ok((device_id, payload, key))
}

/// The Graphics state for an adapter IGCL cannot own. This is a successful
/// reply, not an error: the renderer needs the state (with `unavailable`)
/// rather than a driver-load failure, exactly like
/// `unsupported_vendor_capabilities`.
fn unsupported_vendor_graphics_state(row: Option<&Value>) -> Value {
    let code = "unsupported-vendor";
    let message = graphics_unsupported_message(row);
    // B4: a denied adapter never opens a session, so this is the only place
    // its identity is in hand. The once-per-(device, code) writer makes the
    // get + apply pair a single line.
    let device = row.and_then(|row| row.get("deviceKey")).and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| row.and_then(|row| row.get("id")).and_then(Value::as_u64).map(|id| id.to_string()))
        .unwrap_or_else(|| "unknown".to_owned());
    super::graphics::log_graphics_unavailable(
        code,
        &device,
        row.and_then(|row| row.get("name")).and_then(Value::as_str).unwrap_or("unknown adapter"),
        row.and_then(|row| row.get("driverVersion")).and_then(Value::as_str).unwrap_or("unknown"),
        message,
    );
    super::graphics::unavailable_graphics_state(code, message)
}

fn graphics_unsupported_message(row: Option<&Value>) -> &'static str {
    match row.and_then(|row| row["gpuVendor"].as_str()) {
        Some("amd") => "graphics features are not supported on this AMD adapter",
        Some("nvidia") => "graphics features are not supported on this NVIDIA adapter",
        _ => "graphics features are not supported on this non-Intel adapter",
    }
}

/// The `graphics:apply` reply for a denied adapter. No control can be written,
/// so every requested control is reported unsupported and the state carries
/// `unavailable`. The reply stays `Ok`, mirroring the synthetic-target path in
/// `graphics::apply_with`. The caller has already run
/// `sanitize_graphics_settings`, so `payload` is the validated copy.
fn unsupported_vendor_graphics_apply(row: Option<&Value>, payload: &Value) -> Value {
    let mut per_control = Map::new();
    for key in payload.as_object().map(|object| object.keys().cloned().collect::<Vec<_>>()).unwrap_or_default() {
        per_control.insert(key, json!({
            "ok": false,
            "errorCode": "unsupported",
            "message": graphics_unsupported_message(row),
        }));
    }
    json!({
        "ok": per_control.is_empty(),
        "perControl": Value::Object(per_control),
        "graphicsState": unsupported_vendor_graphics_state(row),
    })
}

/// Route a graphics read through the non-Intel denial first. `denied` is the
/// result of `denied_igcl_row`: a resolved non-Intel row means the graphics
/// read path is never entered, so `read` (which opens the adapter) is not
/// called at all. An unresolved ordinal proves nothing about the requested
/// target, so the denial stands aside and `read` owns the identity answer.
/// Extracted so the precedence is testable without elevation or a real adapter.
fn graphics_read_or_deny(
    denied: Option<Option<Value>>,
    device_id: u64,
    expected_key: Option<&str>,
    read: impl FnOnce() -> Result<Option<Value>, String>,
) -> Result<Option<Value>, String> {
    let Some(row) = denied.flatten() else { return read(); };
    // A supplied key the denied row cannot verify is the Intel path's
    // stale-target error, not a successful "unsupported" surface.
    if let Some(error) = super::graphics::denied_identity_error(&row, device_id, expected_key) {
        return Err(error);
    }
    Ok(Some(unsupported_vendor_graphics_state(Some(&row))))
}

/// The apply twin of `graphics_read_or_deny`.
fn graphics_apply_or_deny(
    denied: Option<Option<Value>>,
    device_id: u64,
    payload: &Value,
    expected_key: Option<&str>,
    apply: impl FnOnce() -> Result<Option<Value>, String>,
) -> Result<Option<Value>, String> {
    let Some(row) = denied.flatten() else { return apply(); };
    // Identity comes first, matching `graphics::apply_with`: it resolves the
    // target before it validates the settings.
    if let Some(error) = super::graphics::denied_identity_error(&row, device_id, expected_key) {
        return Err(error);
    }
    // Argument parity: the Intel path validates through
    // `graphics::sanitize_graphics_settings` before any write, so a malformed
    // setting stays that exact error here instead of becoming a quiet
    // per-control "unsupported" success. The denial has no live range to clamp
    // against, so the fallback range applies; only `Err` matters here.
    let settings = super::graphics::sanitize_graphics_settings(payload, None)?;
    Ok(Some(unsupported_vendor_graphics_apply(Some(&row), &settings)))
}

/// `graphicsExpectedDeviceKey`'s supplied-key branch: an absent argument is
/// `undefined` (resolve from settings); anything else must be a non-empty
/// string - including an explicit `null`, which Electron rejects.
fn graphics_expected_key(value: Option<&WireValue>) -> Result<Option<String>, String> {
    match value {
        None | Some(WireValue::Undefined) => Ok(None),
        Some(WireValue::String(text)) if !text.trim().is_empty() => Ok(Some(text.clone())),
        _ => Err("invalid GPU target: expected device key must be a nonempty string".into()),
    }
}

fn device_id_arg(channel: &str, args: &Value) -> Result<u64, String> {
    let WireValue::Array(args) = decode(args)? else { return Err("Expected argument array".into()); };
    if args.len() != 1 { return Err(format!("{channel} expects one device id")); }
    let WireValue::Number(device_id) = &args[0] else { return Err(format!("{channel}: invalid device id")); };
    device_id.as_u64().ok_or_else(|| format!("{channel}: invalid device id"))
}

fn waiver_accept_args(args: &Value, build_kind: BuildKind) -> Result<(u64, Option<super::gpu_apply_identity::ApplyIdentity>), String> {
    let value = decode(args)?.into_json()?;
    let items = value.as_array().ok_or("waiver-accept expects an argument array")?;
    if items.is_empty() || items.len() > 2 { return Err("waiver-accept expects a device id and physical target".into()); }
    let device_id = items[0].as_u64().ok_or("waiver-accept: invalid device id")?;
    let Some(target) = items.get(1).filter(|value| !value.is_null()) else {
        return if matches!(build_kind, BuildKind::Dev) { Ok((device_id, None)) }
            else { Err("waiver-accept: selected GPU identity is unavailable; refresh and try again".into()) };
    };
    let physical = target.get("physicalTarget").ok_or("waiver-accept: physical target is missing")?;
    let identity = super::gpu_apply_identity::identity_from_row(physical)?;
    if target.get("deviceKey").and_then(Value::as_str) != Some(identity.device_key.as_str()) {
        return Err("waiver-accept: GPU key does not match physical target".into());
    }
    Ok((device_id, Some(identity)))
}

fn args_array(channel: &str, args: &Value) -> Result<Vec<WireValue>, String> {
    let WireValue::Array(items) = decode(args)? else { return Err(format!("{channel} expects an argument array")); };
    Ok(items)
}

fn single_json_payload(channel: &str, args: &Value) -> Result<Value, String> {
    let WireValue::Array(items) = decode(args)? else { return Err(format!("{channel} expects an argument array")); };
    if items.len() != 1 { return Err(format!("{channel} expects one argument")); }
    items.into_iter().next().unwrap().into_json()
}

fn optional_device_id(value: &WireValue, channel: &str) -> Result<Option<u64>, String> {
    match value {
        WireValue::Undefined | WireValue::Null => Ok(None),
        WireValue::Number(number) => number.as_u64().map(Some)
            .ok_or_else(|| format!("{channel}: invalid device id")),
        _ => Err(format!("{channel}: invalid device id")),
    }
}

fn optional_string(value: &WireValue, channel: &str) -> Result<Option<String>, String> {
    match value {
        WireValue::Undefined | WireValue::Null => Ok(None),
        WireValue::String(text) if !text.is_empty() => Ok(Some(text.clone())),
        _ => Err(format!("{channel}: expected a non-empty string or null")),
    }
}

fn resolve_device_key(device_id: u64, channel: &str) -> Result<Option<String>, String> {
    let devices = super::gpu_devices::list_devices_merged();
    let device = devices.as_array().and_then(|devices| devices.get(device_id as usize))
        .ok_or_else(|| format!("{channel}: unknown device id"))?;
    if device["synthetic"].as_bool() == Some(true) || device["backendKind"].as_str() == Some("os") {
        return Ok(None);
    }
    device["deviceKey"].as_str().map(|key| Some(key.to_owned()))
        .ok_or_else(|| format!("{channel}: device has no stable identity"))
}

/// Read-only live curve plus the selected device's VF frequency step for the
/// activation divergence guard. The step comes from the same
/// `vfCurveRange.frequencyStepMhz` caps source the apply classifier uses;
/// the caller falls back to 10 MHz only when it is absent or invalid.
pub struct VfActivationSnapshot {
    pub live: Value,
    pub step_mhz: Option<f64>,
}

pub fn vf_activation_snapshot_for_key(device_key: &str) -> Option<VfActivationSnapshot> {
    let devices = super::gpu_devices::list_devices_merged();
    let row = devices.as_array()?.iter().find(|row| {
        row.get("deviceKey").and_then(Value::as_str) == Some(device_key)
    })?;
    let identity = super::gpu_apply_identity::identity_from_row(row).ok()?;
    let path = super::gpu_devices::locate_dll()?;
    let live = super::gpu_capabilities::current_settings_for_identity(&path, &identity)
        .unwrap_or(Value::Null);
    let step_mhz = super::gpu_capabilities::capabilities_for_identity(&path, &identity, "stock", true)
        .ok()
        .and_then(|caps| caps.get("vfCurveRange").and_then(|range| range.get("frequencyStepMhz"))
            .and_then(Value::as_f64))
        .filter(|step| step.is_finite() && *step > 0.0);
    Some(VfActivationSnapshot { live, step_mhz })
}

fn valid_oc_mode(value: Option<&str>) -> Option<&str> {
    value.filter(|mode| matches!(*mode, "stock" | "advanced"))
}

fn amd_compute_units_of(name: &str) -> Option<u32> {
    let model = name.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
    if model.contains("rx 9070 xt") { Some(64) }
    else if model.contains("rx 9070 gre") { Some(48) }
    else if model.contains("rx 9070") { Some(56) }
    else if model.contains("rx 9060 xt") { Some(32) }
    else if model.contains("rx 9060") { Some(28) }
    else if model.contains("rx 9050") { Some(16) }
    else { None }
}

fn oc_mode_get(settings: &Value, device_key: Option<&str>) -> Value {
    let scalar = valid_oc_mode(settings["ocMode"].as_str()).unwrap_or("stock");
    match device_key {
        Some(device_key) => {
            let saved = valid_oc_mode(settings["ocModes"].get(device_key).and_then(Value::as_str));
            json!({"ocMode": saved.unwrap_or(scalar), "deviceKey": device_key})
        }
        None => json!({"ocMode": scalar}),
    }
}

fn oc_mode_set(settings: &mut Value, mode: &str, device_key: Option<&str>) -> Value {
    if let Some(device_key) = device_key {
        let Some(settings) = settings.as_object_mut() else { return json!({"ocMode": mode, "deviceKey": device_key}); };
        let modes = settings.entry("ocModes").or_insert_with(|| json!({}));
        if !modes.is_object() { *modes = json!({}); }
        if let Some(modes) = modes.as_object_mut() { modes.insert(device_key.to_owned(), json!(mode)); }
        json!({"ocMode": mode, "deviceKey": device_key})
    } else {
        if let Some(settings) = settings.as_object_mut() { settings.insert("ocMode".into(), json!(mode)); }
        json!({"ocMode": mode})
    }
}

// Temperature applies remain brokered until shared cache reads, result
// publication, and broker/native apply serialization are proven as one
// fail-closed contract.
const NATIVE_SCALAR_KEYS: [&str; 4] = [
    "powerLimitW", "gpuVoltOffsetV", "gpuFreqOffsetMhz", "vramFreqOffsetGts",
];

struct NativeApplyPayload {
    device_id: u64,
    settings: Value,
    expected_identity: super::gpu_apply_identity::ApplyIdentity,
    physical_target: Value,
}

#[derive(Clone)]
pub struct NativeTemperatureApplyRequest {
    pub device_id: u64,
    pub settings: Value,
    pub device_key: String,
    pub physical_target: Value,
}

/// Accept only native-subset Tauri applies with explicit renderer target
/// proof. Boot and tray applies, VF intent payloads and every unrecognized
/// apply policy keep their compatibility-broker route after their explicit
/// identity proof has been validated.
fn native_apply_payload(args: &Value) -> Result<Option<NativeApplyPayload>, String> {
    native_apply_payload_of_shape(args, NativeApplyShape::Direct)
}

/// True only for a proven payload that the elevated native apply path can
/// claim. The Tauri host uses this before entering its shared process FIFO;
/// temperature leases enter through the compatibility transaction adapter
/// instead, so a temperature-bearing profile apply must not take this path
/// (its lease transaction owns the shared coordinator while the body runs).
pub fn native_apply_transaction_candidate(args: &Value) -> bool {
    if native_apply_payload(args).ok().flatten().is_some() { return true; }
    native_profile_apply_candidate(args).ok().flatten().is_some_and(|payload| {
        !payload.settings.as_object().is_some_and(|map| {
            map.get("tempLimitC").and_then(Value::as_f64).is_some_and(f64::is_finite)
        })
    })
}

/// Which native apply payload shape a caller may claim.
#[derive(Clone, Copy, PartialEq)]
enum NativeApplyShape {
    /// Direct interactive applies: `opts` is exactly `{expectedTarget}`.
    Direct,
    /// Strict single-temperature applies that already hold a broker lease;
    /// opts is `{expectedTarget}` or `{expectedTarget, stressTest: bool}`.
    LeasedTemperature,
    /// Profile applies (`opts` is exactly `{profileApply: true, expectedTarget}`).
    Profile,
}

fn native_apply_payload_with_temperature(args: &Value, allow_temperature: bool) -> Result<Option<NativeApplyPayload>, String> {
    native_apply_payload_of_shape(args, if allow_temperature {
        NativeApplyShape::LeasedTemperature
    } else {
        NativeApplyShape::Direct
    })
}

/// A proven profile apply payload (the Profiles-page Apply button shape).
/// Profiles carrying a temperature are returned too; their callers must hold
/// a broker temperature lease before the native body may run.
pub fn native_profile_apply_candidate(args: &Value) -> Result<Option<NativeApplyPayload>, String> {
    native_apply_payload_of_shape(args, NativeApplyShape::Profile)
}

/// The additive options a proven Direct or leased-temperature apply may
/// carry beside `expectedTarget`. `stressTest` must be a real boolean.
/// `runnerLease` is admitted by presence, not validated here: its contents
/// are checked against the live lease book by `MediationTicket::begin`, and
/// a malformed lease must reach that refusal instead of falling back to the
/// compatibility broker as if no fence had been presented. Any other key is a
/// future apply policy that may need broker-specific preparation, so it
/// keeps its broker route.
fn admits_apply_options(options: &[(String, WireValue)]) -> bool {
    let stress_test = options.iter().find(|(key, _)| key == "stressTest");
    if stress_test.is_some_and(|(_, value)| !matches!(value, WireValue::Bool(_))) {
        return false;
    }
    let allowed = 1 + usize::from(stress_test.is_some())
        + usize::from(options.iter().any(|(key, _)| key == "runnerLease"));
    options.len() == allowed
        && options.iter().all(|(key, _)| matches!(key.as_str(), "expectedTarget" | "stressTest" | "runnerLease"))
}

fn native_apply_payload_of_shape(args: &Value, shape: NativeApplyShape) -> Result<Option<NativeApplyPayload>, String> {
    let decoded = decode(args).map_err(|_| "apply-settings requires a stable GPU key and physical proof".to_owned())?;
    let WireValue::Array(items) = decoded else {
        return Err("apply-settings requires a stable GPU key and physical proof".into());
    };
    // An absent `opts` (omitted entirely, or `undefined`/a non-object in the
    // tagged wire form) carries no `expectedTarget`, and Electron's guard only
    // runs `if (opts?.expectedTarget !== undefined)`, so nothing is checked and
    // the broker applies after its own target handling. Match that — delegate
    // to the broker unchanged.
    //
    // A `null` *proof* (`expectedTarget: null`) is NOT the same case:
    // `null !== undefined`, so Electron's guard DOES run and throws. It is
    // delegated anyway because this host has no proof to add, and the broker
    // then produces the exact rejection itself. A `null` *opts* object is the
    // ordinary absent case — `opts?.expectedTarget` short-circuits to
    // `undefined`, so Electron checks nothing and applies.
    //
    // Only a *present* but invalid proof is a genuine malformed-payload
    // rejection made natively.
    let Some(options) = items.get(2) else {
        return Ok(None);
    };
    if matches!(options, WireValue::Undefined | WireValue::Null) {
        return Ok(None);
    }
    let WireValue::Object(options) = options else {
        return Ok(None);
    };
    let Some((_, proof_value)) = options.iter().find(|(key, _)| key == "expectedTarget") else {
        return Ok(None);
    };
    if matches!(proof_value, WireValue::Undefined | WireValue::Null) {
        return Ok(None);
    }
    let expected = proof_value.clone().into_json()
        .map_err(|_| "apply-settings: expected target requires a stable GPU key and physical proof".to_owned())?;
    let device_key = expected.get("deviceKey").and_then(Value::as_str)
        .ok_or("apply-settings: expected target requires a stable GPU key and physical proof")?.to_owned();
    let proof = expected.get("physicalTarget").and_then(Value::as_object)
        .ok_or("apply-settings: expected target requires a stable GPU key and physical proof")?;
    if proof.get("deviceKey").and_then(Value::as_str) != Some(device_key.as_str()) {
        return Err("apply-settings: expected target requires a stable GPU key and physical proof".into());
    }
    let identity = super::gpu_apply_identity::identity_from_row(&Value::Object(proof.clone()))?;
    if identity.device_key != device_key {
        return Err("apply-settings: expected target requires a stable GPU key and physical proof".into());
    }

    match shape {
        NativeApplyShape::Direct => {
            // Direct and leased-temperature applies share one additive-option
            // policy; the profile shape below stays strict.
            if !admits_apply_options(&options) { return Ok(None); }
        }
        NativeApplyShape::LeasedTemperature => {
            // Tuning sends the supervised-apply opt-in with the same
            // expectedTarget proof as Direct; mirror that admission here so
            // a lone tempLimitC apply is not rejected for carrying it.
            if !admits_apply_options(&options) { return Ok(None); }
        }
        NativeApplyShape::Profile => {
            // A profile apply is exactly {profileApply: true, expectedTarget};
            // every other option combination keeps its broker route.
            if options.len() != 2
                || !options.iter().any(|(key, value)| key == "profileApply" && matches!(value, WireValue::Bool(true)))
                || options.iter().any(|(key, _)| key != "profileApply" && key != "expectedTarget") {
                return Ok(None);
            }
        }
    }

    if items.len() < 2 || items.len() > 3 { return Ok(None); }
    let mut items = items.into_iter();
    let Some(WireValue::Number(device_id)) = items.next() else { return Ok(None); };
    let Some(device_id) = device_id.as_u64() else { return Ok(None); };
    let Some(WireValue::Object(entries)) = items.next() else { return Ok(None); };
    let mut settings = Map::new();
    let has_temperature = entries.iter().any(|(key, _)| key == "tempLimitC");
    if shape == NativeApplyShape::Direct
        && entries.iter().any(|(key, _)| key == "vfCurveBaseline" || key == "vfCurveResetToDefault")
        && (!entries.iter().any(|(key, _)| key == "vfCurve")
            || entries.iter().any(|(key, _)| ![
                "vfCurve", "vfCurveBaseline", "vfCurveResetToDefault", "vfCurveSearchAdmission",
                "vfCurveAdaptiveNormalization", "vfCurveStrictNormalization", "vfCurveRestoreWrite",
            ].contains(&key.as_str()))) {
        return Ok(None);
    }
    // O3: the search admission flag is only valid together with the search's
    // baseline combination (vfCurve + vfCurveBaseline). A bare flag is refused.
    if shape == NativeApplyShape::Direct
        && entries.iter().any(|(key, _)| key == "vfCurveSearchAdmission")
        && (!entries.iter().any(|(key, _)| key == "vfCurve")
            || !entries.iter().any(|(key, _)| key == "vfCurveBaseline")) {
        return Ok(None);
    }
    let temperature_allowed = shape != NativeApplyShape::Direct;
    if has_temperature {
        match shape {
            NativeApplyShape::Direct => return Ok(None),
            NativeApplyShape::LeasedTemperature if entries.len() != 1 => return Ok(None),
            _ => {}
        }
    }
    // An empty profile payload has no proven Electron counterpart here;
    // delegate it rather than guess its envelope.
    if matches!(shape, NativeApplyShape::Profile) && entries.is_empty() { return Ok(None); }
    // S4 restore context (checked before the consuming loop): a Direct
    // payload carrying vfCurveRestoreWrite is well-formed only in the
    // exact validated restore shape. Anything else delegates and fails
    // closed in the Electron sanitizer.
    if shape == NativeApplyShape::Direct
        && entries.iter().any(|(entry_key, _)| entry_key == "vfCurveRestoreWrite")
        && (!entries.iter().any(|(entry_key, _)| entry_key == "vfCurve")
            || entries.iter().any(|(entry_key, _)| !matches!(
                entry_key.as_str(),
                "vfCurve" | "vfCurveBaseline" | "vfCurveRestoreWrite"))) {
        return Ok(None);
    }
    for (key, value) in entries {
        let Ok(value) = value.into_json() else { return Ok(None); };
        if key == "vfCurve" && shape == NativeApplyShape::Profile {
            if !value.is_array() { return Ok(None); }
        } else if key == "vfCurve" || key == "fanCurve" {
            // Electron owns a large profile-VF policy (stock classification,
            // legacy-scalar repair, reference validation). The native profile
            // preflight implements the saved stock-reference cases; baseline
            // metadata and other non-native VF policies remain broker-owned.
            if !value.is_array() { return Ok(None); }
        } else if key == "vfCurveStockReference" && shape == NativeApplyShape::Profile {
            if !value.is_array() { return Ok(None); }
        } else if key == "vfCurveBaseline" && matches!(shape, NativeApplyShape::Profile | NativeApplyShape::Direct) {
            if !value.is_array() { return Ok(None); }
        } else if key == "vfCurveResetToDefault" && matches!(shape, NativeApplyShape::Profile | NativeApplyShape::Direct) {
            if value != Value::Bool(true) { return Ok(None); }
        } else if key == "vfCurveSearchAdmission" && shape == NativeApplyShape::Direct {
            // Tuner admission: never accepted on a saved profile as a loose flag.
            if value != Value::Bool(true) { return Ok(None); }
        } else if key == "vfCurveAdaptiveNormalization" && shape == NativeApplyShape::Direct {
            // Manual session-only opt-in. Any value passes through; the VF
            // core treats only Bool(true) as adaptive and everything else
            // (absent/false/non-boolean) as the bounded default. Profile
            // shapes fall through to the delegate branch below, so a saved
            // profile can never enable it.
        } else if key == "vfCurveStrictNormalization" && shape == NativeApplyShape::Direct {
            // Manual session-only strict opt-in (MD2), mirroring the
            // adaptive key: any value passes through and the VF core
            // treats only Bool(true) as strict. Profile shapes delegate,
            // so a saved profile can never enable it.
        } else if key == "vfCurveRestoreWrite" && shape == NativeApplyShape::Direct {
            // Restore-leg marker (UD1/S4): only Bool(true) in the exact
            // validated restore shape is well-formed -- keys limited to
            // vfCurve/vfCurveBaseline/vfCurveRestoreWrite with a curve.
            // Anything else (manual batch, mode flags, scalars) keeps
            // its broker route and fails closed in the Electron
            // sanitizer instead of reaching the restore verdict.
            // Profile shapes fall through to the delegate branch below,
            // so a saved profile payload can never carry it natively.
            if value != Value::Bool(true) { return Ok(None); }
        } else if key == "vfCurveAutoTuned" && shape == NativeApplyShape::Profile {
            // Marks a saved curve produced by Auto Tuning so apply/activation
            // use the same ±50 MHz adoption allowance as the tuner writes.
            if value != Value::Bool(true) { return Ok(None); }
        } else if key == "fanMode" {
            if !value.as_str().is_some_and(|mode| ["auto", "curve", "fixed"].contains(&mode)) { return Ok(None); }
        } else if key == "fixedFanPct" {
            if !value.is_null() && !value.is_number() { return Ok(None); }
        } else if key == "gpuLock" {
            if !value.is_object()
                || !value.get("voltageV").and_then(Value::as_f64).is_some()
                || !value.get("freqMhz").and_then(Value::as_f64).is_some() { return Ok(None); }
        } else if key == "vfCurveProfileStock" && shape == NativeApplyShape::Profile {
            if value != Value::Bool(true) { return Ok(None); }
        } else if NATIVE_SCALAR_KEYS.contains(&key.as_str()) || (temperature_allowed && key == "tempLimitC") {
            if !value.is_null() && !value.is_number() { return Ok(None); }
        } else {
            return Ok(None);
        }
        settings.insert(key, value);
    }
    if settings.contains_key("vfCurveResetToDefault") && !settings.contains_key("vfCurve") {
        return Ok(None);
    }
    if settings.get("vfCurveProfileStock") == Some(&Value::Bool(true)) {
        if ["vfCurve", "vfCurveResetToDefault", "vfCurveBaseline", "vfCurveStockReference"]
            .iter().any(|key| settings.contains_key(*key))
            || ["gpuFreqOffsetMhz", "gpuVoltOffsetV"].iter().any(|key| {
                settings.get(*key).and_then(Value::as_f64).is_some_and(|value| value.abs() > 0.0005)
            }) {
            return Ok(None);
        }
    }
    if matches!(shape, NativeApplyShape::Profile | NativeApplyShape::Direct)
        && (settings.contains_key("vfCurveStockReference") || settings.contains_key("vfCurveBaseline")) {
        let Some(curve) = settings.get("vfCurve").and_then(Value::as_array) else { return Ok(None); };
        let reference = settings.get("vfCurveStockReference").or_else(|| settings.get("vfCurveBaseline"))
            .and_then(Value::as_array);
        let Some(reference) = reference else { return Ok(None); };
        if curve.len() < 2 || reference.len() != curve.len() || curve.len() > 32
            || !curve.iter().chain(reference).all(|point| {
                point.get("voltageV").and_then(Value::as_f64).is_some_and(f64::is_finite)
                    && point.get("freqMhz").and_then(Value::as_f64).is_some_and(f64::is_finite)
            })
            || settings.contains_key("vfCurveResetToDefault") {
            return Ok(None);
        }
    }
    Ok(Some(NativeApplyPayload {
        device_id,
        settings: Value::Object(settings),
        expected_identity: identity,
        physical_target: expected.get("physicalTarget").cloned().unwrap_or(Value::Null),
    }))
}

fn native_direct_apply_decline_reason(args: &Value) -> Option<&'static str> {
    let value = decode(args).ok()?.into_json().ok()?;
    let items = value.as_array()?;
    let settings = items.get(1)?.as_object()?;
    if items.get(2).and_then(Value::as_object)
        .and_then(|options| options.get("profileApply")).and_then(Value::as_bool) == Some(true) { return None; }
    if settings.contains_key("tempLimitC") && settings.len() > 1 {
        return Some("Apply the temperature limit separately from other tuning controls; no settings were written.");
    }
    let vf_metadata_len = settings.len()
        - usize::from(settings.contains_key("vfCurveAdaptiveNormalization"))
        - usize::from(settings.contains_key("vfCurveStrictNormalization"))
        - usize::from(settings.contains_key("vfCurveRestoreWrite"));
    if (settings.contains_key("vfCurveBaseline") || settings.contains_key("vfCurveResetToDefault"))
        && vf_metadata_len > 2 {
        return Some("Apply the VF curve separately from other tuning controls; no settings were written.");
    }
    None
}

/// Resolve the renderer's STOCK VF profile marker to a freshly read and
/// validated driver STOCK curve. This mirrors Electron's profile expansion,
/// but keeps the native-only path fail-closed before any setter.
fn resolve_profile_vf_settings(
    settings: &Value,
    caps: &Value,
    path: &std::path::Path,
    identity: &super::gpu_apply_identity::ApplyIdentity,
) -> Result<(Value, bool, bool), Value> {
    if !super::vf_apply::is_battlemage(caps) {
        return Err(profile_vf_failure(settings, "unsupported", "This profile requests a Battlemage VF curve, which this GPU does not support.", Value::Null));
    }
    let Some(range_value) = caps.get("vfCurveRange") else {
        return Err(profile_vf_failure(settings, "unsupported", "The driver STOCK VF curve could not be verified. No profile settings were written.", Value::Null));
    };
    let Ok(range) = serde_json::from_value::<super::vf_curve::VfCurveRange>(range_value.clone()) else {
        return Err(profile_vf_failure(settings, "readback-unverified", "The driver STOCK VF curve could not be verified. No profile settings were written.", Value::Null));
    };
    let Ok(state) = super::gpu_capabilities::current_settings_for_identity(path, identity) else {
        return Err(profile_vf_failure(settings, "readback-unverified", "The driver STOCK VF curve could not be read. No profile settings were written.", Value::Null));
    };
    let stock = state.get("vfCurveDefault").and_then(Value::as_array)
        .and_then(|points| serde_json::from_value::<Vec<crate::backend::vf_curve::VfCurvePoint>>(Value::Array(points.clone())).ok());
    if !super::vf_curve::is_valid_native_vf_curve(stock.as_deref(), &range) {
        return Err(profile_vf_failure(settings, "readback-unverified", "The driver STOCK VF curve could not be read and verified. No profile settings were written.", state));
    }
    let mut resolved = settings.clone();
    let Some(map) = resolved.as_object_mut() else {
        return Err(profile_vf_failure(settings, "invalid-argument", "The saved profile settings are invalid. No profile settings were written.", state));
    };
    if map.get("vfCurveProfileStock") == Some(&Value::Bool(true)) {
        map.remove("vfCurveProfileStock");
        map.insert("vfCurve".into(), serde_json::to_value(stock.unwrap()).unwrap_or(Value::Null));
        map.insert("vfCurveResetToDefault".into(), Value::Bool(true));
        return Ok((resolved, true, false));
    }
    if map.contains_key("vfCurveBaseline") {
        return Err(profile_vf_failure(settings, "unsupported",
            "Baseline-referenced VF profiles are not supported by the native apply path. No settings were written.", state));
    }
    let requested = map.get("vfCurve").and_then(Value::as_array)
        .and_then(|points| serde_json::from_value::<Vec<crate::backend::vf_curve::VfCurvePoint>>(Value::Array(points.clone())).ok());
    if !super::vf_curve::is_valid_native_vf_curve(requested.as_deref(), &range) {
        return Err(profile_vf_failure(settings, "out-of-range", "The saved VF curve is invalid for this GPU. No profile settings were written.", state));
    }
    let reference = map.get("vfCurveStockReference").and_then(Value::as_array)
        .and_then(|points| serde_json::from_value::<Vec<crate::backend::vf_curve::VfCurvePoint>>(Value::Array(points.clone())).ok());
    if map.contains_key("vfCurveStockReference") {
        if !super::vf_curve::is_valid_native_vf_curve(reference.as_deref(), &range)
            || !super::vf_curve::matches_vf_profile_reference(reference.as_deref(), stock.as_deref()) {
            return Err(profile_vf_failure(settings, "readback-unverified", "The saved STOCK reference no longer matches this device. No curve write was sent.", state));
        }
    }
    let explicit_stock_curve = super::vf_curve::matches_vf_profile_reference(requested.as_deref(), stock.as_deref());
    let frequency_offset = map.get("gpuFreqOffsetMhz").and_then(Value::as_f64);
    let voltage_offset = map.get("gpuVoltOffsetV").and_then(Value::as_f64);
    let has_nonzero_core_offset = frequency_offset.is_some_and(|value| value.abs() > 0.0005)
        || voltage_offset.is_some_and(|value| value.abs() > 0.0005);
    let legacy_scalar_curve = reference.as_ref().is_some_and(|reference| {
        let offset = frequency_offset.unwrap_or(0.0);
        requested.as_ref().is_some_and(|requested| requested.len() == reference.len()
            && requested.iter().zip(reference).all(|(live, stock)| {
                live.voltage_v == stock.voltage_v && live.freq_mhz == stock.freq_mhz + offset
            }))
    });
    if has_nonzero_core_offset {
        if legacy_scalar_curve {
            map.remove("vfCurve");
            map.remove("vfCurveStockReference");
            map.remove("vfCurveResetToDefault");
            return Ok((resolved, false, false));
        }
        // Legacy curve + offsets: keep both and let the apply path bracket
        // them (zero offsets -> curve -> re-apply offsets). This is the
        // compatibility path only; new VF profiles are curve-only.
    }
    // The saved reference may differ from fresh STOCK by the documented
    // common-origin drift. Rebase the requested curve onto the fresh STOCK
    // before writing; never apply the unrebased absolute coordinates.
    let requested_curve = requested.as_ref().expect("validated requested curve");
    let stock_curve = stock.as_deref().expect("validated STOCK curve");
    let applied_curve = if let Some(reference_curve) = reference.as_ref() {
        match super::vf_curve::rebase_vf_curve_to_reference(
            requested_curve, reference_curve, stock_curve, &range,
        ) {
            Some(curve) => curve,
            None => return Err(profile_vf_failure(
                settings,
                "readback-unverified",
                "The saved VF reference could not be rebased onto the current STOCK curve. No settings were written.",
                state,
            )),
        }
    } else {
        requested_curve.clone()
    };
    map.insert("vfCurve".into(), serde_json::to_value(applied_curve).unwrap_or(Value::Null));
    // Profile reset intent is one-shot UI metadata. The curve itself has
    // already been validated and the native VF writer handles its reset path.
    map.remove("vfCurveStockReference");
    map.remove("vfCurveResetToDefault");
    Ok((resolved, explicit_stock_curve, has_nonzero_core_offset))
}

fn profile_vf_failure(settings: &Value, code: &str, message: &str, state: Value) -> Value {
    let mut per_control = serde_json::Map::new();
    per_control.insert("vfCurve".into(), json!({"ok":false,"errorCode":code,"message":message}));
    if settings.get("tempLimitC").and_then(Value::as_f64).is_some_and(f64::is_finite) {
        per_control.insert("tempLimitC".into(), json!({
            "ok": false, "errorCode": "dependency-failed",
            "message": "The temperature control was not applied because the profile VF curve could not be verified.",
        }));
    }
    json!({"result":{"ok":false,"perControl":per_control},"state":state})
}

fn stock_vf_readback_matches(settings: &Value, result: &Value) -> bool {
    let points = |value: Option<&Value>| value.and_then(Value::as_array)
        .and_then(|points| serde_json::from_value::<Vec<crate::backend::vf_curve::VfCurvePoint>>(Value::Array(points.clone())).ok());
    let requested = points(settings.get("vfCurve"));
    let read_back = points(result.get("perControl").and_then(|controls| controls.get("vfCurve"))
        .and_then(|control| control.get("readBackCurve")));
    super::vf_curve::same_vf_curve(requested.as_deref(), read_back.as_deref(), 0.0, 0.0)
}

pub fn native_temperature_apply_candidate(args: &Value) -> Result<Option<NativeTemperatureApplyRequest>, String> {
    let Some(payload) = native_apply_payload_with_temperature(args, true)? else { return Ok(None); };
    if !payload.settings.as_object().is_some_and(|map| map.len() == 1) || !payload.settings.get("tempLimitC").is_some_and(|value| value.as_f64().is_some_and(f64::is_finite)) {
        return Ok(None);
    }
    Ok(Some(NativeTemperatureApplyRequest {
        device_id: payload.device_id,
        settings: payload.settings,
        device_key: payload.expected_identity.device_key,
        physical_target: payload.physical_target,
    }))
}

/// A proven profile apply that carries a finite temperature. Its caller must
/// hold a broker temperature lease (the lease begin holds the shared apply
/// FIFO), so a temperature-bearing profile apply never enters the plain
/// native FIFO branch.
#[derive(Clone)]
pub struct NativeProfileApplyRequest {
    pub device_id: u64,
    pub settings: Value,
    pub device_key: String,
    pub physical_target: Value,
    pub requested_temperature: Option<f64>,
}

pub fn native_profile_apply_request(args: &Value) -> Result<Option<NativeProfileApplyRequest>, String> {
    let Some(payload) = native_profile_apply_candidate(args)? else { return Ok(None); };
    let requested_temperature = payload.settings.get("tempLimitC")
        .and_then(Value::as_f64).filter(|value| value.is_finite());
    Ok(Some(NativeProfileApplyRequest {
        device_id: payload.device_id,
        settings: payload.settings,
        device_key: payload.expected_identity.device_key,
        physical_target: payload.physical_target,
        requested_temperature,
    }))
}

struct ValidatedTemperatureLeaseSnapshot {
    epoch: String,
    transaction_sequence: u64,
    cache_generation: u64,
    target: Value,
    range: Value,
    learned_ceiling: Option<f64>,
    oc_mode: Option<String>,
}

fn wire_field<'a>(value: &'a WireValue, key: &str) -> Option<&'a WireValue> {
    match value {
        WireValue::Object(entries) => entries.iter().find_map(|(name, child)| (name == key).then_some(child)),
        _ => None,
    }
}

fn wire_finite_number(value: &WireValue) -> Option<f64> {
    match value { WireValue::Number(value) => value.as_f64().filter(|number| number.is_finite()), _ => None }
}

fn wire_u64(value: &WireValue) -> Option<u64> {
    match value { WireValue::Number(value) => value.as_u64(), _ => None }
}

fn wire_json_without_undefined(value: &WireValue) -> Result<Value, String> {
    match value {
        WireValue::Object(entries) => {
            let mut object = Map::new();
            for (key, child) in entries {
                if matches!(child, WireValue::Undefined) { continue; }
                object.insert(key.clone(), wire_json_without_undefined(child)?);
            }
            Ok(Value::Object(object))
        }
        WireValue::Array(values) => values.iter().map(wire_json_without_undefined).collect::<Result<Vec<_>, _>>().map(Value::Array),
        _ => value.clone().into_json(),
    }
}

fn temperature_range_values(range: &Value) -> Option<(f64, f64, f64)> {
    if !matches!(range.get("units").and_then(Value::as_str), Some("C" | "%")) { return None; }
    let min = range.get("min").and_then(Value::as_f64)?;
    let max = range.get("max").and_then(Value::as_f64)?;
    let step = range.get("step").and_then(Value::as_f64)?;
    if !min.is_finite() || !max.is_finite() || !step.is_finite() || max < min || step <= 0.0 { return None; }
    Some((min, max, step))
}

fn merge_temperature_refusal_cache(caps: &mut Value, cache: &Value, device_key: &str) {
    let status = cache.get("status").and_then(Value::as_str).unwrap_or("unavailable");
    let generation = cache.get("generation").and_then(Value::as_u64).unwrap_or(0);
    caps["refusalCacheGeneration"] = json!(generation);
    caps["refusalCacheIdentity"] = json!({
        "status": if status == "available" { "resolved" } else { "unavailable" },
        "key": device_key,
        "reason": cache.get("reason").cloned().unwrap_or(Value::Null),
    });
    if status != "available" { return; }
    let Some(range) = caps.get("ranges").and_then(|ranges| ranges.get("tempLimitC")).cloned() else { return; };
    if !matches!(range.get("units").and_then(Value::as_str), Some("C" | "%")) { return; }
    let range_units = range.get("units").and_then(Value::as_str);
    let cached_units = cache.get("units").and_then(|units| units.get("tempLimitC")).and_then(Value::as_str);
    if cached_units.is_some_and(|units| Some(units) != range_units) { return; }
    let Some(ceiling) = cache.get("ceilings").and_then(|ceilings| ceilings.get("tempLimitC")).and_then(Value::as_f64) else { return; };
    if cached_units != range_units { return; }
    if !super::apply_gates::valid_learned_temp_ceiling(ceiling, &range) { return; }
    let Some(ranges) = caps.get_mut("ranges").and_then(Value::as_object_mut) else { return; };
    let Some(temp_range) = ranges.get_mut("tempLimitC").and_then(Value::as_object_mut) else { return; };
    let Some(max) = temp_range.get("max").and_then(Value::as_f64) else { return; };
    if ceiling < max {
        temp_range.insert("max".into(), json!(ceiling));
        if temp_range.get("default").and_then(Value::as_f64).is_some_and(|default| default > ceiling) {
            temp_range.insert("default".into(), json!(ceiling));
        }
    }
    if !caps.get("learnedCeilings").is_some_and(Value::is_object) { caps["learnedCeilings"] = json!({}); }
    caps["learnedCeilings"]["tempLimitC"] = json!(ceiling);
}

fn validate_temperature_lease_snapshot(
    lease: &WireValue,
    device_id: u64,
    requested_settings: &Value,
    expected_identity: &super::gpu_apply_identity::ApplyIdentity,
) -> Result<ValidatedTemperatureLeaseSnapshot, String> {
    if wire_string(Some(wire_field(lease, "type").ok_or("Native temperature lease type is missing")?))
        != Some("temperature-refusal-cache:begin")
        || wire_u64(wire_field(lease, "schemaVersion").ok_or("Native temperature lease schema is missing")?) != Some(1) {
        return Err("Native temperature lease schema is invalid".into());
    }
    let epoch = wire_string(Some(wire_field(lease, "epoch").ok_or("Native temperature lease epoch is missing")?))
        .filter(|value| value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()))
        .ok_or("Native temperature lease epoch is invalid")?.to_owned();
    let transaction_sequence = wire_u64(wire_field(lease, "transactionSequence").ok_or("Native temperature lease sequence is missing")?)
        .filter(|sequence| *sequence > 0).ok_or("Native temperature lease sequence is invalid")?;
    let cache_generation = wire_u64(wire_field(lease, "cacheGeneration").ok_or("Native temperature cache generation is missing")?)
        .ok_or("Native temperature cache generation is invalid")?;
    let target_wire = wire_field(lease, "target").ok_or("Native temperature lease target is missing")?;
    let target = wire_json_without_undefined(target_wire)?;
    let actual_identity = super::gpu_apply_identity::identity_from_row(&target)?;
    super::gpu_apply_identity::ensure_same_target(expected_identity, &actual_identity)?;
    if wire_u64(wire_field(target_wire, "electronOrdinal").ok_or("Native temperature lease ordinal is missing")?) != Some(device_id) {
        return Err("Native temperature lease ordinal changed".into());
    }

    let requested = requested_settings.get("tempLimitC").and_then(Value::as_f64)
        .filter(|value| value.is_finite()).ok_or("Temperature request is invalid")?;
    let requested_wire = wire_field(lease, "requestedSettings").ok_or("Native temperature lease request is missing")?;
    let WireValue::Object(requested_entries) = requested_wire else { return Err("Native temperature lease request is invalid".into()); };
    if requested_entries.len() != 1
        || requested_entries[0].0 != "tempLimitC"
        || wire_finite_number(&requested_entries[0].1) != Some(requested) {
        return Err("Native temperature lease request does not match the apply".into());
    }

    let ranges_wire = wire_field(lease, "ranges").ok_or("Native temperature lease range is missing")?;
    let range_wire = wire_field(ranges_wire, "tempLimitC").ok_or("Native temperature lease range is missing")?;
    let range = wire_json_without_undefined(range_wire)?;
    if temperature_range_values(&range).is_none() { return Err("Native temperature lease range is invalid".into()); }

    let cache = wire_field(lease, "cache").ok_or("Native temperature cache snapshot is missing")?;
    if wire_string(Some(wire_field(cache, "status").ok_or("Native temperature cache status is missing")?)) != Some("available") {
        return Err("The temperature refusal cache is unavailable".into());
    }
    let range_units = range.get("units").and_then(Value::as_str);
    let cached_units = wire_field(cache, "units")
        .and_then(|units| wire_field(units, "tempLimitC"))
        .and_then(|units| wire_string(Some(units)));
    if cached_units.is_some_and(|units| Some(units) != range_units) {
        return Err("Temperature control units changed during this session".into());
    }
    let ceilings = wire_field(cache, "ceilings").ok_or("Native temperature cache ceilings are missing")?;
    let learned_ceiling = match wire_field(ceilings, "tempLimitC").ok_or("Native temperature cache ceiling is missing")? {
        WireValue::Undefined | WireValue::Null => None,
        value => Some(wire_finite_number(value).ok_or("Native temperature cache ceiling is invalid")?),
    };
    if learned_ceiling.is_some() && cached_units != range_units {
        return Err("Temperature refusal cache ceiling has no matching unit identity".into());
    }
    if learned_ceiling.is_some_and(|ceiling| !super::apply_gates::valid_learned_temp_ceiling(ceiling, &range)) {
        return Err("Native temperature cache ceiling is invalid".into());
    }
    let oc_mode = wire_field(lease, "ocMode").and_then(|value| wire_string(Some(value))).map(str::to_owned);
    Ok(ValidatedTemperatureLeaseSnapshot {
        epoch, transaction_sequence, cache_generation, target, range, learned_ceiling, oc_mode,
    })
}

/// Validate the native temperature lease begin envelope against a physical
/// target row. Exposed for the host's producer/consumer contract test; normal
/// applies use the identity already pinned by their preflight.
pub fn validate_temperature_lease_snapshot_for_target(
    lease: &WireValue,
    device_id: u64,
    requested_settings: &Value,
    expected_target: &Value,
) -> Result<(), String> {
    let expected_identity = super::gpu_apply_identity::identity_from_row(expected_target)?;
    validate_temperature_lease_snapshot(lease, device_id, requested_settings, &expected_identity).map(|_| ())
}

fn native_capability_error_deferable(error: &str) -> bool {
    error == "fan probe verdict is not cached"
}

fn waiver_read_failure(build_kind: BuildKind, error: &str) -> Option<Result<Value, String>> {
    if matches!(build_kind, BuildKind::Dev) { None }
    else { Some(Err(format!("Unable to read GPU waiver eligibility: {error}"))) }
}

fn gpu_read_failure(build_kind: BuildKind, channel: &str, error: &str) -> Option<Result<Value, String>> {
    if matches!(build_kind, BuildKind::Dev) { None }
    else { Some(Err(format!("{channel}: unable to read GPU: {error}"))) }
}

/// Capabilities for an adapter IGCL cannot own (a non-Intel vendor).
///
/// This is a SUCCESSFUL reply, not an error: a device switch must be able to
/// land on an AMD/NVIDIA adapter, and the Tuning/Graphics surfaces already
/// degrade through the existing `overclockingSupported === false` gate. The
/// IGCL runtime is never located, loaded or queried for this document.
fn unsupported_vendor_capabilities(row: Option<&Value>) -> Value {
    let oem = match row.and_then(|row| row["gpuVendor"].as_str()) {
        Some("amd") => "AMD",
        Some("nvidia") => "NVIDIA",
        _ => "Unknown",
    };
    json!({
        "oemName": oem,
        "deviceName": row.and_then(|row| row.get("name").cloned()).unwrap_or(Value::Null),
        "deviceKey": row.and_then(|row| row.get("deviceKey").cloned()).unwrap_or(Value::Null),
        "deviceKeys": row.and_then(|row| row.get("deviceKeys").cloned()).unwrap_or(Value::Null),
        "memType": row.and_then(|row| row.get("memType").cloned()).unwrap_or(Value::Null),
        "pciDeviceId": row.and_then(|row| row.get("pciDeviceId").cloned()).unwrap_or(Value::Null),
        "waiverAccepted": false,
        "overclockingSupported": false,
        "unsupportedVendor": true,
        "ocMode": "stock",
        "controls": {},
        "ranges": {},
        "fan": {"canControl": false, "modes": [], "maxRpm": 0, "maxCurvePoints": 0},
    })
}

/// The matching minimal read-back state. Every control is an honest null -
/// the vendor exposes no IGCL control surface for this adapter.
fn unsupported_vendor_state(row: Option<&Value>) -> Value {
    json!({
        "deviceKey": row.and_then(|row| row.get("deviceKey").cloned()).unwrap_or(Value::Null),
        "powerLimitW": Value::Null,
        "gpuVoltOffsetV": Value::Null,
        "gpuFreqOffsetMhz": Value::Null,
        "tempLimitC": Value::Null,
        "vramFreqOffsetGts": Value::Null,
        "vramVoltOffsetV": Value::Null,
        "gpuLock": Value::Null,
        "vfCurve": Value::Null,
        "vfCurveDefault": Value::Null,
        "vfCurveUnits": Value::Null,
        "fanMode": Value::Null,
        "fanCurve": Value::Null,
        "fixedFanPct": Value::Null,
    })
}

/// RAW control read bound to a resolved physical row. The lib owns the
/// identity type; the binary calls this instead of duplicating it.
pub fn recovery_state_for_target(target: &Value) -> Result<Value, String> {
    let identity = super::gpu_apply_identity::identity_from_row(target)
        .map_err(|error| format!("recovery state: {error}"))?;
    let path = super::gpu_devices::locate_dll()
        .ok_or_else(|| "recovery state: Intel graphics runtime was not found".to_owned())?;
    super::gpu_capabilities::current_settings_for_identity(&path, &identity)
        .map_err(|error| format!("recovery state: {error}"))
}

/// Identity-bound capability read for checkpoint recovery. Unlike the public
/// capability route this never falls back to the reversible fan write probe.
pub fn recovery_capabilities_for_target(target: &Value, store: &NativeStore) -> Result<Value, String> {
    let identity = super::gpu_apply_identity::identity_from_row(target)
        .map_err(|error| format!("recovery capabilities: {error}"))?;
    let path = super::gpu_devices::locate_dll()
        .ok_or_else(|| "recovery capabilities: Intel graphics runtime was not found".to_owned())?;
    let (mode, waiver) = native_mode_waiver_for_key(store, &identity.device_key)
        .ok_or_else(|| "recovery capabilities: GPU mode settings are unavailable".to_owned())?;
    let mut caps = super::gpu_capabilities::capabilities_for_identity_without_fan_probe(
        &path, &identity, &mode, waiver)?;
    let cache = super::profile_apply_preflight::ProfileTempCeilings::snapshot_for_device(&identity.device_key)?;
    merge_temperature_refusal_cache(&mut caps, &cache, &identity.device_key);
    Ok(caps)
}

/// RAW, identity-bound stock witness plus the state it must judge, for
/// automatic recovery (Stability Lab revert / boot recovery). ONE probe-free
/// IGCL read: no fan-table write, no driver reset, no mode merge. The caller
/// decides what to restore from the verdict.
pub fn recovery_evidence_for_target(
    target: &Value,
) -> Result<super::tuning_recovery::RecoveryEvidence, String> {
    let identity = super::gpu_apply_identity::identity_from_row(target)
        .map_err(|error| format!("recovery evidence: {error}"))?;
    let path = super::gpu_devices::locate_dll()
        .ok_or_else(|| "recovery evidence: Intel graphics runtime was not found".to_owned())?;
    // Sysman exposes the current pair, not independently trusted factory defaults.
    super::gpu_capabilities::recovery_evidence_for_identity(&path, &identity)
        .map_err(|error| format!("recovery evidence: {error}"))
}

/// True when the two resolved rows still name the same physical adapter.
pub fn recovery_identity_matches_row(expected: &Value, current: &Value) -> Result<(), String> {
    let expected = super::gpu_apply_identity::identity_from_row(expected)?;
    let current = super::gpu_apply_identity::identity_from_row(current)?;
    super::gpu_apply_identity::ensure_same_target(&expected, &current)
}


fn native_only_capabilities_fallback_allowed(build_kind: BuildKind, error: &str) -> bool {
    !matches!(build_kind, BuildKind::Dev) && native_capability_error_deferable(error)
}

/// Native-only fallback for a missing Electron fan-probe cache: run the same
/// reversible probe Electron runs, and degrade to read-only capabilities only
/// if the probe itself cannot complete. This keeps fan control available on a
/// fresh install without changing the write/restore contract.
fn native_capabilities_with_probe_or_read_only(
    path: &std::path::Path,
    identity: &super::gpu_apply_identity::ApplyIdentity,
    mode: &str,
    waiver: bool,
) -> Result<Value, String> {
    match super::gpu_capabilities::capabilities_for_identity_with_probe(path, identity, mode, waiver) {
        Ok(caps) => Ok(caps),
        Err(_) => super::gpu_capabilities::capabilities_for_identity_without_fan_probe(path, identity, mode, waiver),
    }
}

/// Mirror Electron's profile behavior when the bundled 2023 runtime cannot
/// own W/C controls: refuse just those controls and keep applying the rest of
/// the saved profile. This decision is made before any setter is opened.
fn native_profile_extended_unavailable_plan(
    settings: &Value,
    caps: &Value,
    legacy_settings: &Value,
) -> (Value, Value) {
    let targets: Vec<&str> = ["powerLimitW", "tempLimitC"].into_iter()
        .filter(|key| legacy_settings.get(*key).is_some()).collect();
    let refused = if caps.get("extendedControls").is_some_and(Value::is_object) {
        super::apply_gates::unsupported_legacy_targets(&targets, caps)
    } else if caps.get("extendedRanges") == Some(&Value::Bool(true)) { Vec::new() }
    else { targets };
    let mut routed = settings.clone();
    let mut per_control = serde_json::Map::new();
    if let Some(entries) = routed.as_object_mut() {
        for control in refused {
            entries.remove(control);
            per_control.insert(control.to_owned(), json!({
                "ok": false,
                "errorCode": "unsupported",
                "message": super::apply_gates::EXTENDED_UNAVAILABLE_MSG,
            }));
        }
    }
    (routed, Value::Object(per_control))
}

fn temperature_lease_mode_matches_stored(lease_mode: Option<&str>, stored_mode: &str) -> bool {
    lease_mode.is_none_or(|mode| mode == stored_mode)
}

fn temperature_ranges_compatible(native: Option<&Value>, broker: &Value) -> bool {
    let Some(native) = native else { return false; };
    if native.get("units") != broker.get("units") { return false; }
    let Some((native_min, native_max, native_step)) = temperature_range_values(native) else { return false; };
    let Some((broker_min, broker_max, broker_step)) = temperature_range_values(broker) else { return false; };
    let close = |left: f64, right: f64| {
        (left - right).abs() <= f64::EPSILON * 256.0 * 1.0_f64.max(left.abs()).max(right.abs())
    };
    close(native_min, broker_min)
        && close(native_step, broker_step)
        && broker_max <= native_max + f64::EPSILON * 256.0 * 1.0_f64.max(native_max.abs())
}

#[cfg(windows)]
fn process_is_elevated() -> bool {
    unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
}
#[cfg(not(windows))]
fn process_is_elevated() -> bool { false }

fn merge_per_control(target: &mut Value, source: &Value) {
    if let Some(per_control) = source.get("perControl").and_then(Value::as_object) {
        if let Some(map) = target.get_mut("perControl").and_then(Value::as_object_mut) {
            for (key, value) in per_control { map.insert(key.clone(), value.clone()); }
        }
    }
    if source.get("ok") != Some(&Value::Bool(true)) { target["ok"] = json!(false); }
}

/// Native caps/state mode and waiver for one inventory row. Only the two
/// supported modes are migrated; unknown modes defer to the broker.
fn native_mode_waiver(store: &NativeStore, dll_path: &std::path::Path, device_id: u64) -> Option<(String, bool)> {
    let devices = super::gpu_devices::list_devices(dll_path).ok()?;
    let device = devices.as_array()?.get(device_id as usize)?;
    let device_key = device["deviceKey"].as_str()?;
    let settings = native_json(store, "load-settings", json!([])).ok()?;
    let mode = settings["ocModes"].get(device_key).and_then(Value::as_str)
        .or_else(|| settings["ocMode"].as_str())
        .unwrap_or("stock");
    if mode != "stock" && mode != "advanced" { return None; }
    Some((mode.to_owned(), settings["waiverAccepted"].as_bool().unwrap_or(false)))
}

fn native_mode_waiver_for_key(store: &NativeStore, device_key: &str) -> Option<(String, bool)> {
    let settings = native_json(store, "load-settings", json!([])).ok()?;
    let mode = settings["ocModes"].get(device_key).and_then(Value::as_str)
        .or_else(|| settings["ocMode"].as_str())
        .unwrap_or("stock");
    if mode != "stock" && mode != "advanced" { return None; }
    Some((mode.to_owned(), settings["waiverAccepted"].as_bool().unwrap_or(false)))
}

fn validate_apply_target(
    dll_path: &std::path::Path,
    device_id: u64,
    expected: &super::gpu_apply_identity::ApplyIdentity,
) -> Result<(), String> {
    let devices = super::gpu_devices::list_devices(dll_path)?;
    let rows = devices.as_array().ok_or("native GPU inventory is unavailable")?;
    let row = rows.get(device_id as usize).ok_or("selected GPU is no longer enumerated")?;
    validate_apply_target_row(row, expected)
}

fn refusal_cache_identity_for_device_id(
    dll_path: &std::path::Path,
    device_id: u64,
) -> Result<super::gpu_apply_identity::ApplyIdentity, String> {
    let devices = super::gpu_devices::list_devices(dll_path)?;
    let index = usize::try_from(device_id).map_err(|_| "GPU ordinal is invalid")?;
    let target = devices.as_array().and_then(|rows| rows.get(index))
        .ok_or("GPU ordinal no longer resolves")?;
    let (identity, _) = super::profile_apply_preflight::resolve_fresh_target(target)?;
    Ok(identity)
}

fn validate_apply_target_row(
    row: &Value,
    expected: &super::gpu_apply_identity::ApplyIdentity,
) -> Result<(), String> {
    let actual = super::gpu_apply_identity::identity_from_row(row)?;
    super::gpu_apply_identity::ensure_same_target(expected, &actual)
}

fn current_bdf(dll_path: &std::path::Path, device_id: u64) -> Option<(u32, u32, u32)> {
    let devices = super::gpu_devices::list_devices(dll_path).ok()?;
    let device = devices.as_array()?.get(device_id as usize)?;
    Some((
        device["bdf"]["bus"].as_u64()? as u32,
        device["bdf"]["device"].as_u64()? as u32,
        device["bdf"]["function"].as_u64()? as u32,
    ))
}

/// Read the same device-scoped sustained/burst limits exposed by the
/// `power-limits:read` channel. Read-only callers such as Stability use this
/// shared path so their threshold source matches Tuning's PL1 readout.
pub fn read_power_limits_for_device(device_id: u64) -> Value {
    // A non-Intel adapter has no Sysman/IGCL power limits; do not initialise
    // either runtime just to answer with null.
    if super::gpu_devices::denied_igcl_row(device_id).is_some() { return Value::Null; }
    let Some(path) = super::gpu_devices::locate_dll() else { return Value::Null; };
    let Some((bus, device, function)) = current_bdf(&path, device_id) else { return Value::Null; };
    let Ok(mut session) = super::sysman::SysmanSession::load() else { return Value::Null; };
    let Some(mut target) = session.device(super::sysman::Bdf { domain: 0, bus, device, function }) else {
        return Value::Null;
    };
    match super::sysman_power::SysmanPower::read_limits(&mut target) {
        Ok(limits) => json!({
            "sustainedW": limits.sustained_w,
            "burstW": limits.burst_w,
            "peakW": limits.peak_w,
        }),
        Err(_) => Value::Null,
    }
}

/// D-PTL held verdict, identical in shape to the Task 6 apply-core gates
/// (graphics/gpu_apply/fan_apply/vf_apply/lock_apply/game_profile_apply):
/// every services-owned tuning write to a Panther Lake target answers with
/// this refusal and sends no setter call to its backend.
fn panther_lake_held() -> Value {
    json!({"ok": false, "errorCode": "unsupported", "message": super::device_limits::PANTHER_LAKE_TUNING_HELD_MESSAGE})
}

/// B-1 decline conversion: an early apply-settings decline that would
/// otherwise return None (forwarding the write to the compatibility broker,
/// which has no PTL predicate) answers with the held refusal for a Panther
/// Lake target instead. Non-PTL declines keep the exact None delegation.
fn panther_lake_held_decline(panther_lake: bool) -> Option<Result<Value, String>> {
    if panther_lake {
        Some(Err(super::device_limits::PANTHER_LAKE_TUNING_HELD_MESSAGE.to_owned()))
    } else {
        None
    }
}

/// PCI-only PTL proof from an inventory-validated apply identity.
fn is_panther_lake_identity(identity: &super::gpu_apply_identity::ApplyIdentity) -> bool {
    super::device_limits::is_panther_lake_pci(
        Some(&format!("{:x}", identity.vendor)),
        Some(&format!("{:x}", identity.device)),
    )
}

/// Shape-independent PTL proof read straight from a raw apply-settings
/// payload's expectedTarget physical proof. Used on the payload-declined
/// and unelevated routes, where no NativeApplyPayload exists yet but the
/// proof may still identify a Panther Lake target that must not delegate.
fn panther_lake_identity_in_args(args: &Value) -> bool {
    let Ok(decoded) = decode(args) else { return false };
    let WireValue::Array(items) = decoded else { return false };
    let Some(options) = items.get(2) else { return false };
    let WireValue::Object(options) = options else { return false };
    let Some((_, proof_value)) = options.iter().find(|(key, _)| key == "expectedTarget") else { return false };
    if matches!(proof_value, WireValue::Undefined | WireValue::Null) { return false; }
    let Ok(expected) = proof_value.clone().into_json() else { return false };
    let Some(proof) = expected.get("physicalTarget") else { return false };
    let Ok(identity) = super::gpu_apply_identity::identity_from_row(proof) else { return false };
    is_panther_lake_identity(&identity)
}

/// Gated waiver-accept write segment (IGCL waiver setter + persisted
/// waiverAccepted). Panther Lake returns the held message as this channel's
/// Err refusal without invoking the closure, so neither the setter nor the
/// settings save runs; the non-PTL success reply is unchanged.
fn gated_waiver_accept<F>(panther_lake: bool, apply_and_persist: F) -> Result<Value, String>
where
    F: FnOnce() -> Result<(), String>,
{
    if panther_lake {
        return Err(super::device_limits::PANTHER_LAKE_TUNING_HELD_MESSAGE.to_owned());
    }
    apply_and_persist()?;
    Ok(json!({"accepted": true, "required": true}))
}

/// Panther Lake identity for services routing. The caps row and the
/// inventory-validated expected identity are two views of the same proof
/// (both already required to agree before this apply runs); either one
/// proving PTL via the shared device_limits predicate holds the write. PCI
/// only - marketing names are never consulted, and a non-PTL PCI keeps the
/// existing route byte-identically.
fn is_panther_lake_target(caps: &Value, identity: &super::gpu_apply_identity::ApplyIdentity) -> bool {
    super::device_limits::is_panther_lake_device(caps) || is_panther_lake_identity(identity)
}

fn gated_sysman_power_apply(
    backend: &mut dyn super::sysman_power::SysmanPower,
    watts: f64,
    panther_lake: bool,
) -> Value {
    if panther_lake { return panther_lake_held(); }
    super::sysman_power::apply_power_pair(backend, watts)
}

/// Accepted A380 W routes only. Above 75 W, a non-W witness, and every
/// non-A380 request stay on their existing refusal or route.
fn a380_accepted_w_route(
    pci_device_id: Option<&str>,
    stored_mode: &str,
    waiver_accepted: bool,
    raw_range: Option<&Value>,
    requested_w: f64,
) -> Option<super::apply_gates::A380PowerRoute> {
    match super::apply_gates::a380_power_exception_route(
        pci_device_id, stored_mode, waiver_accepted, Some(true), raw_range, requested_w,
    ) {
        Ok(route @ super::apply_gates::A380PowerRoute::LegacyV1 { .. }) => Some(route),
        Ok(route @ super::apply_gates::A380PowerRoute::DriverStore) => Some(route),
        _ => None,
    }
}

trait A380IgclIo {
    fn write_power(&mut self, watts: f64) -> Value;
    fn read_power(&mut self) -> Result<f64, String>;
}

fn a380_readback_text(label: &str, value: Option<f64>) -> String {
    match value {
        Some(value) => format!("{label} {value} W"),
        None => format!("{label} unreadable"),
    }
}

fn a380_pl1_pl2_failure(
    requested_w: f64,
    igcl: Option<f64>,
    sustained: Option<f64>,
    burst: Option<f64>,
    setter_ran: bool,
) -> Value {
    let message = format!(
        "A380 PL1/PL2 apply of {requested_w} W was not verified: {}, {}, {}",
        a380_readback_text("IGCL powerLimitW", igcl),
        a380_readback_text("sustained", sustained),
        a380_readback_text("burst", burst),
    );
    let mut entry = json!({
        "ok": false,
        "errorCode": "readback-unverified",
        "readBackEqual": false,
        "message": message,
    });
    if setter_ran {
        entry["stateMayHaveChanged"] = json!(true);
    }
    entry
}

fn a380_should_apply_w_pair(stored_mode: &str, raw_range: &Value, requested_w: f64) -> Result<bool, &'static str> {
    if stored_mode != super::apply_gates::OC_MODE_ADVANCED { return Ok(false); }
    let stock = raw_range.get("default").and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or("A380 stock power default is unavailable. No settings were written.")?;
    Ok(requested_w > stock)
}

fn a380_pair_fields(limits: &super::sysman_power::PowerLimits) -> (Option<f64>, Option<f64>) {
    (Some(limits.sustained_w), Some(limits.burst_w))
}

fn read_a380_sysman_pair(backend: &mut dyn super::sysman_power::SysmanPower) -> (Option<f64>, Option<f64>) {
    match backend.read_limits() {
        Ok(limits) => a380_pair_fields(&limits),
        Err(_) => (None, None),
    }
}

fn a380_pair_matches(requested_w: f64, sustained: Option<f64>, burst: Option<f64>) -> bool {
    sustained.is_some_and(|value| super::sysman_power::same_power_value(value, requested_w))
        && burst.is_some_and(|value| super::sysman_power::same_power_value(value, requested_w))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum A380CompanionRoute {
    /// Request above the raw V2 max. Pair success does not require the V2 scalar.
    LegacyV1,
    /// Request at or below the raw V2 max.
    DriverStore,
}

fn a380_scalar_gap_message(requested_w: f64, driver_w: f64) -> String {
    format!("PL1 and PL2 set to {requested_w} W; the driver scalar still reports {driver_w} W.")
}

/// Sysman pair held. `driver` is the V2 getter used for Driver/In sync, never
/// the request and never the V1 getter. A different scalar does not fail the
/// apply; the chip uses `ok`.
fn a380_pair_hold_success(requested_w: f64, driver: Option<f64>) -> Value {
    let scalar_matches = driver.is_some_and(|value| super::sysman_power::same_power_value(value, requested_w));
    let mut entry = json!({
        "ok": true,
        "readBackEqual": scalar_matches,
        "pairVerified": true,
    });
    if let Some(driver) = driver {
        entry["driverPowerW"] = json!(driver);
        if !scalar_matches {
            entry["message"] = json!(a380_scalar_gap_message(requested_w, driver));
            // Finalize demotes ok+readBackEqual:false unless normalized. The
            // Applied chip reads ok, not the scalar. Reattach restores this
            // if finalize still rewrites it.
            entry["normalized"] = json!(true);
        }
    }
    entry
}

/// Above raw max: pair first, one best-effort V1 write, then at most one pair
/// re-apply if V1 moved Sysman. No second V1 write. Success is the final pair.
fn apply_a380_legacy_v1_companion(
    sysman: &mut dyn super::sysman_power::SysmanPower,
    requested_w: f64,
    igcl: &mut dyn A380IgclIo,
    read_driver: &mut dyn FnMut() -> Result<f64, String>,
) -> Value {
    if let Err(refusal) = super::sysman_power::a380_sysman_pair_preflight(sysman) {
        return refusal;
    }
    let pair = super::sysman_power::apply_power_pair(sysman, requested_w);
    let pair_landed = pair.get("ok") == Some(&Value::Bool(true));
    let pair_message = pair.get("message").and_then(Value::as_str).unwrap_or("");
    let pair_wrote = pair_landed || !pair_message.contains("no write was sent");
    if !pair_landed {
        let (sustained, burst) = read_a380_sysman_pair(sysman);
        return a380_pl1_pl2_failure(requested_w, None, sustained, burst, pair_wrote);
    }
    // One best-effort V1 write. out-of-range is ignored. Never call V1 again.
    let _ = igcl.write_power(requested_w);
    let (mut sustained, mut burst) = read_a380_sysman_pair(sysman);
    if !a380_pair_matches(requested_w, sustained, burst) {
        let _ = super::sysman_power::apply_power_pair(sysman, requested_w);
        (sustained, burst) = read_a380_sysman_pair(sysman);
    }
    let driver = read_driver().ok();
    if a380_pair_matches(requested_w, sustained, burst) {
        return a380_pair_hold_success(requested_w, driver);
    }
    a380_pl1_pl2_failure(requested_w, driver, sustained, burst, true)
}

/// Pair-write sustained and burst, then the route's IGCL setter.
/// Both routes succeed only when the final Sysman pair holds the request;
/// the V2 scalar remains the driver's actual readback.
fn apply_a380_w_power_companion(
    sysman: &mut dyn super::sysman_power::SysmanPower,
    requested_w: f64,
    route: A380CompanionRoute,
    igcl: &mut dyn A380IgclIo,
    read_driver: &mut dyn FnMut() -> Result<f64, String>,
) -> Value {
    if route == A380CompanionRoute::LegacyV1 {
        return apply_a380_legacy_v1_companion(sysman, requested_w, igcl, read_driver);
    }
    if let Err(refusal) = super::sysman_power::a380_sysman_pair_preflight(sysman) {
        return refusal;
    }
    let pair = super::sysman_power::apply_power_pair(sysman, requested_w);
    let pair_landed = pair.get("ok") == Some(&Value::Bool(true));
    let pair_message = pair.get("message").and_then(Value::as_str).unwrap_or("");
    let pair_wrote = pair_landed || !pair_message.contains("no write was sent");
    if !pair_landed {
        let (sustained, burst) = read_a380_sysman_pair(sysman);
        let igcl_w = igcl.read_power().ok();
        return a380_pl1_pl2_failure(requested_w, igcl_w, sustained, burst, pair_wrote);
    }
    let _ = igcl.write_power(requested_w);
    let (sustained, burst) = read_a380_sysman_pair(sysman);
    let igcl_w = igcl.read_power().ok();
    if a380_pair_matches(requested_w, sustained, burst) {
        let mut entry = a380_pair_hold_success(requested_w, igcl_w);
        if let Some(driver) = igcl_w.filter(|value| super::sysman_power::same_power_value(*value, requested_w)) {
            entry["readBackValue"] = json!(driver);
        }
        return entry;
    }
    a380_pl1_pl2_failure(requested_w, igcl_w, sustained, burst, true)
}

pub(crate) fn verified_a380_power_watts(entry: &Value) -> Option<f64> {
    if entry.get("ok") == Some(&Value::Bool(true))
        && entry.get("readBackEqual") == Some(&Value::Bool(true))
    {
        entry.get("readBackValue").and_then(Value::as_f64)
    } else {
        None
    }
}

/// Value written to `state.powerLimitW`. Prefer the V2 getter so Driver/In
/// sync is never the requested watts when the scalar stayed lower.
pub(crate) fn a380_state_power_watts(entry: &Value) -> Option<f64> {
    if entry.get("ok") != Some(&Value::Bool(true)) { return None; }
    if let Some(driver) = entry.get("driverPowerW").and_then(Value::as_f64) {
        return Some(driver);
    }
    verified_a380_power_watts(entry)
}

pub(crate) fn reattach_a380_power_message(result: &mut Value, entry: &Value) {
    let success = entry.get("ok") == Some(&Value::Bool(true));
    {
        let Some(per) = result.get_mut("perControl").and_then(Value::as_object_mut).and_then(|map| map.get_mut("powerLimitW")) else { return; };
        let Some(map) = per.as_object_mut() else { return; };
        if success {
            map.insert("ok".into(), json!(true));
            if let Some(equal) = entry.get("readBackEqual") {
                map.insert("readBackEqual".into(), equal.clone());
            }
            if let Some(message) = entry.get("message").and_then(Value::as_str) {
                map.insert("message".into(), json!(message));
            }
            if let Some(driver) = entry.get("driverPowerW") {
                map.insert("driverPowerW".into(), driver.clone());
            }
            if entry.get("normalized") == Some(&Value::Bool(true)) {
                map.insert("normalized".into(), json!(true));
            }
            map.remove("errorCode");
        } else if let Some(message) = entry.get("message").and_then(Value::as_str) {
            map.insert("message".into(), json!(message));
            map.insert("ok".into(), json!(false));
            map.insert("readBackEqual".into(), json!(false));
            if let Some(code) = entry.get("errorCode") {
                map.insert("errorCode".into(), code.clone());
            }
            if let Some(flag) = entry.get("stateMayHaveChanged") {
                map.insert("stateMayHaveChanged".into(), flag.clone());
            }
        }
    }
    if success {
        if let Some(per_control) = result.get("perControl").and_then(Value::as_object) {
            let ok = per_control.values().all(|item| item.get("ok") == Some(&Value::Bool(true)));
            result["ok"] = json!(ok);
        }
    }
}

fn merge_a380_companion(applied: &mut Value, entry: &Value) {
    let mut wrapped = json!({"ok": true, "perControl": {"powerLimitW": entry}});
    if entry.get("ok") != Some(&Value::Bool(true)) {
        wrapped["ok"] = json!(false);
    }
    merge_per_control(applied, &wrapped);
}

fn a380_sysman_bdf(identity: &super::gpu_apply_identity::ApplyIdentity) -> super::sysman::Bdf {
    super::sysman::Bdf {
        domain: 0,
        bus: identity.bus,
        device: identity.slot,
        function: identity.function,
    }
}

fn a380_sysman_preflight_for_identity(
    identity: &super::gpu_apply_identity::ApplyIdentity,
) -> Result<(), Value> {
    let mut session = super::sysman::SysmanSession::load().map_err(|error| a380_power_refusal(
        format!("Sysman sustainedW and burstW could not be read ({error}); no write was sent"),
        "io-failed",
    ))?;
    let Some(mut device) = session.device(a380_sysman_bdf(identity)) else {
        return Err(a380_power_refusal(
            "Sysman power domain is missing; sustainedW and burstW were not read; no write was sent",
            "unavailable",
        ));
    };
    super::sysman_power::a380_sysman_pair_preflight(&mut device).map(|_| ())
}

fn apply_a380_companion_on_device(
    identity: &super::gpu_apply_identity::ApplyIdentity,
    watts: f64,
    route: A380CompanionRoute,
    igcl: &mut dyn A380IgclIo,
    read_driver: &mut dyn FnMut() -> Result<f64, String>,
) -> Value {
    let mut session = match super::sysman::SysmanSession::load() {
        Ok(session) => session,
        Err(error) => return a380_power_refusal(
            format!("Sysman sustainedW and burstW could not be read ({error}); no write was sent"),
            "io-failed",
        ),
    };
    let Some(mut device) = session.device(a380_sysman_bdf(identity)) else {
        return a380_power_refusal(
            "Sysman power domain is missing; sustainedW and burstW were not read; no write was sent",
            "unavailable",
        );
    };
    apply_a380_w_power_companion(&mut device, watts, route, igcl, read_driver)
}

struct A380V1PowerIo<'a> {
    io: &'a mut dyn LegacyTargetIo,
    index: usize,
    target_valid: bool,
}

impl A380IgclIo for A380V1PowerIo<'_> {
    fn write_power(&mut self, watts: f64) -> Value {
        let dispatch = dispatch_legacy_targets(self.io, self.index, &[("powerLimitW", watts)], Some("powerLimitW"));
        self.index = dispatch.current_index;
        self.target_valid = dispatch.target_valid;
        dispatch.result["perControl"]["powerLimitW"].clone()
    }
    fn read_power(&mut self) -> Result<f64, String> {
        Err("A380 V1 companion reads the V2 scalar instead".into())
    }
}

struct A380V2PowerIo<'a> {
    backend: &'a mut dyn super::gpu_apply::ScalarBackend,
    units: super::gpu_apply::ScalarUnits,
    caps: &'a Value,
}

impl A380IgclIo for A380V2PowerIo<'_> {
    fn write_power(&mut self, watts: f64) -> Value {
        let applied = super::gpu_apply::apply_scalars(
            &json!({"powerLimitW": watts}),
            self.caps,
            &self.units,
            self.backend,
            true,
        );
        applied.get("perControl").and_then(|per| per.get("powerLimitW")).cloned().unwrap_or_else(|| {
            a380_power_refusal("A380 V2 power setter did not return a power result", "io-failed")
        })
    }
    fn read_power(&mut self) -> Result<f64, String> {
        let raw = self.backend.get_scalar(super::gpu_apply::ScalarControl::PowerLimit)
            .map_err(|code| format!("0x{code:08x}"))?;
        Ok(super::gpu_units::igcl_to_canonical(raw, f64::from(self.units.power_limit)))
    }
}

pub(crate) enum A380StockIgclRoute {
    DriverStore,
    LegacyV1,
}

pub(crate) fn a380_stock_igcl_route(raw_max_w: f64, default_w: f64) -> Result<A380StockIgclRoute, String> {
    if !raw_max_w.is_finite() || !default_w.is_finite() {
        return Err("A380 stock IGCL Default or raw max is not finite; no power write was sent".into());
    }
    if default_w <= raw_max_w {
        Ok(A380StockIgclRoute::DriverStore)
    } else if default_w <= 75.0 {
        Ok(A380StockIgclRoute::LegacyV1)
    } else {
        Err("A380 stock IGCL Default is above the 75 W policy; no extended power write was sent".into())
    }
}

/// The v0 condition `unique_index_for_identity` reports as a PCI fallback:
/// every enumerated BDF is 0,0,0 and exactly one vendor/device row matches.
pub(crate) fn a380_v0_rows_use_pci_fallback(
    rows: &[(u32, u32, u32, u32, u32)],
    vendor: u32,
    device: u32,
) -> bool {
    !rows.is_empty()
        && rows.iter().all(|row| (row.2, row.3, row.4) == (0, 0, 0))
        && rows.iter().filter(|row| row.0 == vendor && row.1 == device).count() == 1
}

/// Setter index for an A380 stock V1 restore. A PCI-only fallback, a failed
/// v0 bind, or a failed full-domain proof returns before any setter. The
/// index is the resolver's handle, never the v0 fallback index.
pub(crate) fn a380_stock_v1_setter_index(
    unique_bind: Result<(usize, bool), String>,
    full_proof: Result<super::legacy_igcl::A380IdentityProof, super::legacy_igcl::A380IdentityRefusal>,
) -> Result<usize, String> {
    let (_v0_index, pci_fallback) = unique_bind
        .map_err(|error| format!("{error}; no power write was sent"))?;
    if pci_fallback {
        return Err("A380 stock V1 restore refused a PCI-only fallback handle; no power write was sent".into());
    }
    match full_proof {
        Ok(proof) => Ok(proof.index()),
        Err(refusal) => Err(format!(
            "A380 stock V1 identity proof failed ({}); no power write was sent",
            refusal.message
        )),
    }
}

/// Sysman pair write then one IGCL write. A LegacyV1 route requires a proved
/// setter index first; a refused proof returns before either setter.
pub(crate) fn restore_a380_stock_power_if_v1_proved(
    sysman: &mut dyn super::sysman_power::SysmanPower,
    raw_max_w: f64,
    stock: &super::tuning_recovery::A380StockPowerRestore,
    v1_index: Option<Result<usize, String>>,
    mut write_igcl: impl FnMut(A380StockIgclRoute, f64) -> Result<(), String>,
) -> Result<(), String> {
    let route = a380_stock_igcl_route(raw_max_w, stock.igcl_default_w)?;
    if matches!(route, A380StockIgclRoute::LegacyV1) {
        let _index = v1_index.ok_or_else(|| {
            "A380 stock V1 identity was not proved; no power write was sent".to_owned()
        })??;
    }
    let pair = super::sysman_power::restore_captured_power_pair(sysman, stock.sustained_w, stock.burst_w);
    if pair.get("ok") != Some(&Value::Bool(true)) {
        let message = pair.get("message").and_then(Value::as_str).unwrap_or("Sysman stock pair was not restored");
        return Err(message.to_owned());
    }
    write_igcl(route, stock.igcl_default_w)
}

pub(crate) fn restore_a380_stock_power_with(
    sysman: &mut dyn super::sysman_power::SysmanPower,
    raw_max_w: f64,
    stock: &super::tuning_recovery::A380StockPowerRestore,
    write_igcl: impl FnMut(A380StockIgclRoute, f64) -> Result<(), String>,
) -> Result<(), String> {
    let route = a380_stock_igcl_route(raw_max_w, stock.igcl_default_w)?;
    let v1_index = matches!(route, A380StockIgclRoute::LegacyV1).then(|| Ok(0));
    restore_a380_stock_power_if_v1_proved(sysman, raw_max_w, stock, v1_index, write_igcl)
}

pub fn read_a380_power_pair_for_target(
    target: &Value,
) -> Result<Option<super::tuning_recovery::A380PowerPair>, String> {
    let identity = super::gpu_apply_identity::identity_from_row(target)
        .map_err(|error| format!("A380 power pair: {error}"))?;
    if identity.device != 0x56a5 { return Ok(None); }
    let mut session = super::sysman::SysmanSession::load()
        .map_err(|error| format!("sustainedW and burstW could not be read: {error}"))?;
    let Some(mut device) = session.device(a380_sysman_bdf(&identity)) else {
        return Err("sustainedW and burstW could not be read: Sysman power domain is missing".into());
    };
    match super::sysman_power::SysmanPower::read_limits(&mut device) {
        Ok(limits) => Ok(Some(super::tuning_recovery::A380PowerPair {
            sustained_w: limits.sustained_w,
            burst_w: limits.burst_w,
        })),
        Err(code) => Err(format!("sustainedW and burstW could not be read (0x{code:08x})")),
    }
}

pub fn restore_a380_stock_power_for_target(
    target: &Value,
    stock: &super::tuning_recovery::A380StockPowerRestore,
) -> Result<(), String> {
    let identity = super::gpu_apply_identity::identity_from_row(target)
        .map_err(|error| format!("A380 stock power: {error}"))?;
    let path = super::gpu_devices::locate_dll()
        .ok_or_else(|| "A380 stock power: Intel graphics runtime was not found".to_owned())?;
    let mut session = super::sysman::SysmanSession::load()
        .map_err(|error| format!("sustainedW and burstW could not be read: {error}"))?;
    let Some(mut device) = session.device(a380_sysman_bdf(&identity)) else {
        return Err("Sysman power domain is missing; sustainedW and burstW were not read; no write was sent".into());
    };
    let (mut igcl, raw_index, _) = super::gpu_capabilities::open_for_identity(&path, &identity)?;
    let prepared = (|| -> Result<_, String> {
        let snapshot = igcl.controls_snapshot(raw_index).map_err(|error| error.to_string())?;
        let ranges = super::gpu_capabilities::raw_limit_ranges(&snapshot);
        let raw_max = ranges.get("powerLimitW").and_then(|range| range.get("max")).and_then(Value::as_f64)
            .ok_or_else(|| "A380 raw power max could not be read; no IGCL write was sent".to_owned())?;
        let units = super::gpu_apply::ScalarUnits::from_oc(&snapshot.oc);
        let caps = json!({
            "controls": {"powerLimit": true},
            "ranges": {"powerLimitW": ranges.get("powerLimitW").cloned().unwrap_or(Value::Null)},
        });
        let route = a380_stock_igcl_route(raw_max, stock.igcl_default_w)?;
        let mut legacy = None;
        let v1_index = if matches!(route, A380StockIgclRoute::LegacyV1) {
            let legacy_path = super::legacy_igcl::locate_dll().ok_or_else(|| {
                "The bundled V1 runtime is unavailable for the A380 stock power restore; no power write was sent".to_owned()
            })?;
            let mut loaded = super::legacy_igcl::LegacyIgcl::load(&legacy_path)?;
            // v0 enumeration from LegacyIgcl::load, before complete_observations.
            // A zero-BDF PCI fallback is refused here, before any setter.
            let unique = loaded.unique_index_for_identity(&identity);
            let proof = if matches!(unique, Ok((_, false))) {
                let observations = loaded.complete_observations()
                    .map_err(|error| format!("{error}; no power write was sent"))?;
                let v2 = super::gpu_capabilities::a380_v2_evidence(&path, &identity)
                    .map_err(|error| format!("{error}; no power write was sent"))?;
                let pnp = a380_pnp_evidence(&identity);
                super::legacy_igcl::resolve_a380_identity(
                    &identity, &v2, &observations, true, Some(pnp),
                    super::legacy_igcl::LuidPolicy::NotRequested,
                )
            } else {
                Err(super::legacy_igcl::A380IdentityRefusal {
                    stage: super::legacy_igcl::A380RefusalStage::V1Pci,
                    message: "PCI-only or missing v0 bind is not a stock V1 handle".into(),
                })
            };
            let index = a380_stock_v1_setter_index(unique, proof)?;
            legacy = Some(loaded);
            Some(Ok(index))
        } else {
            None
        };
        Ok((route, units, caps, legacy, v1_index, raw_max))
    })();
    let (route, units, caps, mut legacy, v1_index, raw_max) = match prepared {
        Ok(ready) => ready,
        Err(error) => { let _ = igcl.close(); return Err(error); }
    };
    let proved_v1_index = v1_index.as_ref().and_then(|result| result.as_ref().ok().copied());
    let write = restore_a380_stock_power_if_v1_proved(
        &mut device, raw_max, stock, v1_index, |route, watts| {
            match route {
                A380StockIgclRoute::DriverStore => {
                    let Some(mut backend) = igcl.scalar_backend(raw_index) else {
                        return Err("A380 V2 power setter is unavailable; no IGCL write was sent".into());
                    };
                    let applied = super::gpu_apply::apply_scalars(
                        &json!({"powerLimitW": watts}),
                        &caps, &units, &mut backend, true,
                    );
                    if applied.get("perControl").and_then(|per| per.get("powerLimitW")).and_then(|entry| entry.get("ok")) == Some(&Value::Bool(true)) {
                        Ok(())
                    } else {
                        Err("A380 V2 stock power write was not verified; no further IGCL write was sent".into())
                    }
                }
                A380StockIgclRoute::LegacyV1 => {
                    let Some(loaded) = legacy.as_mut() else {
                        return Err("A380 stock V1 runtime was not proved; no power write was sent".into());
                    };
                    let index = proved_v1_index
                        .ok_or_else(|| "A380 stock V1 index was not proved; no power write was sent".to_owned())?;
                    let verdict = super::legacy_igcl::apply_a380_exception_power(loaded, index, watts);
                    if verdict.get("ok") == Some(&Value::Bool(true)) {
                        Ok(())
                    } else {
                        Err("A380 V1 stock power write was not verified; no further IGCL write was sent".into())
                    }
                }
            }
        },
    );
    let _ = igcl.close();
    write
}

fn gated_sysman_voltage_clear(
    backend: &mut dyn super::sysman_voltage::SysmanVoltage,
    waiver: bool,
    panther_lake: bool,
) -> Value {
    if panther_lake { return panther_lake_held(); }
    super::sysman_voltage::clear_voltage_offset(backend, waiver)
}

fn a380_power_refusal(message: impl Into<String>, error_code: &str) -> Value {
    json!({
        "ok": false, "errorCode": error_code, "stage": "preflight", "readBackEqual": false,
        "message": message.into(),
    })
}

/// Complete SetupAPI evidence for the A380 count fallback. An unavailable
/// snapshot stays `Unavailable`; a complete snapshot counts every devnode at
/// the target BDF (any vendor/device) without exposing the inventory.
fn a380_pnp_evidence(expected: &super::gpu_apply_identity::ApplyIdentity)
    -> super::legacy_igcl::PnpEvidence {
    match super::os_gpu_inventory::enumerate_for_alias_validation() {
        Ok(adapters) => {
            let target_bdf_matches = adapters.iter().filter(|adapter| {
                adapter.bdf.is_some_and(|(bus, device, function)| {
                    bus == expected.bus && device == expected.slot && function == expected.function
                })
            }).count();
            super::legacy_igcl::PnpEvidence::Complete { target_bdf_matches }
        }
        Err(_) => super::legacy_igcl::PnpEvidence::Unavailable,
    }
}

/// Categorical refusal reply for the pure A380 identity resolver. Messages
/// never contain raw ids, BDFs or LUID values.
fn a380_identity_refusal_reply(
    dll_path: &std::path::Path,
    identity: &super::gpu_apply_identity::ApplyIdentity,
    refusal: &super::legacy_igcl::A380IdentityRefusal,
) -> Option<Result<Value, String>> {
    let (message, error_code) = match refusal.stage {
        super::legacy_igcl::A380RefusalStage::V2Pci => (
            format!("A380 full-domain PCI identity is unavailable: {}. No settings were written.", refusal.message),
            "pci-identity-unavailable",
        ),
        super::legacy_igcl::A380RefusalStage::V1Pci => (
            format!("A380 V1 full-domain identity proof failed: {}. No settings were written.", refusal.message),
            "stale-target",
        ),
        super::legacy_igcl::A380RefusalStage::V1Fallback => (
            format!("A380 V1 identity fallback refused: {}. No settings were written.", refusal.message),
            "stale-target",
        ),
    };
    a380_power_preflight_reply(dll_path, identity, message, error_code)
}

/// Inputs for the debug-only A380 identity diagnostic report. Every field
/// is categorical or already-canonicalized evidence; the report never
/// serializes raw vendor/device ids, BDFs, LUID values or an inventory dump.
#[derive(Clone)]
pub(crate) struct A380DiagnosticInput {
    pub(crate) expected: super::gpu_apply_identity::ApplyIdentity,
    pub(crate) v2_target_vendor_device: bool,
    pub(crate) v2: super::legacy_igcl::V2PciEvidence,
    pub(crate) v1: Vec<super::legacy_igcl::LegacyPciObservation>,
    pub(crate) v1_statuses: Vec<super::legacy_igcl::PciStatusClass>,
    pub(crate) v1_enumeration_complete: bool,
    pub(crate) pnp: Option<super::legacy_igcl::PnpEvidence>,
    pub(crate) luid_probe: Option<Vec<super::legacy_igcl::LegacyPciObservation>>,
    pub(crate) luid_probe_complete: bool,
}

fn bdf_tuple(bdf: super::igcl_read_only::AdapterBdf) -> (u32, u32, u32) {
    (u32::from(bdf.bus), u32::from(bdf.device), u32::from(bdf.function))
}

/// Pure categorical report builder. No setter, waiver or acquisition runs
/// here; the production simulation re-runs the same pure resolver with the
/// production (no LUID probe) policy.
pub(crate) fn a380_identity_diagnostic_report(input: &A380DiagnosticInput) -> Value {
    use super::legacy_igcl::{A380IdentityRefusal, A380RefusalStage, LuidPolicy, PciStatusClass, PnpEvidence};
    let expected = &input.expected;
    let target_bdf = (expected.bus, expected.slot, expected.function);
    let is_target = |row: &super::legacy_igcl::LegacyPciObservation| {
        row.pci_vendor_id == expected.vendor && row.pci_device_id == expected.device
    };
    let v1_handles: Vec<Value> = input.v1.iter().enumerate().map(|(index, row)| {
        let status = input.v1_statuses.get(index).copied().unwrap_or(PciStatusClass::Error);
        json!({
            "targetVendorDevice": is_target(row),
            "pciStatus": status.as_str(),
        })
    }).collect();

    let v2_target_bdf_known = matches!(input.v2.target,
        super::igcl_read_only::PciAddressObservation::Known(_));
    let v2_target_bdf_matches = matches!(input.v2.target,
        super::igcl_read_only::PciAddressObservation::Known(address)
            if address.matches_apply_identity(expected));
    let v2_target_rows = input.v2.rows.iter()
        .filter(|row| row.pci_vendor_id == expected.vendor && row.pci_device_id == expected.device)
        .collect::<Vec<_>>();
    let v2_bdf_rows = input.v2.rows.iter()
        .filter(|row| row.bdf.is_some_and(|bdf| bdf_tuple(bdf) == target_bdf))
        .collect::<Vec<_>>();
    let v2_target_bdf_unique = v2_bdf_rows.len() == 1
        && v2_bdf_rows[0].pci_vendor_id == expected.vendor
        && v2_bdf_rows[0].pci_device_id == expected.device;
    let v2_target_vendor_device_unique = v2_target_rows.iter()
        .filter(|row| row.bdf.is_some_and(|bdf| bdf_tuple(bdf) == target_bdf))
        .count() == 1
        && v2_target_rows.iter().all(|row| row.bdf.is_some());
    let v2_luid_values = v2_target_rows.iter().filter_map(|row| row.luid.as_deref()).collect::<Vec<_>>();
    let v2_luid_present = !v2_luid_values.is_empty();
    let v2_luid_complete = !v2_target_rows.is_empty() && v2_target_rows.iter().all(|row| row.luid.is_some());
    let v2_luid_unique = v2_luid_complete && v2_luid_values.iter().all(|value| *value == v2_luid_values[0]);
    let v2_luid_matches = v2_luid_unique && expected.luid.as_deref() == Some(v2_luid_values[0]);
    let v2 = json!({
        "targetVendorDevice": input.v2_target_vendor_device,
        "targetBdfKnown": v2_target_bdf_known,
        "targetBdfMatchesApplyIdentity": v2_target_bdf_matches,
        "targetVendorDeviceUnique": v2_target_vendor_device_unique,
        "targetBdfUnique": v2_target_bdf_unique,
        "targetLuidPresent": v2_luid_present,
        "targetLuidUnique": v2_luid_unique,
        "targetLuidMatchesTarget": v2_luid_matches,
    });

    let (pnp_available, pnp_bdf_unique) = match input.pnp {
        Some(PnpEvidence::Complete { target_bdf_matches }) => (true, target_bdf_matches == 1),
        _ => (false, false),
    };
    let pnp = json!({"available": pnp_available, "bdfUnique": pnp_bdf_unique});

    let production = if input.v1_statuses.iter().any(|status| *status == PciStatusClass::Error) {
        Err(A380IdentityRefusal {
            stage: A380RefusalStage::V1Pci,
            message: "ctlPciGetProperties was unavailable or failed for a legacy adapter".into(),
        })
    } else {
        super::legacy_igcl::resolve_a380_identity(
            expected, &input.v2, &input.v1, input.v1_enumeration_complete,
            input.pnp, LuidPolicy::NotRequested,
        )
    };
    let production = match production {
        Ok(proof) => json!({
            "result": proof.basis(),
            "basis": proof.basis(),
            "refusalStage": Value::Null,
        }),
        Err(refusal) => json!({
            "result": "refused",
            "basis": Value::Null,
            "refusalStage": refusal.stage.as_str(),
        }),
    };

    let luid_probe = match input.luid_probe.as_deref() {
        None => json!({
            "requested": false, "observed": false, "targetVendorDeviceUnique": false,
            "complete": false, "uniqueMatch": false, "candidate": false, "countBlocked": false,
        }),
        Some(rows) => {
            let target_rows = rows.iter()
                .filter(|row| row.pci_vendor_id == expected.vendor && row.pci_device_id == expected.device)
                .collect::<Vec<_>>();
            let observed = rows.iter().any(|row| row.luid.is_some());
            let complete = input.luid_probe_complete && !target_rows.is_empty()
                && target_rows.iter().all(|row| row.luid.is_some());
            let unique_target = target_rows.len() == 1;
            let unique_match = if let Some(expected_luid) = expected.luid.as_deref() {
                complete
                    && target_rows.iter().all(|row| row.luid.as_deref() == Some(expected_luid))
                    && rows.iter().filter(|row| row.luid.as_deref() == Some(expected_luid)).count() == 1
            } else { false };
            json!({
                "requested": true,
                "observed": observed,
                "targetVendorDeviceUnique": unique_target,
                "complete": complete,
                "uniqueMatch": unique_match,
                "candidate": observed && complete && unique_match,
                "countBlocked": observed,
            })
        }
    };

    json!({
        "kind": "a380-identity-diagnostic",
        "v1Handles": v1_handles,
        "v2": v2,
        "pnp": pnp,
        "production": production,
        "luidProbe": luid_probe,
    })
}

fn a380_identity_diagnostic_empty() -> Value {
    let input = A380DiagnosticInput {
        expected: super::gpu_apply_identity::ApplyIdentity {
            device_key: String::new(), vendor: 0, device: 0, bus: 0, slot: 0, function: 0, luid: None,
        },
        v2_target_vendor_device: false,
        v2: super::legacy_igcl::V2PciEvidence {
            target: super::igcl_read_only::PciAddressObservation::Unsupported,
            rows: Vec::new(),
        },
        v1: Vec::new(), v1_statuses: Vec::new(), v1_enumeration_complete: false,
        pnp: None, luid_probe: None, luid_probe_complete: false,
    };
    a380_identity_diagnostic_report(&input)
}

/// Debug-only read-only A380 identity diagnostic. It never acquires apply
/// locks and never calls a waiver or setter; it writes one categorical JSON
/// report and returns, and the caller exits before single-instance/profile/
/// boot/Tauri startup.
pub fn a380_identity_diagnostic() -> Value {
    let devices = super::gpu_devices::list_devices_merged();
    let mut expected = None;
    if let Some(rows) = devices.as_array() {
        let matches = rows.iter().filter(|row| {
            row["pciVendorId"].as_str() == Some("0x00008086")
                && row["pciDeviceId"].as_str() == Some("0x000056a5")
        }).collect::<Vec<_>>();
        if matches.len() == 1 {
            expected = super::gpu_apply_identity::identity_from_row(matches[0]).ok();
        }
    }
    let Some(expected) = expected else { return a380_identity_diagnostic_empty(); };
    let Some(path) = super::gpu_devices::locate_dll() else {
        return a380_identity_diagnostic_empty();
    };
    let mut opened = match super::gpu_capabilities::open_a380_v2_identity(&path, &expected) {
        Ok(opened) => opened,
        Err(_) => return a380_identity_diagnostic_empty(),
    };
    let vendor = format!("0x{:08x}", expected.vendor);
    let device = format!("0x{:08x}", expected.device);
    let v2_target_vendor_device = opened.device["pciVendorId"].as_str() == Some(vendor.as_str())
        && opened.device["pciDeviceId"].as_str() == Some(device.as_str());
    let _ = opened.igcl.close();
    let v2 = opened.evidence;
    let pnp = Some(a380_pnp_evidence(&expected));
    let mut v1 = Vec::new();
    let mut v1_statuses = Vec::new();
    let mut v1_enumeration_complete = false;
    let mut luid_probe = None;
    let mut luid_probe_complete = false;
    if let Some(legacy_path) = super::legacy_igcl::locate_dll() {
        if let Ok(mut legacy) = super::legacy_igcl::LegacyIgcl::load(&legacy_path) {
            let scan = legacy.diagnostic_scan(super::legacy_igcl::LuidPolicy::NotRequested);
            v1 = scan.observations;
            v1_statuses = scan.statuses;
            v1_enumeration_complete = scan.complete;
            let probe = legacy.diagnostic_scan(super::legacy_igcl::LuidPolicy::DiagnosticProbe);
            luid_probe_complete = probe.complete;
            luid_probe = Some(probe.observations);
        }
    }
    let input = A380DiagnosticInput {
        expected,
        v2_target_vendor_device,
        v2,
        v1,
        v1_statuses,
        v1_enumeration_complete,
        pnp,
        luid_probe,
        luid_probe_complete,
    };
    a380_identity_diagnostic_report(&input)
}

fn a380_power_preflight_reply(
    dll_path: &std::path::Path,
    identity: &super::gpu_apply_identity::ApplyIdentity,
    message: impl Into<String>,
    error_code: &str,
) -> Option<Result<Value, String>> {
    let state = super::gpu_capabilities::current_settings_for_identity(dll_path, identity)
        .ok().unwrap_or(Value::Null);
    Some(encode_json(&json!({
        "result":{"ok":false,"perControl":{"powerLimitW":a380_power_refusal(message,error_code)}},
        "state":state,
    })))
}

fn gated_legacy_extended_apply(
    backend: &mut dyn super::legacy_igcl::LegacyBackend,
    key: &str,
    index: usize,
    value: f64,
    panther_lake: bool,
    delayed_verify_ms: u64,
) -> Value {
    if panther_lake { return panther_lake_held(); }
    if key == "powerLimitW" {
        super::legacy_igcl::apply_extended_power(backend, index, value, delayed_verify_ms)
    } else {
        super::legacy_igcl::apply_extended_temp(backend, index, value, delayed_verify_ms)
    }
}

/// The production legacy loop IO: one real LegacyIgcl handle, rebound by the
/// dispatcher when the A380 exception re-enumerates it.
struct NativeLegacyTargetIo<'a> {
    legacy: &'a mut super::legacy_igcl::LegacyIgcl,
    expected: &'a super::gpu_apply_identity::ApplyIdentity,
    proof: Option<super::legacy_igcl::A380IdentityProof>,
    refreshed_observations: Vec<super::legacy_igcl::LegacyPciObservation>,
    stored_mode: &'a str,
    waiver: bool,
    before_range: Option<&'a Value>,
    dll_path: &'a std::path::Path,
    device_id: u64,
    store: &'a NativeStore,
    leased_temperature: bool,
    attempted_temperature: &'a mut Option<f64>,
}

impl LegacyTargetIo for NativeLegacyTargetIo<'_> {
    fn refresh_exact(&mut self) -> Result<usize, String> {
        let accepted = self.proof.expect("A380 V1 exception has an accepted identity proof");
        let v2 = super::gpu_capabilities::a380_v2_evidence(self.dll_path, self.expected)
            .map_err(|error| format!("fresh A380 V2 evidence is unavailable: {error}"))?;
        let observations = self.legacy.complete_observations()
            .map_err(|error| format!("fresh A380 V1 observations are unavailable: {error}"))?;
        let pnp = a380_pnp_evidence(self.expected);
        let fresh = super::legacy_igcl::resolve_a380_identity(
            self.expected, &v2, &observations, true, Some(pnp),
            super::legacy_igcl::LuidPolicy::NotRequested,
        ).map_err(|refusal| format!(
            "A380 V1 identity resolution failed ({}): {}", refusal.stage.as_str(), refusal.message,
        ))?;
        if !fresh.same_proof(accepted) {
            return Err("The A380 V1 identity proof changed before the V1 setter; no power setter was called.".into());
        }
        self.refreshed_observations = observations;
        Ok(fresh.index())
    }

    fn waiver(&mut self, index: usize) -> Result<(), String> {
        self.legacy.apply_waiver(index)
    }

    fn write(&mut self, index: usize, key: &'static str, value: f64) -> Value {
        if key == "powerLimitW" && self.proof.is_some() {
            let accepted = self.proof.expect("A380 V1 exception has an accepted identity proof");
            let expected_full = accepted.full();
            let before_range = self.before_range.expect("A380 V1 power has its raw DriverStore witness");
            apply_a380_exception_power_with(
                self.legacy, self.expected, &expected_full, self.stored_mode, self.waiver, Some(true),
                before_range, value,
                |expected_identity| {
                    validate_apply_target(self.dll_path, self.device_id, expected_identity)?;
                    let fresh_identity = refusal_cache_identity_for_device_id(self.dll_path, self.device_id)?;
                    let mut opened = super::gpu_capabilities::open_a380_v2_identity(
                        self.dll_path, &fresh_identity,
                    )?;
                    let snapshot = match opened.igcl.controls_snapshot(opened.raw_index) {
                        Ok(snapshot) => snapshot,
                        Err(error) => { let _ = opened.igcl.close(); return Err(error.to_string()); }
                    };
                    let fresh_range = super::gpu_capabilities::raw_limit_ranges(&snapshot)
                        .get("powerLimitW").cloned();
                    let fresh_evidence = opened.evidence;
                    let _ = opened.igcl.close();
                    let fresh_range = fresh_range
                        .ok_or_else(|| "fresh A380 DriverStore power range is unavailable".to_owned())?;
                    let pnp = a380_pnp_evidence(&fresh_identity);
                    let fresh_proof = super::legacy_igcl::resolve_a380_identity(
                        &fresh_identity, &fresh_evidence, &self.refreshed_observations, true,
                        Some(pnp), super::legacy_igcl::LuidPolicy::NotRequested,
                    ).map_err(|refusal| format!(
                        "fresh A380 identity resolution failed: {}", refusal.message,
                    ))?;
                    if !fresh_proof.same_proof(accepted) {
                        return Err("The A380 V1 identity proof changed before the V1 setter; no power setter was called.".into());
                    }
                    if fresh_proof.index() != index {
                        return Err("The A380 V1 target handle moved again before the V1 setter; no power setter was called.".into());
                    }
                    let fresh_full = fresh_proof.full();
                    let (fresh_mode, fresh_waiver) = native_mode_waiver_for_key(
                        self.store, &fresh_identity.device_key,
                    ).ok_or_else(|| "fresh A380 mode/waiver state is unavailable".to_owned())?;
                    Ok((fresh_identity, fresh_full, index, fresh_range, true, fresh_mode, fresh_waiver))
                },
            )
        } else if key == "tempLimitC" {
            let target = super::gpu_units::clamp_and_snap(value, super::gpu_units::Range {
                min: super::legacy_igcl::EXTENDED_TL_MIN_C,
                max: super::legacy_igcl::EXTENDED_TL_MAX_C,
                step: 1.0,
            });
            if self.leased_temperature { *self.attempted_temperature = Some(target); }
            let result = gated_legacy_extended_apply(
                self.legacy, key, index, target, false, super::legacy_igcl::DELAYED_VERIFY_MS,
            );
            if result.get("ok") == Some(&Value::Bool(true)) {
                remember_accepted_temperature(&self.expected.device_key, target);
            }
            result
        } else {
            gated_legacy_extended_apply(
                self.legacy, key, index, value, false, super::legacy_igcl::DELAYED_VERIFY_MS,
            )
        }
    }
}

/// One legacy apply's control loop. The adapter handle can move when the A380
/// exception re-enumerates, so every later write must take the rebound index.
pub(crate) trait LegacyTargetIo {
    /// Re-enumerate and prove the exact full-domain identity; Ok(current index).
    fn refresh_exact(&mut self) -> Result<usize, String>;
    /// Re-establish the waiver on the current handle.
    fn waiver(&mut self, index: usize) -> Result<(), String>;
    /// One control write on the proven handle.
    fn write(&mut self, index: usize, key: &'static str, value: f64) -> Value;
}

/// The legacy loop's observable result.
pub(crate) struct LegacyDispatch {
    pub(crate) result: Value,
    pub(crate) exception_power_applied: Option<f64>,
    pub(crate) current_index: usize,
    target_valid: bool,
}

/// Run every legacy control against one handle that the A380 exception may rebind
/// once. exception_control names the one control allowed above the raw V2
/// maximum. A failed refresh or waiver refuses that control and every later one;
/// there is no retry, no second refresh and no delegation.
pub(crate) fn dispatch_legacy_targets(
    io: &mut dyn LegacyTargetIo,
    initial_index: usize,
    targets: &[(&'static str, f64)],
    exception_control: Option<&'static str>,
) -> LegacyDispatch {
    dispatch_legacy_targets_with_validity(io, initial_index, targets, exception_control, true)
}

fn dispatch_legacy_targets_with_validity(
    io: &mut dyn LegacyTargetIo,
    initial_index: usize,
    targets: &[(&'static str, f64)],
    exception_control: Option<&'static str>,
    initial_valid: bool,
) -> LegacyDispatch {
    let mut current_index = initial_index;
    let mut target_valid = initial_valid;
    let mut result = json!({"ok": true, "perControl": {}});
    let mut exception_power_applied = None;
    for (key, value) in targets {
        let (key, value) = (*key, *value);
        if !target_valid {
            result["ok"] = json!(false);
            result["perControl"][key] = a380_power_refusal(
                "The A380 V1 target could not be revalidated; this control was not written.",
                "stale-target",
            );
            continue;
        }
        if exception_control == Some(key) {
            match io.refresh_exact() {
                Err(error) => {
                    target_valid = false;
                    result["ok"] = json!(false);
                    result["perControl"][key] = a380_power_refusal(
                        format!("A380 V1 full-domain identity refresh failed: {error}; no power setter was called."),
                        "stale-target",
                    );
                    continue;
                }
                Ok(index) if index != current_index => {
                    // The re-enumeration moved the target: the waiver applied
                    // earlier may belong to another handle.
                    if let Err(error) = io.waiver(index) {
                        target_valid = false;
                        result["ok"] = json!(false);
                        result["perControl"][key] = a380_power_refusal(
                            format!("A380 V1 waiver could not be re-established on the current target: {error}; no power setter was called."),
                            "stale-target",
                        );
                        continue;
                    }
                    current_index = index;
                }
                Ok(_) => {}
            }
        }
        let verdict = io.write(current_index, key, value);
        if exception_control == Some(key)
            && (verdict.get("stage").and_then(Value::as_str) == Some("preflight")
                || verdict.get("errorCode").and_then(Value::as_str) == Some("stale-target"))
        {
            target_valid = false;
        }
        if verdict.get("ok") == Some(&Value::Bool(true)) {
            if exception_control == Some(key) {
                exception_power_applied = verdict.get("readBackValue").and_then(Value::as_f64);
            }
        } else {
            result["ok"] = json!(false);
        }
        result["perControl"][key] = verdict;
    }
    LegacyDispatch { result, exception_power_applied, current_index, target_valid }
}

/// Bind the legacy setter index before any legacy waiver or write.
///
/// The A380 exception takes the full-domain proof: complete legacy enumeration
/// plus one ctlPciGetProperties query per handle, uniquely matching the already
/// proved V2 target. Every other apply keeps the historical exact-or-unique-PCI
/// selection unchanged. Diagnostics stay categorical: the resolver messages name
/// the failed proof, never raw ids, LUIDs or the inventory.
fn bind_legacy_preflight<T>(
    a380_full: Option<super::igcl_read_only::FullPciAddress>,
    identity: &super::gpu_apply_identity::ApplyIdentity,
    legacy: &mut T,
    enumerate_full: impl FnOnce(&mut T) -> Result<Vec<super::legacy_igcl::LegacyPciObservation>, String>,
    historical: impl FnOnce(&T) -> Result<(usize, bool), String>,
) -> Result<(usize, bool), String> {
    let Some(full) = a380_full else { return historical(legacy); };
    let observations = enumerate_full(legacy)?;
    super::legacy_igcl::select_legacy_full_identity(&observations, true, identity, full)
        .map(|index| (index, false))
}

/// Fakeable service seam for the single A380 V1 power exception. The first
/// policy check happens before revalidation or any setter; the fresh proof
/// returns the current physical identity, V1 index, raw V2 range and exact-
/// BDF uniqueness result immediately before the before-image and setter.
fn apply_a380_exception_power_with(
    backend: &mut dyn super::legacy_igcl::LegacyBackend,
    expected: &super::gpu_apply_identity::ApplyIdentity,
    expected_full: &super::igcl_read_only::FullPciAddress,
    stored_mode: &str,
    waiver_accepted: bool,
    initial_identity_unique: Option<bool>,
    before_range: &Value,
    requested_w: f64,
    revalidate: impl FnOnce(&super::gpu_apply_identity::ApplyIdentity)
        -> Result<(super::gpu_apply_identity::ApplyIdentity, super::igcl_read_only::FullPciAddress, usize, Value, bool, String, bool), String>,
) -> Value {
    let pci_device_id = format!("0x{:08x}", expected.device);
    let refusal = |error: String, code: &str| json!({
        "ok": false, "errorCode": code, "stage": "preflight", "readBackEqual": false,
        "message": error,
    });
    let initial_route = match super::apply_gates::a380_power_exception_route(
        Some(&pci_device_id), stored_mode, waiver_accepted,
        initial_identity_unique, Some(before_range), requested_w,
    ) {
        Ok(super::apply_gates::A380PowerRoute::LegacyV1 { ceiling_w }) => ceiling_w,
        Ok(_) => return refusal("The A380 request is not an eligible V1 power exception.".into(), "out-of-range"),
        Err(error) => { let code = error.error_code(); return refusal(error.message, code); }
    };
    let (fresh_identity, fresh_full, fresh_index, fresh_range, fresh_unique, fresh_mode, fresh_waiver) = match revalidate(expected) {
        Ok(proof) => proof,
        Err(error) => return refusal(format!("A380 target revalidation failed: {error}; no power setter was called."), "stale-target"),
    };
    if fresh_mode != stored_mode || fresh_waiver != waiver_accepted {
        return refusal("Persisted A380 Advanced/waiver authorization changed before the V1 setter; no power setter was called.".into(), "stale-target");
    }
    if let Err(error) = super::gpu_apply_identity::ensure_same_target(expected, &fresh_identity) {
        return refusal(format!("A380 target identity changed before the V1 setter: {error}; no power setter was called."), "stale-target");
    }
    if fresh_full != *expected_full || !fresh_full.matches_apply_identity(&fresh_identity) {
        return refusal("The A380 full PCI domain/BDF proof changed before the V1 setter; no power setter was called.".into(), "stale-target");
    }
    if !fresh_unique || !super::apply_gates::a380_power_witness_still_matches(before_range, &fresh_range) {
        return refusal("The A380 physical identity or raw DriverStore min/max/step witness changed before the V1 setter; no power setter was called.".into(), "stale-target");
    }
    match super::apply_gates::a380_power_exception_route(
        Some(&pci_device_id), &fresh_mode, fresh_waiver, Some(fresh_unique),
        Some(&fresh_range), requested_w,
    ) {
        Ok(super::apply_gates::A380PowerRoute::LegacyV1 { ceiling_w })
            if (ceiling_w - initial_route).abs() <= f64::EPSILON * 64.0 * ceiling_w.abs().max(1.0) => {},
        Ok(_) => return refusal("The refreshed A380 power witness no longer selects the approved V1 exception; no power setter was called.".into(), "stale-target"),
        Err(error) => return refusal(error.message, "stale-target"),
    }
    super::legacy_igcl::apply_a380_exception_power(backend, fresh_index, requested_w)
}

fn sysman_voltage_apply(
    session: &mut super::sysman::SysmanSession,
    bdf: super::sysman::Bdf,
    offset_v: f64,
    waiver: bool,
    panther_lake: bool,
) -> Value {
    if panther_lake { return panther_lake_held(); }
    let request = super::sysman_voltage::VoltageRequest {
        offset_v, target_v: None, frequency_target_mhz: None, waiver_accepted: waiver,
    };
    match session.device(bdf) {
        Some(mut device) => super::sysman_voltage::apply_voltage_offset(&mut device, request),
        None => json!({
            "ok": false, "errorCode": "unsupported",
            "message": "the requested GPU has no unique Sysman frequency-domain match",
        }),
    }
}

/// Suffix appended to a failed Sysman voltage apply after the IGCL offset was
/// already cleared and verified. A detail that already carries the
/// "driver state may have changed" warning keeps a single copy (the same
/// once-only idiom as the IGCL-clear note in src/main/apply-routing.js).
fn igcl_cleared_note(detail: &str) -> &'static str {
    if detail.to_ascii_lowercase().contains("state may have changed") {
        " The IGCL voltage offset was cleared first."
    } else {
        " The IGCL voltage offset was cleared first; driver state may have changed. Refresh before another apply."
    }
}

/// Read-before-write zero clear. A verified 0 V state is left untouched, so a
/// normal positive/no-offset apply does not require a waiver merely to clear a
/// state that is already clear.
fn sysman_voltage_clear(
    session: &mut super::sysman::SysmanSession,
    bdf: super::sysman::Bdf,
    waiver: bool,
    panther_lake: bool,
) -> Value {
    if panther_lake { return panther_lake_held(); }
    let Some(mut device) = session.device(bdf) else {
        return json!({
            "ok": false, "errorCode": "unsupported",
            "message": "the requested GPU has no unique Sysman frequency-domain match",
        });
    };
    gated_sysman_voltage_clear(&mut device, waiver, panther_lake)
}

#[cfg(test)]
fn stock_waiver(settings: &Value, device_key: &str) -> Option<bool> {
    let mode = settings["ocModes"].get(device_key).and_then(Value::as_str)
        .or_else(|| settings["ocMode"].as_str())
        .unwrap_or("stock");
    if mode != "stock" { return None; }
    Some(settings["waiverAccepted"].as_bool().unwrap_or(false))
}


const CHANGELOG_RELEASE_API: &str = "https://api.github.com/repos/YamsSE/Arc-Power/releases/latest";
const CHANGELOG_RELEASE_TAG_API: &str = "https://api.github.com/repos/YamsSE/Arc-Power/releases/tags/";
const CHANGELOG_MAX_RESPONSE_BYTES: u64 = 1024 * 1024;
const CHANGELOG_MAX_BODY_BYTES: usize = 256 * 1024;

/// Strict version from a GitHub tag: one optional trailing line terminator
/// and an optional "v" prefix normalize away, then strict x.y.z must parse.
fn changelog_version(tag: &str) -> Option<String> {
    let tag = tag.strip_suffix("\r\n")
        .or_else(|| tag.strip_suffix('\n'))
        .or_else(|| tag.strip_suffix('\r'))
        .or_else(|| tag.strip_suffix('\u{2028}'))
        .or_else(|| tag.strip_suffix('\u{2029}'))
        .unwrap_or(tag);
    let version = tag.strip_prefix('v').unwrap_or(tag);
    super::update_release::parse_strict_version(version).map(|_| version.to_owned())
}

/// Build the changelog payload from a GitHub latest-release object. An
/// invalid version or an oversized body fails the payload; an html_url
/// outside this repository nulls only that field.
pub fn changelog_payload_from_release(release: &Value) -> Option<Value> {
    let version = changelog_version(release.get("tag_name")?.as_str()?)?;
    let body = release.get("body").and_then(Value::as_str);
    if body.is_some_and(|body| body.len() > CHANGELOG_MAX_BODY_BYTES) {
        return None;
    }
    let html_url = release.get("html_url").and_then(Value::as_str)
        .filter(|url| url.starts_with("https://github.com/YamsSE/Arc-Power/"))
        .map(str::to_owned);
    Some(json!({
        "version": version,
        "name": release.get("name").and_then(Value::as_str).map(str::to_owned),
        "body": body.map(str::to_owned),
        "htmlUrl": html_url,
        "publishedAt": release.get("published_at").and_then(Value::as_str).map(str::to_owned),
    }))
}

/// Mock-only fixture; never touches the network. The version is the mock
/// runtime app version when it parses strictly, else the packaged fallback.
pub fn mock_changelog_fixture() -> Value {
    let version = changelog_version(env!("CARGO_PKG_VERSION"))
        .unwrap_or_else(|| "1.4.2".to_owned());
    json!({
        "version": version,
        "name": format!("Arc Power {version}"),
        "body": "Mock changelog body for first-launch verification.",
        "htmlUrl": format!("https://github.com/YamsSE/Arc-Power/releases/tag/v{version}"),
        "publishedAt": "2026-01-01T00:00:00Z",
    })
}

/// Real latest-release fetch mirroring the updater transport constraints:
/// 15s timeout, Arc-Power UA, GitHub Accept header, no redirects, a 1 MiB
/// response cap. Any failure resolves to None (wire null at the boundary).
fn fetch_changelog_from_url(url: &str) -> Option<Value> {
    use std::io::Read;
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(15))
        .user_agent(format!("Arc-Power/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .ok()?;
    let mut response = client.get(url)
        .header(reqwest::header::ACCEPT, "application/vnd.github.v3+json")
        .send()
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    if response.content_length().is_some_and(|length| length > CHANGELOG_MAX_RESPONSE_BYTES) {
        return None;
    }
    let mut bytes = Vec::new();
    response.take(CHANGELOG_MAX_RESPONSE_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > CHANGELOG_MAX_RESPONSE_BYTES {
        return None;
    }
    let release: Value = serde_json::from_slice(&bytes).ok()?;
    changelog_payload_from_release(&release)
}

pub fn fetch_latest_changelog() -> Option<Value> {
    fetch_changelog_from_url(CHANGELOG_RELEASE_API)
}

/// By-tag endpoint for a version/tag input, or None when it cannot be named
/// strictly (the digits-and-dots normalized form is URL-safe by construction).
pub fn changelog_by_tag_url(version: &str) -> Option<String> {
    let normalized = changelog_version(version)?;
    Some(format!("{CHANGELOG_RELEASE_TAG_API}v{normalized}"))
}

/// Fetch the release matching one exact version. The payload must name that
/// exact normalized version; any mismatch resolves to None (wire null).
pub fn fetch_changelog_by_tag(version: &str) -> Option<Value> {
    let normalized = changelog_version(version)?;
    let url = changelog_by_tag_url(&normalized)?;
    let payload = fetch_changelog_from_url(&url)?;
    if payload.get("version").and_then(Value::as_str) == Some(normalized.as_str()) {
        Some(payload)
    } else {
        None
    }
}

/// Optional version argument for changelog:latest: no payload (boot latest),
/// one version/tag string, or one {version: string} object (Settings manual).
/// Anything else is a contract error the renderer surfaces as load failure.
fn changelog_requested_version(args: &Value) -> Result<Option<String>, String> {
    let WireValue::Array(items) = decode(args)? else { return Err("Expected argument array".into()); };
    match items.as_slice() {
        [] => Ok(None),
        [WireValue::String(text)] => changelog_version(text)
            .ok_or_else(|| "changelog:latest version must be a strict version or tag".to_owned())
            .map(Some),
        [WireValue::Object(entries)] => {
            let text = entries.iter()
                .find(|(key, _)| key == "version")
                .and_then(|(_, value)| if let WireValue::String(text) = value { Some(text.as_str()) } else { None })
                .ok_or_else(|| "changelog:latest object payload must carry a version string".to_owned())?;
            changelog_version(text)
                .ok_or_else(|| "changelog:latest version must be a strict version or tag".to_owned())
                .map(Some)
        }
        _ => Err("changelog:latest expects no payload or one version".into()),
    }
}

/// The changelog channel payload: the fixture only in mock mode under the
/// RID_MOCK_CHANGELOG=1 opt-in, a real fetch otherwise, and None (zero
/// network) for default mock runs.
fn changelog_latest_payload(mock_mode: bool, requested: Option<&str>) -> Option<Value> {
    if mock_mode {
        if std::env::var("RID_MOCK_CHANGELOG").ok().as_deref() == Some("1") {
            let fixture = mock_changelog_fixture();
            // By-tag mock answers the fixture only for its own version.
            match requested {
                Some(version) if fixture.get("version").and_then(Value::as_str) != Some(version) => None,
                _ => Some(fixture),
            }
        } else {
            None
        }
    } else {
        match requested {
            Some(version) => fetch_changelog_by_tag(version),
            None => fetch_latest_changelog(),
        }
    }
}

fn no_payload(channel: &str, args: &Value) -> Result<(), String> {
    let WireValue::Array(args) = decode(args)? else { return Err("Expected argument array".into()); };
    if !args.is_empty() { return Err(format!("{channel} does not accept a payload")); }
    Ok(())
}

/// ipc-core.js's exact no-payload message (`assertNoPayload`).
fn no_payload_exact(channel: &str, args: &Value) -> Result<(), String> {
    let WireValue::Array(args) = decode(args)? else { return Err("Expected argument array".into()); };
    if !args.is_empty() { return Err(format!("{channel} takes no payload")); }
    Ok(())
}

fn wire_string(value: Option<&WireValue>) -> Option<&str> {
    match value { Some(WireValue::String(value)) => Some(value.as_str()), _ => None }
}

fn valid_intel_kind(kind: Option<&str>) -> bool { matches!(kind, Some("arc" | "pro")) }

/// Exact `validateIntelDriverDownloadIdentity` messages from ipc-core.js.
fn validate_intel_download_identity(channel: &str, kind: Option<&str>, version: Option<&str>) -> Result<(), String> {
    if !valid_intel_kind(kind) { return Err(format!("{channel}: invalid kind")); }
    if !version.is_some_and(super::intel_driver_catalog::is_full_driver_version) {
        return Err(format!("{channel}: invalid version"));
    }
    Ok(())
}

fn intel_catalog() -> Result<&'static super::intel_driver_catalog::IntelDriverCatalog, String> {
    super::intel_driver_catalog::IntelDriverCatalog::shared()
}

#[cfg(test)]
fn driver_monitor_inputs() -> (Value, Option<String>) {
    super::driver_monitor::check_seam().unwrap_or_else(|| (Value::Array(Vec::new()), None))
}

#[cfg(not(test))]
fn driver_monitor_inputs() -> (Value, Option<String>) {
    (super::gpu_devices::list_devices_merged(), super::native_system::driver_date())
}

pub(crate) fn native_json(store: &NativeStore, method: &str, args: Value) -> Result<Value, String> {
    let encoded = store.invoke(method, &encode_json(&args)?)?;
    decode(&encoded)?.into_json()
}

/// Resolve the persisted recording folder through the same Rust owner and the
/// same absolute Win32 path rules as the recording store.
pub fn recording_settings(store: &NativeStore) -> Result<Value, String> {
    let response = native_json(store, "recording-settings", json!([]))?;
    // DomainStore wraps recording replies as {result, cache}; accept the raw
    // settings object too so this remains valid if the wrapper changes.
    Ok(response.get("result").cloned().unwrap_or(response))
}

pub(crate) fn monitor_log_dir_setting(store: &NativeStore) -> Option<String> {
    let settings = native_json(store, "load-settings", json!([])).ok()?;
    super::settings::valid_monitor_log_dir(settings.get("monitorLogDir"))
}

pub fn recording_folder_path(store: &NativeStore) -> Result<String, String> {
    let settings = recording_settings(store)?;
    super::recording_paths::recording_absolute_path(settings.get("location"), "location",
        &super::recording_paths::SystemWin32Paths)
}

pub fn recording_folder_selection(store: &NativeStore, selected: Option<String>) -> Result<Value, String> {
    let settings = recording_settings(store)?;
    let Some(selected) = selected else { return Ok(json!({"canceled": true, "settings": settings})); };
    let location = super::recording_paths::recording_absolute_path(Some(&json!(selected)), "location",
        &super::recording_paths::SystemWin32Paths)?;
    std::fs::create_dir_all(&location).map_err(|error| error.to_string())?;
    Ok(json!({"canceled": false, "location": location, "settings": settings}))
}

pub fn add_game_catalog_path(store: &NativeStore, selected: &str) -> Result<Value, String> {
    let path = std::path::Path::new(selected);
    let entry = json!({
        "exePath": selected,
        "processName": path.file_name().and_then(|name| name.to_str()).unwrap_or(""),
        "displayName": path.file_stem().and_then(|name| name.to_str()).unwrap_or(""),
        "source": "manual",
    });
    store.invoke("game-add-catalog-entry", &encode_json(&json!([entry]))?)?;
    let catalog = native_json(store, "game-load-catalog", json!([]))?;
    let mut reply = catalog.as_object().cloned().unwrap_or_default();
    reply.insert("canceled".into(), json!(false));
    Ok(Value::Object(reply))
}

pub fn game_catalog_canceled(store: &NativeStore) -> Result<Value, String> {
    let catalog = native_json(store, "game-load-catalog", json!([]))?;
    let mut reply = catalog.as_object().cloned().unwrap_or_default();
    reply.insert("canceled".into(), json!(true));
    Ok(Value::Object(reply))
}

pub(super) fn overlay_defaults(settings: &Value) -> Value {
    let get = |key: &str, fallback: Value| settings.get(key).cloned().unwrap_or(fallback);
    json!({
        "position": get("overlayPosition", json!("top-left")),
        "scale": get("overlayScale", json!(1)),
        "theme": json!("classic"),
        "stats": get("overlayStats", json!([])),
        "deviceKeys": get("overlayDeviceKeys", Value::Null),
        "background": {
            "enabled": settings.get("overlayBgEnabled") == Some(&Value::Bool(true)),
            "color": get("overlayBgColor", json!("#000000")),
            "opacity": get("overlayBgOpacity", json!(0.5)),
        },
        "advancedPosition": get("advancedOverlayPosition", json!("right")),
    })
}

fn opaque_clip_id(id: &str) -> bool {
    (8..=128).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Resolve a clip only when its canonical path stays inside the canonical
/// recording root. This rejects traversal, absolute paths, non-video files and
/// symlink/junction escapes before any clipboard authority is used.
pub fn recording_clip_path(store: &NativeStore, id: &str) -> Result<String, String> {
    if !opaque_clip_id(id) { return Err("recording-clip-copy: invalid clip id".into()); }
    let response = native_json(store, "recording-clip-by-id", json!([id]))?;
    let clip = response.get("result").unwrap_or(&response);
    if clip.is_null() { return Err("recording-clip-copy: clip not found".into()); }
    let relative = clip.get("relativePath").and_then(Value::as_str)
        .filter(|path| !path.is_empty() && !std::path::Path::new(path).is_absolute())
        .ok_or("recording-clip-copy: clip path is unsafe")?;
    if super::recording_contract::safe_video_extension(&json!(relative)).is_none()
        || super::recording_contract::is_recording_temporary_artifact(&json!(relative)) {
        return Err("recording-clip-copy: clip path is unsafe".into());
    }
    let root = recording_folder_path(store)?;
    let canonical_root = std::fs::canonicalize(&root).map_err(|_| "recording-clip-copy: clip path is unsafe")?;
    let canonical = std::fs::canonicalize(std::path::Path::new(&root).join(relative))
        .map_err(|_| "recording-clip-copy: clip path is unsafe")?;
    if !canonical.is_file() { return Err("recording-clip-copy: clip path is unsafe".into()); }
    let root_text = canonical_root.to_string_lossy().to_lowercase();
    let candidate_text = canonical.to_string_lossy().to_lowercase();
    let prefix = if root_text.ends_with('\\') { root_text } else { format!("{root_text}\\") };
    if !candidate_text.starts_with(&prefix) { return Err("recording-clip-copy: clip path is unsafe".into()); }
    Ok(canonical.to_string_lossy().into_owned())
}

#[cfg(windows)]
fn window_process_names() -> Vec<String> {
    use std::ffi::c_void;
    #[link(name = "user32")]
    extern "system" {
        fn EnumWindows(callback: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32, lparam: *mut c_void) -> i32;
        fn GetWindowTextLengthW(hwnd: *mut c_void) -> i32;
        fn GetWindowTextW(hwnd: *mut c_void, text: *mut u16, max: i32) -> i32;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
        fn IsWindowVisible(hwnd: *mut c_void) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn QueryFullProcessImageNameW(process: *mut c_void, flags: u32, name: *mut u16, size: *mut u32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    unsafe extern "system" fn collect(hwnd: *mut c_void, lparam: *mut c_void) -> i32 {
        if IsWindowVisible(hwnd) == 0 { return 1; }
        let length = GetWindowTextLengthW(hwnd);
        if length <= 0 { return 1; }
        let mut title = vec![0u16; (length + 1) as usize];
        if GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32) <= 0 { return 1; }
        if String::from_utf16_lossy(&title[..length as usize]).trim().is_empty() { return 1; }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 { return 1; }
        // PROCESS_QUERY_LIMITED_INFORMATION. Elevated/protected processes
        // simply do not contribute a name, matching the filter's best effort.
        let process = OpenProcess(0x1000, 0, pid);
        if process.is_null() { return 1; }
        let mut buffer = vec![0u16; 32768];
        let mut size = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut size);
        CloseHandle(process);
        if ok == 0 { return 1; }
        if let Some(name) = std::path::Path::new(&String::from_utf16_lossy(&buffer[..size as usize]))
            .file_stem().and_then(|stem| stem.to_str()) {
            (*(lparam as *mut Vec<String>)).push(format!("{name}.exe"));
        }
        1
    }
    let mut names: Vec<String> = Vec::new();
    unsafe { EnumWindows(collect, &mut names as *mut _ as *mut c_void); }
    let mut seen = std::collections::HashSet::new();
    names.retain(|name| seen.insert(name.clone()));
    names.sort_by(|left, right| left.to_lowercase().cmp(&right.to_lowercase()));
    names
}

#[cfg(not(windows))]
fn window_process_names() -> Vec<String> { Vec::new() }

#[cfg(windows)]
fn disk_space(path: &str) -> Option<(u64, u64)> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(directory: *const u16, free_available: *mut u64, total: *mut u64, free_total: *mut u64) -> i32;
    }
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let (mut free_available, mut total, mut free_total) = (0u64, 0u64, 0u64);
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free_available, &mut total, &mut free_total) };
    (ok != 0).then_some((free_available, total))
}

#[cfg(not(windows))]
fn disk_space(_path: &str) -> Option<(u64, u64)> { None }

/// A negative Alchemist Sysman undervolt extends the V/F curve and can make
/// the IGCL frequency-offset getter report a derived positive value even
/// though the user requested none. Keep the requested offset (or the value
/// that was present before the apply) in the returned state so the derived
/// value is never shown as a core clock or captured into a profile.
fn preserve_requested_frequency_offset(
    state: &mut Option<Value>,
    requested: Option<f64>,
    pre_apply: Option<f64>,
) {
    let Some(state) = state.as_mut().filter(|value| value.is_object()) else { return; };
    let reported = requested.filter(|value| value.is_finite())
        .or(pre_apply.filter(|value| value.is_finite()));
    if let Some(reported) = reported { state["gpuFreqOffsetMhz"] = json!(reported); }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn context(store: &NativeStore) -> ServiceContext<'_> {
        ServiceContext { build_kind: BuildKind::Dev, mock_mode: false, store }
    }
    fn fixture() -> (std::path::PathBuf, NativeStore) { fixture_mode("advanced") }
fn fixture_mode(mode: &str) -> (std::path::PathBuf, NativeStore) {
    let root = std::env::temp_dir().join(format!("arc-services-test-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&root).unwrap();
    let store = NativeStore::new(root.clone(), mode).unwrap();
    (root, store)
}
    fn service(store: &NativeStore, channel: &str, payload: Value) -> Value {
        let result = invoke(channel, &encode_json(&json!([payload])).unwrap(), context(store)).unwrap().unwrap();
        decode(&result).unwrap().into_json().unwrap()
    }
    #[test]
    fn registry_catalog_carries_the_read_only_tdr_policy() {
        let catalog = registry_catalog_with_tdr_policy(
            json!({"entries":[],"states":[],"apply":{"available":true}}),
            crate::backend::stability_contract::tdr_policy_view(None));
        // Top level of the reply, so the renderer gate reads one field.
        assert_eq!(catalog["tdrPolicy"]["state"], json!("unknown"));
        assert_eq!(catalog["tdrPolicy"]["code"], json!("tdr-policy-unknown"));
        assert_eq!(catalog["tdrPolicy"]["rebootPending"], json!(false));
        // The pre-existing payload is untouched.
        assert_eq!(catalog["entries"], json!([]));
        assert_eq!(catalog["apply"]["available"], json!(true));
    }

    #[test]
    fn igcl_cleared_note_adds_the_warning_once() {
        let detail = "zesFrequencyOcSetVoltageTarget failed: ERROR_INVALID_ARGUMENT (0x78000003)";
        let note = igcl_cleared_note(detail);
        assert_eq!(note, " The IGCL voltage offset was cleared first; driver state may have changed. Refresh before another apply.");
        let combined = format!("{detail}{note}");
        assert_eq!(combined.to_ascii_lowercase().matches("state may have changed").count(), 1);
        // A message-less failure falls back to the generic detail and still
        // gains exactly one warning.
        let fallback = format!("{}{}", "Sysman voltage offset was not applied.", igcl_cleared_note("Sysman voltage offset was not applied."));
        assert_eq!(fallback.to_ascii_lowercase().matches("state may have changed").count(), 1);
    }

    #[test]
    fn igcl_cleared_note_keeps_an_existing_warning() {
        let detail = "zesFrequencyOcSetMode failed: ERROR_INVALID_ARGUMENT (0x78000003) Driver state may have changed; refresh before another apply.";
        assert_eq!(igcl_cleared_note(detail), " The IGCL voltage offset was cleared first.");
        let combined = format!("{detail}{}", igcl_cleared_note(detail));
        assert_eq!(combined.to_ascii_lowercase().matches("state may have changed").count(), 1);
        assert!(combined.ends_with(" The IGCL voltage offset was cleared first."));
    }

    #[test]
    fn panther_lake_target_uses_caps_and_identity_pci_only() {
        let identity = |vendor: u32, device: u32| super::super::gpu_apply_identity::ApplyIdentity {
            device_key: format!("pci:0x{vendor:08x}:0x{device:08x}@3:0.0"),
            vendor, device, bus: 3, slot: 0, function: 0, luid: None,
        };
        // Caps row proves PTL even when the identity row cannot (and vice versa).
        assert!(is_panther_lake_target(
            &json!({"pciDeviceId": "0x0000b080", "pciVendorId": "0x00008086"}),
            &identity(0x8086, 0xe20b)));
        assert!(is_panther_lake_target(&json!({}), &identity(0x8086, 0xb082)));
        // B580 (e20b) is not PTL by either source.
        assert!(!is_panther_lake_target(
            &json!({"pciDeviceId": "0x0000e20b", "pciVendorId": "0x00008086"}),
            &identity(0x8086, 0xe20b)));
        // A non-Intel vendor on a PTL-shaped device id is not PTL.
        assert!(!is_panther_lake_target(
            &json!({"pciDeviceId": "0x0000b080", "pciVendorId": "0x000010de"}),
            &identity(0x10de, 0xb080)));
        // The held shape is exactly the Task 6 gate shape.
        assert_eq!(panther_lake_held(), json!({
            "ok": false, "errorCode": "unsupported",
            "message": super::super::device_limits::PANTHER_LAKE_TUNING_HELD_MESSAGE,
        }));
    }

    #[test]
    fn panther_lake_held_decline_converts_only_ptl_declines() {
        // B-1: PTL early declines become the held refusal (never None); every
        // non-PTL decline keeps delegating byte-identically (None).
        assert_eq!(
            panther_lake_held_decline(true),
            Some(Err(super::super::device_limits::PANTHER_LAKE_TUNING_HELD_MESSAGE.to_owned())));
        assert_eq!(panther_lake_held_decline(false), None);
        let identity = |vendor: u32, device: u32| super::super::gpu_apply_identity::ApplyIdentity {
            device_key: format!("pci:0x{vendor:08x}:0x{device:08x}@3:0.0"),
            vendor, device, bus: 3, slot: 0, function: 0, luid: None,
        };
        assert!(is_panther_lake_identity(&identity(0x8086, 0xb080)));
        assert!(!is_panther_lake_identity(&identity(0x8086, 0xe20b)));
        assert!(!is_panther_lake_identity(&identity(0x10de, 0xb080)));
    }

    #[test]
    fn panther_lake_identity_in_args_reads_raw_proof_regardless_of_shape() {
        let ptl_row = json!({"deviceKey":"pci:0x00008086:0x0000b080@3:0.0",
            "pciVendorId":"0x00008086","pciDeviceId":"0x0000b080",
            "bdf":{"bus":3,"device":0,"function":0},"luid":"0x00000001:0x00000002"});
        // An extra option declines every native shape, but the PTL proof in
        // the raw payload must still be recognized (never delegated).
        let ptl_args = encode_json(&json!([0, {"powerLimitW":240}, {
            "expectedTarget": {"deviceKey":"pci:0x00008086:0x0000b080@3:0.0","physicalTarget":ptl_row},
            "futureOption": true}])).unwrap();
        assert!(panther_lake_identity_in_args(&ptl_args));
        let b580_args = encode_json(&json!([0, {"powerLimitW":240}, {
            "expectedTarget": apply_target("pci:0x00008086:0x0000e20b@3:0.0", 3),
            "futureOption": true}])).unwrap();
        assert!(!panther_lake_identity_in_args(&b580_args));
        let no_proof = encode_json(&json!([0, {"powerLimitW":240}])).unwrap();
        assert!(!panther_lake_identity_in_args(&no_proof));
        let bad_proof = encode_json(&json!([0, {"powerLimitW":240}, {
            "expectedTarget": {"deviceKey":"gpu-a","physicalTarget":{}}}])).unwrap();
        assert!(!panther_lake_identity_in_args(&bad_proof));
    }

    #[test]
    fn panther_lake_sysman_power_apply_is_held_with_zero_setter_calls() {
        struct FakePower {
            limits: super::super::sysman_power::PowerLimits,
            reads: usize, sets: usize,
        }
        impl super::super::sysman_power::SysmanPower for FakePower {
            fn read_limits(&mut self) -> Result<super::super::sysman_power::PowerLimits, u32> {
                self.reads += 1; Ok(self.limits)
            }
            fn set_limits(&mut self, sustained_w: f64, burst_w: f64, interval_ms: i32) -> u32 {
                self.sets += 1;
                self.limits.sustained_w = sustained_w;
                self.limits.burst_w = burst_w;
                self.limits.interval_ms = interval_ms;
                0
            }
        }
        let before = super::super::sysman_power::PowerLimits {
            sustained_enabled: 1, sustained_w: 190.0, burst_enabled: 1,
            burst_w: 205.0, peak_w: 300.0, interval_ms: 2500,
        };
        let mut ptl = FakePower { limits: before, reads: 0, sets: 0 };
        let held = gated_sysman_power_apply(&mut ptl, 320.0, true);
        assert_eq!(held, panther_lake_held());
        assert_eq!((ptl.reads, ptl.sets), (0, 0), "PTL held before any backend call");

        let mut b580 = FakePower { limits: before, reads: 0, sets: 0 };
        let applied = gated_sysman_power_apply(&mut b580, 315.0, false);
        assert_eq!(applied["ok"], json!(true));
        assert_eq!(applied["sustainedW"], json!(315.0));
        assert_eq!(b580.sets, 1, "non-PTL advanced PL still reaches the setter once");
    }

    #[test]
    fn panther_lake_sysman_voltage_clear_is_held_with_zero_setter_calls() {
        struct FakeVoltage { reads: usize, sets: usize }
        impl super::super::sysman_voltage::SysmanVoltage for FakeVoltage {
            fn read_voltage(&mut self) -> Result<super::super::sysman_voltage::VoltageReading, u32> {
                self.reads += 1;
                Ok(super::super::sysman_voltage::VoltageReading::default())
            }
            fn max_frequency_mhz(&self) -> f64 { 2400.0 }
            fn read_capabilities(&mut self) -> Option<super::super::sysman_voltage::VoltageCapabilities> { None }
            fn set_mode(&mut self, _mode: u32) -> u32 { self.sets += 1; 0 }
            fn set_frequency_target(&mut self, _mhz: f64) -> u32 { self.sets += 1; 0 }
            fn set_voltage_target(&mut self, _target: f64, _offset: f64) -> u32 { self.sets += 1; 0 }
            fn apply_waiver(&mut self) -> Option<u32> { self.sets += 1; Some(0) }
        }
        let mut ptl = FakeVoltage { reads: 0, sets: 0 };
        let held = gated_sysman_voltage_clear(&mut ptl, true, true);
        assert_eq!(held, panther_lake_held());
        assert_eq!((ptl.reads, ptl.sets), (0, 0), "PTL zero-clear held before any backend call");

        // Non-PTL: an already-clear offset still clears untouched (existing path).
        let mut b580 = FakeVoltage { reads: 0, sets: 0 };
        let cleared = gated_sysman_voltage_clear(&mut b580, false, false);
        assert_eq!(cleared, json!({"ok": true, "readBackEqual": true}));
        assert_eq!(b580.sets, 0);
    }

    #[test]
    fn panther_lake_legacy_extended_apply_is_held_with_zero_setter_calls() {
        struct FakeLegacy { power_w: f64, temp_c: f64, sets: usize }
        impl super::super::legacy_igcl::LegacyBackend for FakeLegacy {
            fn set_power_limit_mw(&mut self, _index: usize, milliwatts: f64) -> Result<(), u32> {
                self.sets += 1; self.power_w = milliwatts / 1000.0; Ok(())
            }
            fn get_power_limit_w(&mut self, _index: usize) -> Result<f64, u32> { Ok(self.power_w) }
            fn set_temp_limit_c(&mut self, _index: usize, celsius: f64) -> Result<(), u32> {
                self.sets += 1; self.temp_c = celsius; Ok(())
            }
            fn get_temp_limit_c(&mut self, _index: usize) -> Result<f64, u32> { Ok(self.temp_c) }
        }
        let mut ptl = FakeLegacy { power_w: 190.0, temp_c: 90.0, sets: 0 };
        for key in ["powerLimitW", "tempLimitC"] {
            let held = gated_legacy_extended_apply(&mut ptl, key, 0, 320.0, true, 0);
            assert_eq!(held, panther_lake_held(), "{key}");
        }
        assert_eq!(ptl.sets, 0, "PTL legacy extended writes held before any setter");
        assert_eq!((ptl.power_w, ptl.temp_c), (190.0, 90.0));

        // Non-PTL regression: power still applies through the legacy setter.
        let mut b580 = FakeLegacy { power_w: 190.0, temp_c: 90.0, sets: 0 };
        let applied = gated_legacy_extended_apply(&mut b580, "powerLimitW", 0, 250.0, false, 0);
        assert_eq!(applied["ok"], json!(true));
        assert_eq!(b580.sets, 1);
        assert_eq!(b580.power_w, 250.0);
    }

    fn diagnostic_expected() -> super::super::gpu_apply_identity::ApplyIdentity {
        super::super::gpu_apply_identity::ApplyIdentity {
            device_key: "pci:0x0000dead:0x0000beef@29:31.7".into(),
            vendor: 0xdead, device: 0xbeef, bus: 29, slot: 31, function: 7,
            luid: Some("0xfeedface:0xdeadbeef".into()),
        }
    }

    fn diagnostic_full(expected: &super::super::gpu_apply_identity::ApplyIdentity, domain: u32)
        -> super::super::igcl_read_only::FullPciAddress {
        super::super::igcl_read_only::FullPciAddress::from_fields(
            domain, expected.bus, expected.slot, expected.function).unwrap()
    }

    fn diagnostic_v2_row(expected: &super::super::gpu_apply_identity::ApplyIdentity,
        bdf: Option<super::super::igcl_read_only::AdapterBdf>, luid: Option<&str>)
        -> super::super::legacy_igcl::V2PciObservation {
        super::super::legacy_igcl::V2PciObservation {
            pci_vendor_id: expected.vendor, pci_device_id: expected.device, bdf,
            luid: luid.map(str::to_owned),
        }
    }

    fn diagnostic_v1_row(vendor: u32, device: u32,
        address: super::super::igcl_read_only::PciAddressObservation, luid: Option<&str>)
        -> super::super::legacy_igcl::LegacyPciObservation {
        super::super::legacy_igcl::LegacyPciObservation {
            pci_vendor_id: vendor, pci_device_id: device, address,
            luid: luid.map(str::to_owned),
        }
    }

    #[test]
    fn a380_identity_diagnostic_report_has_categorical_shape_and_no_raw_values() {
        use super::super::igcl_read_only::{AdapterBdf, PciAddressObservation};
        use super::super::legacy_igcl::{PciStatusClass, PnpEvidence, V2PciEvidence};
        let expected = diagnostic_expected();
        let full = diagnostic_full(&expected, 0xcafe);
        let target_bdf = AdapterBdf { bus: expected.bus as u8, device: expected.slot as u8, function: expected.function as u8 };
        let v2 = V2PciEvidence {
            target: PciAddressObservation::Known(full),
            rows: vec![diagnostic_v2_row(&expected, Some(target_bdf), Some("0xfeedface:0xdeadbeef"))],
        };
        let v1 = vec![
            diagnostic_v1_row(0x8086, 0x56a5, PciAddressObservation::Unsupported, None),
            diagnostic_v1_row(expected.vendor, expected.device, PciAddressObservation::Known(full), None),
        ];
        let input = A380DiagnosticInput {
            expected: expected.clone(),
            v2_target_vendor_device: true,
            v2,
            v1,
            v1_statuses: vec![PciStatusClass::Unsupported, PciStatusClass::Known],
            v1_enumeration_complete: true,
            pnp: Some(PnpEvidence::Complete { target_bdf_matches: 1 }),
            luid_probe: None,
            luid_probe_complete: false,
        };
        let report = a380_identity_diagnostic_report(&input);
        assert_eq!(report["kind"], json!("a380-identity-diagnostic"));
        let handles = report["v1Handles"].as_array().unwrap();
        assert_eq!(handles.len(), 2);
        assert_eq!(handles[0]["targetVendorDevice"], json!(false));
        assert_eq!(handles[0]["pciStatus"], json!("unsupported"));
        assert_eq!(handles[1]["targetVendorDevice"], json!(true));
        assert_eq!(handles[1]["pciStatus"], json!("known"));
        assert_eq!(report["v2"]["targetVendorDevice"], json!(true));
        assert_eq!(report["v2"]["targetBdfKnown"], json!(true));
        assert_eq!(report["v2"]["targetBdfMatchesApplyIdentity"], json!(true));
        assert_eq!(report["v2"]["targetVendorDeviceUnique"], json!(true));
        assert_eq!(report["v2"]["targetBdfUnique"], json!(true));
        assert_eq!(report["v2"]["targetLuidPresent"], json!(true));
        assert_eq!(report["v2"]["targetLuidUnique"], json!(true));
        assert_eq!(report["v2"]["targetLuidMatchesTarget"], json!(true));
        assert_eq!(report["pnp"]["available"], json!(true));
        assert_eq!(report["pnp"]["bdfUnique"], json!(true));
        assert_eq!(report["production"]["result"], json!("full"));
        assert_eq!(report["production"]["basis"], json!("full"));
        assert_eq!(report["production"]["refusalStage"], Value::Null);
        assert_eq!(report["luidProbe"]["requested"], json!(false));
        assert_eq!(report["luidProbe"]["observed"], json!(false));
        assert_eq!(report["luidProbe"]["candidate"], json!(false));

        let text = serde_json::to_string(&report).unwrap();
        for raw in ["dead", "beef", "feed", "face", "cafe", "pci:0x", "\"bus\"", "\"slot\"", "\"function\"", "\"luid\""] {
            assert!(!text.contains(raw), "report leaked {raw}: {text}");
        }
    }

    #[test]
    fn a380_identity_diagnostic_v1_failure_is_never_labeled_v2() {
        use super::super::igcl_read_only::{AdapterBdf, PciAddressObservation};
        use super::super::legacy_igcl::{PciStatusClass, PnpEvidence, V2PciEvidence};
        let expected = diagnostic_expected();
        let full = diagnostic_full(&expected, 0xcafe);
        let target_bdf = AdapterBdf { bus: expected.bus as u8, device: expected.slot as u8, function: expected.function as u8 };
        let v2 = V2PciEvidence {
            target: PciAddressObservation::Known(full),
            rows: vec![diagnostic_v2_row(&expected, Some(target_bdf), None)],
        };
        let mismatch = A380DiagnosticInput {
            expected: expected.clone(),
            v2_target_vendor_device: true,
            v2: v2.clone(),
            v1: vec![diagnostic_v1_row(expected.vendor, expected.device,
                PciAddressObservation::Known(diagnostic_full(&expected, 0xbeef)), None)],
            v1_statuses: vec![PciStatusClass::Known],
            v1_enumeration_complete: true,
            pnp: Some(PnpEvidence::Complete { target_bdf_matches: 1 }),
            luid_probe: None,
            luid_probe_complete: false,
        };
        let report = a380_identity_diagnostic_report(&mismatch);
        assert_eq!(report["production"]["result"], json!("refused"));
        assert_eq!(report["production"]["refusalStage"], json!("v1-pci"));
        assert_ne!(report["production"]["refusalStage"], json!("v2-pci"));

        let fallback = A380DiagnosticInput {
            v1: vec![
                diagnostic_v1_row(expected.vendor, expected.device, PciAddressObservation::Unsupported, None),
                diagnostic_v1_row(expected.vendor, expected.device, PciAddressObservation::Unsupported, None),
            ],
            v1_statuses: vec![PciStatusClass::Unsupported, PciStatusClass::Unsupported],
            ..mismatch.clone()
        };
        let report = a380_identity_diagnostic_report(&fallback);
        assert_eq!(report["production"]["result"], json!("refused"));
        assert_eq!(report["production"]["refusalStage"], json!("v1-fallback"));
        assert_ne!(report["production"]["refusalStage"], json!("v2-pci"));

        let v2_failure = A380DiagnosticInput {
            v2: V2PciEvidence { target: PciAddressObservation::Unsupported, rows: v2.rows.clone() },
            ..fallback
        };
        let report = a380_identity_diagnostic_report(&v2_failure);
        assert_eq!(report["production"]["refusalStage"], json!("v2-pci"));
    }

    #[test]
    fn a380_identity_diagnostic_keeps_luid_probe_candidates_separate_from_production() {
        use super::super::igcl_read_only::{AdapterBdf, PciAddressObservation};
        use super::super::legacy_igcl::{PciStatusClass, PnpEvidence, V2PciEvidence};
        let expected = diagnostic_expected();
        let full = diagnostic_full(&expected, 0xcafe);
        let target_bdf = AdapterBdf { bus: expected.bus as u8, device: expected.slot as u8, function: expected.function as u8 };
        let v2 = V2PciEvidence {
            target: PciAddressObservation::Known(full),
            rows: vec![diagnostic_v2_row(&expected, Some(target_bdf), Some("0xfeedface:0xdeadbeef"))],
        };
        let input = A380DiagnosticInput {
            expected: expected.clone(),
            v2_target_vendor_device: true,
            v2,
            v1: vec![diagnostic_v1_row(expected.vendor, expected.device,
                PciAddressObservation::Unsupported, None)],
            v1_statuses: vec![PciStatusClass::Unsupported],
            v1_enumeration_complete: true,
            pnp: Some(PnpEvidence::Complete { target_bdf_matches: 1 }),
            luid_probe: Some(vec![diagnostic_v1_row(expected.vendor, expected.device,
                PciAddressObservation::Unsupported, Some("0xfeedface:0xdeadbeef"))]),
            luid_probe_complete: true,
        };
        let report = a380_identity_diagnostic_report(&input);
        assert_eq!(report["production"]["result"], json!("count"),
            "production requests no LUID probe and resolves the count fallback");
        assert_eq!(report["luidProbe"]["requested"], json!(true));
        assert_eq!(report["luidProbe"]["observed"], json!(true));
        assert_eq!(report["luidProbe"]["targetVendorDeviceUnique"], json!(true));
        assert_eq!(report["luidProbe"]["complete"], json!(true));
        assert_eq!(report["luidProbe"]["uniqueMatch"], json!(true));
        assert_eq!(report["luidProbe"]["candidate"], json!(true));
        assert_eq!(report["luidProbe"]["countBlocked"], json!(true));
        let text = serde_json::to_string(&report).unwrap();
        assert!(!text.contains("feedface") && !text.contains("deadbeef"));
    }

    #[test]
    fn a380_identity_diagnostic_never_calls_a_setter_waiver_or_apply_lock() {
        const SOURCE: &str = include_str!("services.rs");
        let start = SOURCE.find("pub(crate) fn a380_identity_diagnostic_report").expect("report builder");
        let end = SOURCE[start..].find("fn a380_power_preflight_reply").expect("report end") + start;
        let region = &SOURCE[start..end];
        for forbidden in [
            "apply_waiver(", "set_power_limit_mw(", "set_temp_limit_c(",
            "apply_a380_exception_power(", "apply_a380_exception_power_with(",
            "apply_lock::acquire(", "waiver_accept", "LegacyBackend",
        ] {
            assert!(!region.contains(forbidden), "diagnostic must not invoke {forbidden}");
        }
        const LEGACY: &str = include_str!("legacy_igcl.rs");
        let scan_start = LEGACY.find("pub(crate) fn diagnostic_scan").expect("legacy diagnostic scan");
        let scan_end = LEGACY[scan_start..].find("pub fn supports_power").expect("scan end") + scan_start;
        let scan = &LEGACY[scan_start..scan_end];
        for forbidden in [
            "apply_waiver(", "legacy_set_power", "legacy_set_temp",
            "set_power_limit_mw(", "set_temp_limit_c(",
        ] {
            assert!(!scan.contains(forbidden), "legacy diagnostic must not invoke {forbidden}");
        }
    }

    #[test]
    fn a380_preflight_proves_the_full_domain_handle_before_any_waiver_or_setter() {
        use super::super::{igcl_read_only::{FullPciAddress, PciAddressObservation}, legacy_igcl::LegacyPciObservation};
        #[derive(Default)]
        struct FakePreflight { full_queries: usize, historical_calls: std::cell::Cell<usize> }
        let identity = super::super::gpu_apply_identity::identity_from_row(&json!({
            "deviceKey":"pci:0x00008086:0x000056a5@9:0.0",
            "pciVendorId":"0x00008086", "pciDeviceId":"0x000056a5",
            "bdf":{"bus":9,"device":0,"function":0},
        })).unwrap();
        let full = FullPciAddress::from_fields(0x1234, 9, 0, 0).unwrap();
        let observation = |bus: u32, domain: u32, address: Option<FullPciAddress>| LegacyPciObservation {
            pci_vendor_id: 0x8086, pci_device_id: 0x56a5,
            address: PciAddressObservation::Known(
                address.unwrap_or_else(|| FullPciAddress::from_fields(domain, bus, 0, 0).unwrap())),
            luid: None,
        };
        // Tester shape: historical V1 rows carry a zero BDF, so the old
        // selector answers the PCI-only fallback (index 0). The complete
        // full-domain enumeration still proves the bus-9 handle at index 1.
        let mut session = FakePreflight::default();
        let (index, pci_fallback) = bind_legacy_preflight(
            Some(full), &identity, &mut session,
            |session| { session.full_queries += 1; Ok(vec![
                observation(3, 0x1234, None), observation(9, 0x1234, None),
            ]) },
            |session| { session.historical_calls.set(session.historical_calls.get() + 1); Ok((0, true)) },
        ).unwrap();
        assert_eq!((index, pci_fallback), (1, false),
            "the proven full-domain index, never the PCI-only index");
        assert_eq!(session.full_queries, 1);
        assert_eq!(session.historical_calls.get(), 0,
            "the PCI-only selector must not run for any A380 V1 exception");

        // The proven index is what the waiver and the one-shot writer use.
        struct FakeLegacy { power_w: f64, gets: usize, sets: usize, index: usize, set_values: Vec<f64> }
        impl super::super::legacy_igcl::LegacyBackend for FakeLegacy {
            fn set_power_limit_mw(&mut self, index: usize, milliwatts: f64) -> Result<(), u32> {
                self.sets += 1; self.index = index; self.set_values.push(milliwatts);
                self.power_w = milliwatts / 1000.0; Ok(())
            }
            fn get_power_limit_w(&mut self, index: usize) -> Result<f64, u32> {
                self.gets += 1; self.index = index; Ok(self.power_w)
            }
            fn set_temp_limit_c(&mut self, _index: usize, _celsius: f64) -> Result<(), u32> { unreachable!() }
            fn get_temp_limit_c(&mut self, _index: usize) -> Result<f64, u32> { unreachable!() }
        }
        let raw = json!({"units":"W","min":21,"max":43,"step":1,"default":31});
        for (requested, milliwatts) in [(53.0, 53_000.0), (50.0, 50_000.0), (75.0, 75_000.0)] {
            let mut backend = FakeLegacy { power_w: 43.0, gets: 0, sets: 0, index: usize::MAX, set_values: Vec::new() };
            let result = apply_a380_exception_power_with(
                &mut backend, &identity, &full, "advanced", true, Some(true), &raw, requested,
                |_| Ok((identity.clone(), full, index, raw.clone(), true, "advanced".to_owned(), true)),
            );
            assert_eq!(result["ok"], true, "{requested} W: {result}");
            assert_eq!(backend.sets, 1, "{requested} W: exactly one V1 setter");
            assert_eq!(backend.gets, 2, "{requested} W: before-image plus same-target read-back");
            assert_eq!(backend.index, index, "{requested} W: the proven index is the setter target");
            assert_eq!(backend.set_values, [milliwatts]);
        }
        assert_eq!(super::super::apply_gates::a380_power_exception_route(
            Some("0x000056a5"), "advanced", true, Some(true), Some(&raw), 43.0).unwrap(),
            super::super::apply_gates::A380PowerRoute::DriverStore,
            "at or below raw V2 max stays on the normal V2 path");
        for requested in [44.5, 76.0] {
            assert!(super::super::apply_gates::a380_power_exception_route(
                Some("0x000056a5"), "advanced", true, Some(true), Some(&raw), requested).is_err(),
                "{requested} W is outside the approved grid/ceiling");
        }

        // Negative preflight shapes: no handle is bound and no setter runs.
        let mut refused = FakePreflight::default();
        assert!(bind_legacy_preflight(Some(full), &identity, &mut refused,
            |_| Err("ctlPciGetProperties is unavailable".into()),
            |_| { panic!("historical selector must not run") }).is_err());
        assert!(bind_legacy_preflight(Some(full), &identity, &mut refused,
            |_| Ok(vec![observation(9, 0x1234, None), observation(9, 0x5678, None)]),
            |_| { panic!("historical selector must not run") }).is_err(),
            "two exact BDF matches across domains are ambiguous");
        assert!(bind_legacy_preflight(Some(full), &identity, &mut refused,
            |_| Ok(vec![observation(3, 0x1234, None)]),
            |_| { panic!("historical selector must not run") }).is_err(),
            "no exact match is refused");
        let mut missing_domain = vec![observation(9, 0x1234, None)];
        missing_domain[0].address = PciAddressObservation::Unsupported;
        assert!(bind_legacy_preflight(Some(full), &identity, &mut refused,
            move |_| Ok(missing_domain),
            |_| { panic!("historical selector must not run") }).is_err(),
            "a missing domain is never filled in");

        // Non-A380 applies keep the historical selector byte-identically.
        let mut ordinary = FakePreflight::default();
        assert_eq!(bind_legacy_preflight(None, &identity, &mut ordinary,
            |_| panic!("full enumeration only runs for the A380 exception"),
            |session| { session.historical_calls.set(session.historical_calls.get() + 1); Ok((2, true)) }).unwrap(),
            (2, true));
        assert_eq!(ordinary.historical_calls.get(), 1);
    }

    #[test]
    fn a380_power_exception_revalidates_exact_identity_and_raw_grid_before_the_setter() {
        struct FakeLegacy { power_w: f64, gets: usize, sets: usize, index: usize, set_values: Vec<f64> }
        impl super::super::legacy_igcl::LegacyBackend for FakeLegacy {
            fn set_power_limit_mw(&mut self, index: usize, milliwatts: f64) -> Result<(), u32> {
                self.sets += 1; self.index = index; self.set_values.push(milliwatts);
                self.power_w = milliwatts / 1000.0; Ok(())
            }
            fn get_power_limit_w(&mut self, index: usize) -> Result<f64, u32> {
                self.gets += 1; self.index = index; Ok(self.power_w)
            }
            fn set_temp_limit_c(&mut self, _index: usize, _celsius: f64) -> Result<(), u32> { unreachable!() }
            fn get_temp_limit_c(&mut self, _index: usize) -> Result<f64, u32> { unreachable!() }
        }
        let row = json!({
            "deviceKey":"pci:0x00008086:0x000056a5@9:0.0",
            "pciVendorId":"0x00008086", "pciDeviceId":"0x000056a5",
            "bdf":{"bus":9,"device":0,"function":0},
        });
        let expected = super::super::gpu_apply_identity::identity_from_row(&row).unwrap();
        let full = super::super::igcl_read_only::FullPciAddress::from_fields(0x1234, 9, 0, 0).unwrap();
        let raw = json!({"units":"W","min":21,"max":43,"step":1,"default":31});
        let mut backend = FakeLegacy { power_w: 43.0, gets: 0, sets: 0, index: usize::MAX, set_values: Vec::new() };
        let result = apply_a380_exception_power_with(
            &mut backend, &expected, &full, "advanced", true, Some(true), &raw, 50.0,
            |identity| Ok((identity.clone(), full, 4, raw.clone(), true, "advanced".to_owned(), true)),
        );
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(result["readBackValue"], 50.0);
        assert_eq!(backend.sets, 1, "exactly one V1 power setter");
        assert_eq!(backend.gets, 2, "before-image and independent same-target read-back");
        assert_eq!(backend.index, 4, "the fresh unique V1 index is used for both reads and the setter");
        assert_eq!(backend.set_values, [50_000.0], "the exact 50 W request reaches the setter in mW once");

        for (mode, waiver, unique, fresh_identity, fresh_full, fresh_range, fresh_unique, fresh_mode, fresh_waiver) in [
            ("stock", true, true, expected.clone(), full, raw.clone(), true, "stock".to_owned(), true),
            ("advanced", false, true, expected.clone(), full, raw.clone(), true, "advanced".to_owned(), false),
            ("advanced", true, false, expected.clone(), full, raw.clone(), false, "advanced".to_owned(), true),
            ("advanced", true, true, expected.clone(), super::super::igcl_read_only::FullPciAddress::from_fields(0x5678, 3, 0, 0).unwrap(), raw.clone(), true, "advanced".to_owned(), true),
            ("advanced", true, true, super::super::gpu_apply_identity::identity_from_row(&json!({
                "deviceKey":"pci:0x00008086:0x000056a5@4:0.0",
                "pciVendorId":"0x00008086", "pciDeviceId":"0x000056a5",
                "bdf":{"bus":4,"device":0,"function":0},
            })).unwrap(), full, raw.clone(), true, "advanced".to_owned(), true),
            ("advanced", true, true, expected.clone(), full, json!({"units":"W","min":22,"max":43,"step":1,"default":31}), true, "advanced".to_owned(), true),
            ("advanced", true, true, expected.clone(), full, json!({"units":"W","min":21,"max":43,"step":2,"default":31}), true, "advanced".to_owned(), true),
        ] {
            let mut refused = FakeLegacy { power_w: 43.0, gets: 0, sets: 0, index: usize::MAX, set_values: Vec::new() };
            let result = apply_a380_exception_power_with(
                &mut refused, &expected, &full, mode, waiver, Some(unique), &raw, 50.0,
                |_| Ok((fresh_identity, fresh_full, 4, fresh_range, fresh_unique, fresh_mode, fresh_waiver)),
            );
            assert_eq!(result["ok"], false, "mode={mode} waiver={waiver} unique={unique}");
            assert_eq!(refused.sets, 0, "all stale/unauthorized plans fail before a V1 power setter");
            assert!(refused.set_values.is_empty());
        }
    }

    #[derive(Default)]
    struct FakeLegacyLoop {
        log: Vec<String>,
        refresh: Vec<Result<usize, String>>,
        waiver: Vec<Result<(), String>>,
        writes: Vec<(usize, &'static str, f64)>,
        fail_write: Option<&'static str>,
    }
    impl LegacyTargetIo for FakeLegacyLoop {
        fn refresh_exact(&mut self) -> Result<usize, String> {
            self.log.push("refresh".into());
            self.refresh.remove(0)
        }
        fn waiver(&mut self, index: usize) -> Result<(), String> {
            self.log.push(format!("waiver:{index}"));
            self.waiver.remove(0)
        }
        fn write(&mut self, index: usize, key: &'static str, value: f64) -> Value {
            self.log.push(format!("write:{index}:{key}"));
            self.writes.push((index, key, value));
            if self.fail_write == Some(key) {
                json!({"ok": false, "stateMayHaveChanged": true})
            } else {
                json!({"ok": true, "readBackEqual": true, "readBackValue": value})
            }
        }
    }

    const A380_TARGETS: [(&str, f64); 2] = [("powerLimitW", 50.0), ("tempLimitC", 100.0)];

    #[test]
    fn an_unchanged_legacy_index_skips_the_redundant_waiver() {
        let mut fake = FakeLegacyLoop { refresh: vec![Ok(2)], ..FakeLegacyLoop::default() };
        let dispatch = dispatch_legacy_targets(&mut fake, 2, &A380_TARGETS, Some("powerLimitW"));
        assert_eq!(fake.log, ["refresh", "write:2:powerLimitW", "write:2:tempLimitC"]);
        assert_eq!(dispatch.exception_power_applied, Some(50.0));
        assert_eq!(dispatch.result["ok"], true);
        assert_eq!(dispatch.current_index, 2);
    }

    #[test]
    fn a380_w_power_legacy_companion_rebinds_siblings_and_refuses_them_after_refresh_failure() {
        let mut io = FakeLegacyLoop::default();
        let siblings = dispatch_legacy_targets_with_validity(&mut io, 2, &[("tempLimitC", 100.0)], None, false);
        assert!(io.writes.is_empty(), "a pair failure before V1 leaves the legacy index unproven");
        assert_eq!(siblings.result["perControl"]["tempLimitC"]["errorCode"], "stale-target");

        let mut io = FakeLegacyLoop { refresh: vec![Ok(5)], waiver: vec![Ok(())], ..FakeLegacyLoop::default() };
        let mut power = A380V1PowerIo { io: &mut io, index: 2, target_valid: true };
        let _ = power.write_power(75.0);
        let (index, valid) = (power.index, power.target_valid);
        let siblings = dispatch_legacy_targets_with_validity(&mut io, index, &[("tempLimitC", 100.0)], None, valid);
        assert_eq!(siblings.current_index, 5);
        assert_eq!(io.log, ["refresh", "waiver:5", "write:5:powerLimitW", "write:5:tempLimitC"]);

        let mut io = FakeLegacyLoop { refresh: vec![Err("identity changed".into())], ..FakeLegacyLoop::default() };
        let mut power = A380V1PowerIo { io: &mut io, index: 2, target_valid: true };
        let _ = power.write_power(75.0);
        let (index, valid) = (power.index, power.target_valid);
        let siblings = dispatch_legacy_targets_with_validity(&mut io, index, &[("tempLimitC", 100.0)], None, valid);
        assert!(io.writes.is_empty());
        assert_eq!(siblings.result["perControl"]["tempLimitC"]["errorCode"], "stale-target");

        let mut io = FakeLegacyLoop { refresh: vec![Ok(5)], waiver: vec![Err("waiver refused".into())], ..FakeLegacyLoop::default() };
        let mut power = A380V1PowerIo { io: &mut io, index: 2, target_valid: true };
        let _ = power.write_power(75.0);
        let (index, valid) = (power.index, power.target_valid);
        let siblings = dispatch_legacy_targets_with_validity(&mut io, index, &[("tempLimitC", 100.0)], None, valid);
        assert!(io.writes.is_empty());
        assert_eq!(siblings.result["perControl"]["tempLimitC"]["errorCode"], "stale-target");
    }

    #[test]
    fn a_reordered_legacy_target_reapplies_the_waiver_then_writes_every_later_control_there() {
        let mut fake = FakeLegacyLoop { refresh: vec![Ok(5)], waiver: vec![Ok(())], ..FakeLegacyLoop::default() };
        let dispatch = dispatch_legacy_targets(&mut fake, 2, &A380_TARGETS, Some("powerLimitW"));
        assert_eq!(fake.log, ["refresh", "waiver:5", "write:5:powerLimitW", "write:5:tempLimitC"],
            "one waiver on the rebound handle precedes the exception; the sibling follows it");
        assert_eq!(dispatch.current_index, 5);
        assert_eq!(fake.log.iter().filter(|entry| *entry == "refresh").count(), 1,
            "the exception re-enumerates exactly once, with no retry");
        assert_eq!(fake.log.iter().filter(|entry| entry.starts_with("waiver")).count(), 1);
    }

    #[test]
    fn a_failed_refresh_or_waiver_prevents_the_exception_and_every_later_sibling_write() {
        for fake in [
            FakeLegacyLoop { refresh: vec![Err("the adapter set changed".into())], ..FakeLegacyLoop::default() },
            FakeLegacyLoop { refresh: vec![Ok(5)], waiver: vec![Err("the waiver was refused".into())], ..FakeLegacyLoop::default() },
        ] {
            let mut fake = fake;
            let dispatch = dispatch_legacy_targets(&mut fake, 2, &A380_TARGETS, Some("powerLimitW"));
            assert!(fake.writes.is_empty(), "no stale or partial legacy write: {:?}", fake.writes);
            assert_eq!(dispatch.result["ok"], false);
            assert_eq!(dispatch.result["perControl"]["powerLimitW"]["errorCode"], "stale-target");
            assert_eq!(dispatch.result["perControl"]["tempLimitC"]["errorCode"], "stale-target",
                "the sibling is refused, never delegated or written");
            assert_eq!(dispatch.exception_power_applied, None);
            assert_eq!(fake.log.iter().filter(|entry| entry.starts_with("write")).count(), 0);
        }
    }

    #[test]
    fn an_uncertain_exception_write_does_not_retry_but_a_proven_handle_still_serves_the_sibling() {
        let mut fake = FakeLegacyLoop { refresh: vec![Ok(5)], waiver: vec![Ok(())],
            fail_write: Some("powerLimitW"), ..FakeLegacyLoop::default() };
        let dispatch = dispatch_legacy_targets(&mut fake, 2, &A380_TARGETS, Some("powerLimitW"));
        assert_eq!(fake.log, ["refresh", "waiver:5", "write:5:powerLimitW", "write:5:tempLimitC"]);
        assert_eq!(dispatch.result["ok"], false);
        assert_eq!(dispatch.result["perControl"]["powerLimitW"]["stateMayHaveChanged"], true);
        assert_eq!(dispatch.exception_power_applied, None);
        assert_eq!(fake.writes.iter().filter(|(_, key, _)| *key == "powerLimitW").count(), 1,
            "the exception setter is never retried");
    }

    #[test]
    fn the_a380_legacy_loop_uses_the_dispatch_seam() {
        const SOURCE: &str = include_str!("services.rs");
        let start = SOURCE.find("let mut a380_power_applied").expect("A380 apply arm");
        let end = SOURCE[start..].find("if has_lock && !lock_first").expect("apply arm end") + start;
        let arm = &SOURCE[start..end];
        assert!(arm.contains("dispatch_legacy_targets_with_validity("),
            "the production loop runs through the testable dispatcher with the rebound validity");
        assert!(arm.contains("a380_v1_power.then_some(\"powerLimitW\")"));
        let adapter_start = SOURCE.find("impl A380IgclIo for A380V1PowerIo").expect("V1 companion adapter");
        let adapter_end = SOURCE[adapter_start..].find("\n}\n").expect("adapter end") + adapter_start;
        assert!(SOURCE[adapter_start..adapter_end].contains("dispatch_legacy_targets("),
            "the companion V1 attempt refreshes identity and rebinds through the dispatcher");
        let impl_start = SOURCE.find("impl LegacyTargetIo for NativeLegacyTargetIo").expect("production IO");
        let impl_end = SOURCE[impl_start..].find("\n}\n").expect("impl end") + impl_start;
        let implementation = &SOURCE[impl_start..impl_end];
        assert!(implementation.contains("resolve_a380_identity("),
            "refresh re-runs the same pure A380 identity resolver");
        assert!(implementation.contains("same_proof(accepted)"),
            "refresh compares the resolved proof before any waiver or setter");
        assert!(implementation.contains("self.legacy.apply_waiver(index)"));
        assert!(implementation.contains("apply_a380_exception_power_with("));
    }

    struct A380PairMock {
        limits: super::super::sysman_power::PowerLimits,
        reads: std::collections::VecDeque<Result<super::super::sysman_power::PowerLimits, u32>>,
        sets: Vec<(f64, f64, i32)>,
        burst_after_set: Option<f64>,
    }
    impl A380PairMock {
        fn enabled(sustained: f64, burst: f64) -> Self {
            Self {
                limits: super::super::sysman_power::PowerLimits {
                    sustained_enabled: 1, sustained_w: sustained, burst_enabled: 1,
                    burst_w: burst, peak_w: 0.0, interval_ms: 28000,
                },
                reads: std::collections::VecDeque::new(),
                sets: Vec::new(),
                burst_after_set: None,
            }
        }
    }
    impl super::super::sysman_power::SysmanPower for A380PairMock {
        fn read_limits(&mut self) -> Result<super::super::sysman_power::PowerLimits, u32> {
            match self.reads.pop_front() {
                Some(Ok(limits)) => { self.limits = limits; Ok(limits) }
                Some(Err(error)) => Err(error),
                None => Ok(self.limits),
            }
        }
        fn set_limits(&mut self, sustained_w: f64, burst_w: f64, interval_ms: i32) -> u32 {
            self.sets.push((sustained_w, burst_w, interval_ms));
            self.limits.sustained_w = sustained_w;
            self.limits.burst_w = self.burst_after_set.unwrap_or(burst_w);
            self.limits.interval_ms = interval_ms;
            0
        }
    }

    struct A380IgclMock {
        power_w: f64,
        writes: Vec<f64>,
        stick: bool,
        reads: Vec<Result<f64, String>>,
    }
    impl A380IgclIo for A380IgclMock {
        fn write_power(&mut self, watts: f64) -> Value {
            self.writes.push(watts);
            if self.stick { self.power_w = watts; }
            json!({"ok": self.stick, "readBackEqual": self.stick, "readBackValue": self.power_w})
        }
        fn read_power(&mut self) -> Result<f64, String> {
            self.reads.pop().unwrap_or(Ok(self.power_w))
        }
    }

    struct A380V1Mock {
        power_w: f64,
        writes: Vec<f64>,
        stick: bool,
    }
    impl super::super::legacy_igcl::LegacyBackend for A380V1Mock {
        fn set_power_limit_mw(&mut self, _index: usize, milliwatts: f64) -> Result<(), u32> {
            self.writes.push(milliwatts);
            if self.stick { self.power_w = milliwatts / 1000.0; }
            Ok(())
        }
        fn get_power_limit_w(&mut self, _index: usize) -> Result<f64, u32> { Ok(self.power_w) }
        fn set_temp_limit_c(&mut self, _index: usize, _celsius: f64) -> Result<(), u32> { unreachable!() }
        fn get_temp_limit_c(&mut self, _index: usize) -> Result<f64, u32> { unreachable!() }
    }
    impl A380IgclIo for A380V1Mock {
        fn write_power(&mut self, watts: f64) -> Value {
            super::super::legacy_igcl::apply_a380_exception_power(self, 0, watts)
        }
        fn read_power(&mut self) -> Result<f64, String> {
            super::super::legacy_igcl::LegacyBackend::get_power_limit_w(self, 0).map_err(|code| format!("0x{code:08x}"))
        }
    }

    fn apply_v1(sysman: &mut dyn super::super::sysman_power::SysmanPower, watts: f64, igcl: &mut dyn A380IgclIo, driver_w: f64) -> Value {
        let mut driver = || Ok(driver_w);
        apply_a380_w_power_companion(sysman, watts, A380CompanionRoute::LegacyV1, igcl, &mut driver)
    }
    fn apply_store(sysman: &mut dyn super::super::sysman_power::SysmanPower, watts: f64, igcl: &mut dyn A380IgclIo) -> Value {
        let mut driver = || Err("V2 route reads the setter backend".into());
        apply_a380_w_power_companion(sysman, watts, A380CompanionRoute::DriverStore, igcl, &mut driver)
    }

    #[test]
    fn a380_w_power_75_pair_and_v1_readback_75_is_ok() {
        let mut sysman = A380PairMock::enabled(64.0, 43.0);
        let mut igcl = A380V1Mock { power_w: 64.0, writes: Vec::new(), stick: true };
        let result = apply_v1(&mut sysman, 75.0, &mut igcl, 75.0);
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(result["readBackEqual"], true);
        assert_eq!(sysman.sets, vec![(75.0, 75.0, 28000)]);
        assert_eq!(igcl.writes, vec![75_000.0]);
    }

    #[test]
    fn a380_w_power_75_burst_43_fails_and_message_survives_finalize() {
        let mut sysman = A380PairMock::enabled(64.0, 43.0);
        sysman.burst_after_set = Some(43.0);
        let mut igcl = A380V1Mock { power_w: 64.0, writes: Vec::new(), stick: true };
        let result = apply_v1(&mut sysman, 75.0, &mut igcl, 64.0);
        assert_eq!(result["ok"], false, "{result}");
        assert_ne!(result["readBackEqual"], true);
        assert_eq!(result["errorCode"], "readback-unverified");
        assert_eq!(result["stateMayHaveChanged"], true, "a setter ran, so state may have changed");
        assert!(igcl.writes.is_empty(), "pair readback burst 43 must not call V1: {:?}", igcl.writes);
        let message = result["message"].as_str().unwrap();
        assert!(message.contains("PL1/PL2"), "{message}");
        assert!(message.contains("75"), "{message}");
        assert!(message.contains("43"), "{message}");
        assert!(!message.contains("slider clamps"), "{message}");
        assert_ne!(result["errorCode"], "out-of-range");
        let applied = json!({"ok": false, "perControl": {"powerLimitW": result.clone()}});
        let mut finalized = super::super::gpu_apply::finalize_apply_result(applied);
        reattach_a380_power_message(&mut finalized, &result);
        let kept = finalized["perControl"]["powerLimitW"]["message"].as_str().unwrap().to_owned();
        assert!(kept.contains("PL1/PL2"), "{kept}");
        assert!(!kept.contains("slider clamps"), "{kept}");
        assert_eq!(verified_a380_power_watts(&result), None);
        let mut state = json!({"powerLimitW": 64.0});
        if let Some(watts) = verified_a380_power_watts(&result) {
            state["powerLimitW"] = json!(watts);
        }
        assert_eq!(state["powerLimitW"], 64.0, "V1 readback must not overwrite state");
    }

    #[test]
    fn a380_w_power_at_raw_max_pair_writes_and_uses_v2() {
        struct ScalarMock { sets: Vec<f64>, watts: f64 }
        impl super::super::gpu_apply::ScalarBackend for ScalarMock {
            fn set_scalar(&mut self, control: super::super::gpu_apply::ScalarControl, igcl_value: f64) -> u32 {
                assert_eq!(control, super::super::gpu_apply::ScalarControl::PowerLimit);
                self.sets.push(igcl_value);
                self.watts = igcl_value / 1000.0;
                0
            }
            fn get_scalar(&mut self, _control: super::super::gpu_apply::ScalarControl) -> Result<f64, u32> {
                Ok(self.watts * 1000.0)
            }
        }
        let mut scalar = ScalarMock { sets: Vec::new(), watts: 30.0 };
        let caps = json!({"controls": {"powerLimit": true}, "ranges": {"powerLimitW": {"min": 21.0, "max": 43.0, "step": 1.0, "units": "W"}}});
        let units = super::super::gpu_apply::ScalarUnits { power_limit: 10, ..Default::default() };
        let mut igcl = A380V2PowerIo { backend: &mut scalar, units, caps: &caps };
        let mut sysman = A380PairMock::enabled(30.0, 30.0);
        let result = apply_store(&mut sysman, 43.0, &mut igcl);
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(sysman.sets, vec![(43.0, 43.0, 28000)]);
        assert_eq!(scalar.sets, vec![43_000.0], "at raw max uses the V2 setter");
    }

    #[test]
    fn a380_w_power_every_44_through_75_writes_the_exact_pair_on_the_correct_route() {
        let raw = json!({"units": "W", "min": 21.0, "max": 64.0, "step": 1.0, "default": 43.0});
        for watts in 44..=75 {
            let watts = f64::from(watts);
            assert_eq!(a380_should_apply_w_pair("advanced", &raw, watts), Ok(true));
            let route = a380_accepted_w_route(Some("0x000056a5"), "advanced", true, Some(&raw), watts).unwrap();
            let mut sysman = A380PairMock::enabled(64.0, 43.0);
            match route {
                super::super::apply_gates::A380PowerRoute::DriverStore => {
                    assert!(watts <= 64.0);
                    let mut igcl = A380IgclMock { power_w: 64.0, writes: Vec::new(), stick: true, reads: Vec::new() };
                    assert_eq!(apply_store(&mut sysman, watts, &mut igcl)["ok"], true);
                    assert_eq!(igcl.writes, vec![watts]);
                }
                super::super::apply_gates::A380PowerRoute::LegacyV1 { .. } => {
                    assert!(watts > 64.0);
                    let mut igcl = V1OutOfRange { writes: Vec::new() };
                    assert_eq!(apply_v1(&mut sysman, watts, &mut igcl, 64.0)["ok"], true);
                    assert_eq!(igcl.writes, vec![watts * 1000.0]);
                }
                _ => panic!("A380 W request must select a companion route"),
            }
            assert_eq!(sysman.sets, vec![(watts, watts, 28000)]);
            assert_eq!((sysman.limits.sustained_w, sysman.limits.burst_w), (watts, watts));
        }
    }

    #[test]
    fn a380_w_power_pair_starts_above_the_runtime_stock_default() {
        let raw = json!({"units":"W", "min":21.0, "max":64.0, "step":1.0, "default":43.0});
        for watts in [42.0, 43.0] {
            assert_eq!(a380_should_apply_w_pair("advanced", &raw, watts), Ok(false));
            let mut sysman = A380PairMock::enabled(64.0, 43.0);
            let mut igcl = A380IgclMock { power_w: 64.0, writes: Vec::new(), stick: true, reads: Vec::new() };
            if a380_should_apply_w_pair("advanced", &raw, watts).unwrap() {
                let _ = apply_store(&mut sysman, watts, &mut igcl);
            } else {
                let _ = igcl.write_power(watts);
            }
            assert!(sysman.sets.is_empty(), "stock-or-lower leaves the Sysman pair alone");
            assert_eq!(igcl.writes, vec![watts], "stock-or-lower retains the V2 scalar write");
        }
        for watts in [44.0, 64.0, 65.0, 75.0] {
            assert_eq!(a380_should_apply_w_pair("advanced", &raw, watts), Ok(true));
        }
        let other_stock = json!({"default":50.0});
        assert_eq!(a380_should_apply_w_pair("advanced", &other_stock, 44.0), Ok(false));
        for raw in [json!({}), json!({"default":null}), json!({"default":0.0})] {
            assert!(a380_should_apply_w_pair("advanced", &raw, 44.0).is_err());
        }
    }

    #[test]
    fn a380_w_power_pair_is_advanced_only_even_when_profile_gate_is_advanced() {
        let raw = json!({"units":"W", "min":21.0, "max":64.0, "step":1.0, "default":43.0});
        for watts in [44.0, 64.0, 65.0, 75.0] {
            assert_eq!(a380_should_apply_w_pair("advanced", &raw, watts), Ok(true));
            assert_eq!(a380_should_apply_w_pair("stock", &raw, watts), Ok(false));
            let mut sysman = A380PairMock::enabled(64.0, 43.0);
            let mut igcl = A380IgclMock { power_w: 64.0, writes: Vec::new(), stick: true, reads: Vec::new() };
            let route = super::super::apply_gates::a380_power_exception_route(
                Some("0x000056a5"), "stock", true, Some(true), Some(&raw), watts,
            );
            if matches!(route, Ok(super::super::apply_gates::A380PowerRoute::DriverStore)) {
                if a380_should_apply_w_pair("stock", &raw, watts).unwrap() {
                    let _ = apply_store(&mut sysman, watts, &mut igcl);
                } else {
                    let _ = igcl.write_power(watts);
                }
                assert_eq!(igcl.writes, vec![watts]);
            } else {
                assert!(route.is_err(), "stock-mode above-raw-max requests remain refused");
                assert!(igcl.writes.is_empty());
            }
            assert!(sysman.sets.is_empty(), "stock mode never uses the pair companion");
        }
        assert_eq!(a380_should_apply_w_pair("advanced", &raw, 43.0), Ok(false));
        assert_eq!(a380_should_apply_w_pair("stock", &json!({}), 44.0), Ok(false),
            "stock mode must not require the new companion's stock witness");
    }

    #[test]
    fn a380_w_power_v2_burst_left_at_stock_is_not_ok() {
        let mut sysman = A380PairMock::enabled(30.0, 30.0);
        let before = sysman.limits;
        let landed = super::super::sysman_power::PowerLimits { sustained_w: 43.0, burst_w: 43.0, ..before };
        let burst_stock = super::super::sysman_power::PowerLimits { sustained_w: 43.0, burst_w: 30.0, ..before };
        sysman.reads.extend([Ok(before), Ok(before), Ok(before), Ok(landed), Ok(burst_stock)]);
        let mut igcl = A380IgclMock { power_w: 43.0, writes: Vec::new(), stick: true, reads: Vec::new() };
        let result = apply_store(&mut sysman, 43.0, &mut igcl);
        assert_eq!(result["ok"], false, "{result}");
        assert_eq!(igcl.writes, vec![43.0], "burst mismatch does not re-apply IGCL");
        assert!(result["message"].as_str().unwrap().contains("PL1/PL2"));
    }

    #[test]
    fn a380_w_power_v2_scalar_mismatch_keeps_pair_success_and_actual_driver() {
        let mut sysman = A380PairMock::enabled(64.0, 43.0);
        let mut igcl = A380IgclMock { power_w: 64.0, writes: Vec::new(), stick: false, reads: Vec::new() };
        let result = apply_store(&mut sysman, 60.0, &mut igcl);
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(result["readBackEqual"], false);
        assert_eq!(result["pairVerified"], true);
        assert_eq!(result["message"], "PL1 and PL2 set to 60 W; the driver scalar still reports 64 W.");
        assert_eq!(a380_state_power_watts(&result), Some(64.0));
        assert_eq!(igcl.writes, vec![60.0], "V2 is written once");
        assert_eq!(sysman.sets, vec![(60.0, 60.0, 28000)]);
        assert_eq!((sysman.limits.sustained_w, sysman.limits.burst_w), (60.0, 60.0));
        let applied = json!({"ok": true, "perControl": {"powerLimitW": result.clone()}});
        let mut finalized = super::super::gpu_apply::finalize_apply_result(applied);
        reattach_a380_power_message(&mut finalized, &result);
        assert_eq!(finalized["perControl"]["powerLimitW"]["ok"], true, "Applied uses ok");
        assert_eq!(finalized["perControl"]["powerLimitW"]["message"], result["message"]);
    }

    #[test]
    fn a380_w_power_v2_unreadable_scalar_does_not_invent_driver_watts() {
        let mut sysman = A380PairMock::enabled(64.0, 43.0);
        let mut igcl = A380IgclMock {
            power_w: 64.0, writes: Vec::new(), stick: false, reads: vec![Err("unavailable".into())],
        };
        let result = apply_store(&mut sysman, 60.0, &mut igcl);
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(a380_state_power_watts(&result), None);
        assert_eq!(igcl.writes, vec![60.0]);
        let applied = json!({"ok": true, "perControl": {"powerLimitW": result.clone()}});
        let mut finalized = super::super::gpu_apply::finalize_apply_result(applied);
        reattach_a380_power_message(&mut finalized, &result);
        assert_eq!(finalized["perControl"]["powerLimitW"]["ok"], true);
    }

    #[test]
    fn a380_w_power_disabled_unreadable_or_unrestorable_sysman_refuses_before_igcl() {
        let mut igcl = A380IgclMock { power_w: 64.0, writes: Vec::new(), stick: true, reads: Vec::new() };
        let mut disabled = A380PairMock::enabled(64.0, 43.0);
        disabled.limits.burst_enabled = 0;
        let result = apply_v1(&mut disabled, 75.0, &mut igcl, 64.0);
        assert_eq!(result["ok"], false, "{result}");
        assert!(result["message"].as_str().unwrap().contains("burstW"));
        assert!(result["message"].as_str().unwrap().contains("no write was sent"));
        assert!(disabled.sets.is_empty());
        assert!(igcl.writes.is_empty());

        let mut unreadable = A380PairMock::enabled(64.0, 43.0);
        unreadable.reads.push_back(Err(0x7800_0009));
        let result = apply_v1(&mut unreadable, 75.0, &mut igcl, 64.0);
        assert!(result["message"].as_str().unwrap().contains("sustainedW"));
        assert!(result["message"].as_str().unwrap().contains("no write was sent"));
        assert!(unreadable.sets.is_empty());
        assert!(igcl.writes.is_empty());

        let mut unrestorable = A380PairMock::enabled(64.0, 43.0);
        unrestorable.limits.interval_ms = 0;
        let result = apply_v1(&mut unrestorable, 75.0, &mut igcl, 64.0);
        assert!(result["message"].as_str().unwrap().contains("intervalMs"));
        assert!(result["message"].as_str().unwrap().contains("no write was sent"));
        assert!(unrestorable.sets.is_empty());
        assert!(igcl.writes.is_empty());
    }

    struct V1OutOfRange {
        writes: Vec<f64>,
    }
    impl A380IgclIo for V1OutOfRange {
        fn write_power(&mut self, watts: f64) -> Value {
            self.writes.push(watts * 1000.0);
            json!({"ok": false, "errorCode": "out-of-range", "readBackEqual": false, "message": "out-of-range"})
        }
        fn read_power(&mut self) -> Result<f64, String> { Ok(64.0) }
    }

    #[test]
    fn a380_w_power_75_pair_holds_when_v1_is_out_of_range() {
        let mut sysman = A380PairMock::enabled(64.0, 43.0);
        let mut igcl = V1OutOfRange { writes: Vec::new() };
        let result = apply_v1(&mut sysman, 75.0, &mut igcl, 64.0);
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(igcl.writes, vec![75_000.0], "exactly one V1 call");
        assert_eq!(sysman.sets, vec![(75.0, 75.0, 28000)], "pair is not rolled back");
        assert_eq!(result["driverPowerW"], 64.0);
        assert_eq!(a380_state_power_watts(&result), Some(64.0), "Driver stays the V2 getter");
        assert_ne!(a380_state_power_watts(&result), Some(75.0));
        assert_eq!(result["message"], "PL1 and PL2 set to 75 W; the driver scalar still reports 64 W.");
        let applied = json!({"ok": true, "perControl": {"powerLimitW": result.clone()}});
        let mut finalized = super::super::gpu_apply::finalize_apply_result(applied);
        reattach_a380_power_message(&mut finalized, &result);
        assert_eq!(finalized["perControl"]["powerLimitW"]["ok"], true);
        assert_eq!(finalized["perControl"]["powerLimitW"]["message"], result["message"]);
    }

    #[test]
    fn a380_w_power_65_pair_holds_when_driver_scalar_stays_64() {
        let mut sysman = A380PairMock::enabled(64.0, 43.0);
        let mut igcl = V1OutOfRange { writes: Vec::new() };
        let result = apply_v1(&mut sysman, 65.0, &mut igcl, 64.0);
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(igcl.writes, vec![65_000.0]);
        assert_eq!(sysman.sets.len(), 1);
        assert_eq!(a380_state_power_watts(&result), Some(64.0));
        assert_eq!(result["message"], "PL1 and PL2 set to 65 W; the driver scalar still reports 64 W.");
    }

    #[test]
    fn a380_w_power_v1_drop_of_sustained_reapplies_the_pair_once() {
        let mut sysman = A380PairMock::enabled(64.0, 43.0);
        let before = sysman.limits;
        let landed = super::super::sysman_power::PowerLimits { sustained_w: 75.0, burst_w: 75.0, ..before };
        let dropped = super::super::sysman_power::PowerLimits { sustained_w: 64.0, burst_w: 75.0, ..before };
        // preflight, pair before/recheck/verify, then the post-V1 re-read.
        sysman.reads.extend([Ok(before), Ok(before), Ok(before), Ok(landed), Ok(dropped)]);
        let mut igcl = V1OutOfRange { writes: Vec::new() };
        let result = apply_v1(&mut sysman, 75.0, &mut igcl, 64.0);
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(igcl.writes, vec![75_000.0], "no second V1 write");
        assert_eq!(sysman.sets.len(), 2, "one pair re-apply after V1 moved sustained: {:?}", sysman.sets);
        assert_eq!(sysman.sets[1], (75.0, 75.0, 28000));
        assert_eq!((sysman.limits.sustained_w, sysman.limits.burst_w), (75.0, 75.0));
        assert_eq!(a380_state_power_watts(&result), Some(64.0));
    }

    #[test]
    fn a380_w_power_above_75_percent_and_non_a380_do_not_select_the_pair_path() {
        let raw = json!({"units": "W", "min": 21.0, "max": 64.0, "step": 1.0});
        assert!(a380_accepted_w_route(Some("0x000056a5"), "advanced", true, Some(&raw), 76.0).is_none());
        let percent = json!({"units": "%", "min": 0.0, "max": 100.0, "step": 1.0});
        assert!(a380_accepted_w_route(Some("0x000056a5"), "advanced", true, Some(&percent), 75.0).is_none());
        assert!(a380_accepted_w_route(Some("0x000056a0"), "advanced", true, Some(&raw), 75.0).is_none());
        assert!(matches!(
            a380_accepted_w_route(Some("0x000056a5"), "advanced", true, Some(&raw), 75.0),
            Some(super::super::apply_gates::A380PowerRoute::LegacyV1 { .. })
        ));
        assert!(matches!(
            a380_accepted_w_route(Some("0x000056a5"), "advanced", true, Some(&raw), 64.0),
            Some(super::super::apply_gates::A380PowerRoute::DriverStore)
        ));
        assert!(super::super::apply_gates::is_sysman_primary_power_request(
            &json!({"powerLimitW": 320.0}),
            Some(&json!({"powerLimitW": {"units": "W"}})),
            true,
        ));
        assert!(!super::super::apply_gates::is_sysman_primary_power_request(
            &json!({"powerLimitW": 75.0}),
            Some(&json!({"powerLimitW": {"units": "W"}})),
            true,
        ));
    }

    #[test]
    fn a380_stock_power_restore_keeps_independent_fields_and_chooses_v1_or_v2_once() {
        let mut sysman = A380PairMock::enabled(64.0, 64.0);
        let stock = super::super::tuning_recovery::A380StockPowerRestore {
            sustained_w: 43.0, burst_w: 50.0, igcl_default_w: 43.0,
        };
        let mut routes = Vec::new();
        restore_a380_stock_power_with(&mut sysman, 64.0, &stock, |route, watts| {
            routes.push((watts, matches!(route, A380StockIgclRoute::DriverStore)));
            Ok(())
        }).unwrap();
        assert_eq!(sysman.sets, vec![(43.0, 50.0, 28000)]);
        assert_eq!(routes, vec![(43.0, true)], "at or below raw max uses V2 once");

        let mut sysman = A380PairMock::enabled(64.0, 64.0);
        let raised = super::super::tuning_recovery::A380StockPowerRestore {
            sustained_w: 43.0, burst_w: 43.0, igcl_default_w: 75.0,
        };
        let mut routes = Vec::new();
        restore_a380_stock_power_with(&mut sysman, 43.0, &raised, |route, watts| {
            routes.push((watts, matches!(route, A380StockIgclRoute::LegacyV1)));
            Ok(())
        }).unwrap();
        assert_eq!(routes, vec![(75.0, true)], "above raw max and within 75 W uses exact V1 once");
        assert!(a380_stock_igcl_route(43.0, 76.0).is_err(), "above 75 W sends no extended power write");
    }

    #[test]
    fn a380_stock_power_restores_pair_only_75_and_igcl_default() {
        let mut sysman = A380PairMock::enabled(75.0, 75.0);
        let stock = super::super::tuning_recovery::A380StockPowerRestore {
            sustained_w: 64.0, burst_w: 43.0, igcl_default_w: 64.0,
        };
        let mut driver_writes = Vec::new();
        restore_a380_stock_power_with(&mut sysman, 64.0, &stock, |route, watts| {
            driver_writes.push((matches!(route, A380StockIgclRoute::DriverStore), watts));
            Ok(())
        }).unwrap();
        assert_eq!(sysman.sets, vec![(64.0, 43.0, 28000)]);
        assert_eq!(driver_writes, vec![(true, 64.0)]);
        assert_eq!((sysman.limits.sustained_w, sysman.limits.burst_w), (64.0, 43.0));
    }

    #[test]
    fn a380_stock_power_zero_bdf_v1_bind_refuses_before_any_setter() {
        let rows = [(0x8086u32, 0x56a5, 0, 0, 0)];
        assert!(a380_v0_rows_use_pci_fallback(&rows, 0x8086, 0x56a5), "every v0 BDF is 0,0,0");
        let refused = a380_stock_v1_setter_index(
            Ok((0, true)),
            Err(super::super::legacy_igcl::A380IdentityRefusal {
                stage: super::super::legacy_igcl::A380RefusalStage::V1Pci,
                message: "unused".into(),
            }),
        ).expect_err("PCI fallback is not a setter index");
        assert!(refused.contains("PCI-only fallback"));
        assert!(refused.contains("no power write was sent"));
        let mut sysman = A380PairMock::enabled(64.0, 64.0);
        let stock = super::super::tuning_recovery::A380StockPowerRestore {
            sustained_w: 43.0, burst_w: 43.0, igcl_default_w: 75.0,
        };
        let mut igcl_writes = 0usize;
        let error = restore_a380_stock_power_if_v1_proved(
            &mut sysman, 43.0, &stock, Some(Err(refused)), |_, _| { igcl_writes += 1; Ok(()) },
        ).expect_err("refused V1 bind must not write");
        assert!(error.contains("no power write was sent"), "{error}");
        assert!(sysman.sets.is_empty(), "Sysman pair write must not run: {:?}", sysman.sets);
        assert_eq!(igcl_writes, 0, "IGCL setter must not run");
    }

    #[test]
    fn a380_w_power_apply_arm_removes_power_from_scalar_batch_and_legacy_targets() {
        const SOURCE: &str = include_str!("services.rs");
        let start = SOURCE.find("let mut a380_w_companion").expect("companion flag");
        let end = SOURCE[start..].find("if has_lock && !lock_first").expect("apply arm end") + start;
        let arm = &SOURCE[start..end];
        assert!(arm.contains("legacy_targets.retain(|(key, _)| *key != \"powerLimitW\")"),
            "companion must drop powerLimitW from legacy targets");
        assert!(arm.contains("sysman_power_requested || a380_w_companion"),
            "companion must drop powerLimitW from the scalar batch");
        assert!(arm.contains("a380_should_apply_w_pair(&stored_mode, fresh_range, requested_w)"));
        assert!(arm.contains("expected_identity.vendor == 0x8086 && expected_identity.device == 0x56a5"),
            "the companion mode gate is confined to the A380");
        assert_eq!(arm.matches("a380_w_companion = pair_above_stock").count(), 2,
            "both V1 and V2 use the runtime stock threshold");
    }

    #[test]
    fn panther_lake_waiver_accept_is_held_with_zero_setter_calls() {
        // PTL: held before the IGCL waiver setter and before the settings
        // save that persists waiverAccepted - the closure never runs.
        let mut calls = 0usize;
        let held = gated_waiver_accept(true, || { calls += 1; Ok(()) }).unwrap_err();
        assert_eq!(held, super::super::device_limits::PANTHER_LAKE_TUNING_HELD_MESSAGE);
        assert_eq!(calls, 0, "PTL waiver held before any setter/persist");

        // Non-PTL: applied+persisted exactly once, success reply unchanged.
        let mut calls = 0usize;
        let accepted = gated_waiver_accept(false, || { calls += 1; Ok(()) }).unwrap();
        assert_eq!(accepted, json!({"accepted": true, "required": true}));
        assert_eq!(calls, 1);

        // Non-PTL failure passthrough is unchanged (the channel's Err shape).
        let mut calls = 0usize;
        let failed = gated_waiver_accept(false, || { calls += 1; Err("boom".to_owned()) }).unwrap_err();
        assert_eq!(failed, "boom");
        assert_eq!(calls, 1);
    }

    #[test]
    fn recovered_retest_channels_are_intercepted_only_by_the_native_host() {
        let (_root, store) = fixture();
        for channel in ["recovered-retest-status", "recovered-retest-start"] {
            assert!(invoke(channel, &encode_json(&json!([])).unwrap(),
                ServiceContext { mock_mode: false, ..context(&store) }).is_none(),
                "{channel} must not be intercepted in the service layer");
        }
    }

    #[test]
    fn the_auto_oc_gate_follows_mock_and_elevation_only() {
        let (_root, store) = fixture();
        let live = decode(&invoke("auto-oc-gate", &encode_json(&json!([])).unwrap(), context(&store))
            .unwrap().unwrap()).unwrap().into_json().unwrap();
        assert_eq!(live["preview"], json!(false));
        assert_eq!(live["enabled"], json!(live["elevated"].as_bool().unwrap()),
            "a real host is live exactly when elevated, with no build-kind or env-var request");

        let mock = decode(&invoke("auto-oc-gate", &encode_json(&json!([])).unwrap(),
            ServiceContext { mock_mode: true, ..context(&store) }).unwrap().unwrap())
            .unwrap().into_json().unwrap();
        assert_eq!(mock["preview"], json!(true));
        assert_eq!(mock["enabled"], json!(false));
        assert!(mock["reason"].as_str().unwrap().contains("Mock host"));
    }

    #[test]
    fn negative_voltage_keeps_the_requested_frequency_offset() {
        let mut derived = Some(json!({"gpuFreqOffsetMhz": 172.0, "gpuVoltOffsetV": -0.075}));
        preserve_requested_frequency_offset(&mut derived, None, Some(0.0));
        assert_eq!(derived.unwrap()["gpuFreqOffsetMhz"], 0.0);

        let mut requested = Some(json!({"gpuFreqOffsetMhz": 172.0}));
        preserve_requested_frequency_offset(&mut requested, Some(50.0), Some(0.0));
        assert_eq!(requested.unwrap()["gpuFreqOffsetMhz"], 50.0);

        let mut missing = None;
        preserve_requested_frequency_offset(&mut missing, None, Some(0.0));
        assert!(missing.is_none());
    }

    #[test]
    fn derived_frequency_guard_survives_a_fresh_read_and_clears_on_reset() {
        let key = "pci:derived-frequency-guard";
        forget_frequency_offset_guard(key);
        remember_frequency_offset_guard(key, 0.0);
        let mut apply_state = json!({"gpuFreqOffsetMhz": 172.0});
        apply_frequency_offset_guard(&mut apply_state, key);
        assert_eq!(apply_state["gpuFreqOffsetMhz"], 0.0);

        let mut fresh = json!({"gpuFreqOffsetMhz": 172.0});
        apply_frequency_offset_guard(&mut fresh, key);
        assert_eq!(fresh["gpuFreqOffsetMhz"], 0.0);

        forget_frequency_offset_guard(key);
        fresh["gpuFreqOffsetMhz"] = json!(172.0);
        apply_frequency_offset_guard(&mut fresh, key);
        assert_eq!(fresh["gpuFreqOffsetMhz"], 172.0);
    }
    #[test]
    fn arc_sync_range_intent_requires_the_final_verified_physical_output() {
        let (root, store) = fixture();
        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = "pci:0x00008086:0x0000e20b@3:0.0|display|1234|edid|aabbccdd";
        let values = json!({"minHz": 60.0, "maxHz": 165.0});
        let patch = json!({"arcSyncRange": values});
        let plan = display_apply_plan(patch.as_object().unwrap()).unwrap();
        let mut result = json!({
            "perControl": {"arcSyncRange": {
                "ok": true, "readBackEqual": true, "matched": true,
                "readBackMinHz": 60.0, "readBackMaxHz": 165.0,
            }},
            "displayState": {"deviceKey": device_key, "displays": [{
                "displayKey": display_key, "identityVerified": true, "flags": {"active": true},
                "arcSync": {"profile": "custom", "currentRange": values},
            }]},
        });
        let file = arc_sync_range_store(&store).unwrap();
        result["displayState"]["displays"][0]["arcSync"]["currentRange"]["minHz"] = json!(61.0);
        remember_arc_sync_range(&store, device_key, display_key, &plan, &result).unwrap();
        assert!(file.read().unwrap().is_none());

        result["displayState"]["displays"][0]["arcSync"]["currentRange"] = values.clone();
        let row = result["displayState"]["displays"][0].clone();
        result["displayState"]["displays"] = json!([row, row]);
        remember_arc_sync_range(&store, device_key, display_key, &plan, &result).unwrap();
        assert!(file.read().unwrap().is_none());

        result["displayState"]["displays"] = json!([row]);
        remember_arc_sync_range(&store, device_key, display_key, &plan, &result).unwrap();
        assert_eq!(saved_arc_sync_ranges(file.read().unwrap()).unwrap()[display_key], values);

        for (request, control, profile) in [
            (json!({"variableRefreshRate": false}), "variableRefreshRate", "off"),
            (json!({"vrrMode": "excellent"}), "vrrMode", "excellent"),
            (json!({"variableRefreshRate": true}), "variableRefreshRate", "recommended"),
        ] {
            let plan = display_apply_plan(request.as_object().unwrap()).unwrap();
            result["perControl"][control] = json!({"ok": true, "readBackEqual": true});
            result["displayState"]["displays"][0]["arcSync"]["profile"] = json!(profile);
            remember_arc_sync_range(&store, device_key, display_key, &plan, &result).unwrap();
            assert_eq!(saved_arc_sync_ranges(file.read().unwrap()).unwrap()[display_key], json!(profile));
        }

        let reset = json!({"arcSyncRange": null});
        let plan = display_apply_plan(reset.as_object().unwrap()).unwrap();
        result["displayState"]["displays"][0]["arcSync"]["profile"] = json!("recommended");
        remember_arc_sync_range(&store, device_key, display_key, &plan, &result).unwrap();
        assert!(saved_arc_sync_ranges(file.read().unwrap()).unwrap().is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn native_game_profile_associations_use_the_native_store() {
        let (root, store) = fixture();
        store.invoke("save-profile", &encode_json(&json!([{"id":"p1","deviceKey":"gpu-a"}])).unwrap()).unwrap();
        let game_dir = root.join("steamapps").join("common").join("Fixture Game");
        std::fs::create_dir_all(&game_dir).unwrap();
        let exe = game_dir.join("Cyberpunk2077.exe");
        std::fs::write(&exe, b"fixture only").unwrap();
        let exe_json = json!(exe.to_string_lossy());
        let saved = service(&store, "game-profile-save", json!({
            "profileId": "p1", "exePath": exe_json, "displayName": "Fixture Game", "enabled": true,
        }));
        let associations = saved["associations"].as_array().unwrap();
        assert_eq!(associations.len(), 1);
        assert!(associations[0]["exePath"].as_str().unwrap().ends_with("cyberpunk2077.exe"));
        let deleted = service(&store, "game-profile-delete", json!({"profileId": "p1", "exePath": exe_json}));
        assert!(deleted["associations"].as_array().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn native_catalog_sync_applies_the_game_gate_and_catalog_store() {
        let (root, store) = fixture();
        let game_dir = root.join("steamapps").join("common").join("Fixture Game");
        std::fs::create_dir_all(&game_dir).unwrap();
        let exe = game_dir.join("Cyberpunk2077.exe");
        std::fs::write(&exe, b"fixture only").unwrap();
        let result = service(&store, "game-catalog-sync", json!([{
            "exePath": json!(exe.to_string_lossy()), "displayName": "Cyberpunk 2077",
            "processName": "Cyberpunk2077.exe", "source": "scan",
            "artwork": "data:image/png;base64,AA==", "banner": "data:image/png;base64,AA==",
        }]));
        let catalog = result["catalog"].as_array().unwrap();
        assert_eq!(catalog.len(), 1);
        assert!(catalog[0]["exePath"].as_str().unwrap().ends_with("cyberpunk2077.exe"));
        assert_eq!(catalog[0]["source"], "scan");
        assert_eq!(catalog[0]["artwork"], "data:image/png;base64,AA==");
        assert_eq!(catalog[0]["banner"], "data:image/png;base64,AA==");
        let _ = std::fs::remove_dir_all(root);
    }
    #[cfg(windows)]
    #[test]
    #[ignore = "read-only live inventory probe; writes only the temporary fixture catalog"]
    fn live_games_scan_syncs_the_native_catalog() {
        let (root, store) = fixture();
        let result = invoke("games-scan", &json!({"t":"array","v":[]}), context(&store)).unwrap().unwrap();
        let result = decode(&result).unwrap().into_json().unwrap();
        assert!(result["apps"].is_array());
        assert!(result["sidecarError"].is_null(), "{}", result["sidecarError"]);
        assert!(result["catalog"].is_array());
        assert!(root.join("game-profiles.json").is_file());
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn screen_postprocess_channels_are_native_or_mock_delegated() {
        let (root, store) = fixture();
        let channels = [
            "postprocess-sharpening:get", "postprocess-sharpening:set",
            "postprocess-sharpening:select-window", "postprocess-sharpening:stop-window",
            "postprocess-sharpening:hotkey-get", "postprocess-sharpening:hotkey-set",
            "arc-super-resolution:get", "arc-super-resolution:set",
        ];
        for channel in channels {
            assert!(invoke(channel, &encode_json(&json!([])).unwrap(),
                ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store })
                .expect("mock mode claims the channel").is_err(),
                "{channel} must fail closed in mock mode");
        }
        let get = invoke("postprocess-sharpening:get", &encode_json(&json!([])).unwrap(), context(&store))
            .unwrap().unwrap();
        let global = decode(&get).unwrap().into_json().unwrap();
        assert_eq!(global["value"], json!({"enabled": false, "percentage": 50}));
        assert_eq!(global["provider"], "screen");
        assert_eq!(global["requiresRestart"], false);
        assert_eq!(global["legacyManifestStatus"], "clear");
        // TEST BUILD ONLY: this evaluation build opens both capture providers, so
        // an enabling write is accepted and persists. A release build restores
        // both gates to false and refuses it with SHARPENING_PAUSED_REASON; the
        // inverted invariant test pins that closed shape.
        let enabled = invoke("postprocess-sharpening:set",
            &encode_json(&json!([{"enabled": true, "percentage": 90}])).unwrap(), context(&store)).unwrap().unwrap();
        let enabled = decode(&enabled).unwrap().into_json().unwrap();
        assert_eq!(enabled["value"], json!({"enabled": true, "percentage": 90}));
        assert_eq!(enabled["capturePaused"], json!(false));
        let set = invoke("postprocess-sharpening:set",
            &encode_json(&json!([{"enabled": false, "percentage": 90}])).unwrap(), context(&store)).unwrap().unwrap();
        let set = decode(&set).unwrap().into_json().unwrap();
        assert_eq!(set["value"], json!({"enabled": false, "percentage": 90}));
        assert!(root.join("postprocess-sharpening.json").is_file());
        let asr_enabled = invoke("arc-super-resolution:set", &encode_json(&json!([{"enabled": true}])).unwrap(), context(&store))
            .unwrap().unwrap();
        let asr_enabled = decode(&asr_enabled).unwrap().into_json().unwrap();
        assert_eq!(asr_enabled["value"], json!({"enabled": true}));
        assert_eq!(asr_enabled["asrPaused"], json!(false));
        let asr = invoke("arc-super-resolution:set", &encode_json(&json!([{"enabled": false}])).unwrap(), context(&store))
            .unwrap().unwrap();
        let asr = decode(&asr).unwrap().into_json().unwrap();
        assert_eq!(asr["value"], json!({"enabled": false}));
        assert_eq!(asr["requiresRestart"], false);
        assert_eq!(asr["selection"]["phase"], "idle");
        let stopped = invoke("postprocess-sharpening:stop-window", &encode_json(&json!([])).unwrap(), context(&store))
            .unwrap().unwrap();
        let stopped = decode(&stopped).unwrap().into_json().unwrap();
        assert_eq!(stopped["selection"]["phase"], "idle");
        assert_eq!(stopped["sharpening"]["selection"]["phase"], "idle");
        let hotkey = invoke("postprocess-sharpening:hotkey-get", &encode_json(&json!([])).unwrap(), context(&store))
            .unwrap().unwrap();
        let hotkey = decode(&hotkey).unwrap().into_json().unwrap();
        assert_eq!(hotkey["accelerator"], "Alt+F10");
        assert!(hotkey["registered"].is_boolean());
        let hotkey_set = invoke("postprocess-sharpening:hotkey-set", &encode_json(&json!(["control+f8"])).unwrap(), context(&store))
            .unwrap().unwrap();
        let hotkey_set = decode(&hotkey_set).unwrap().into_json().unwrap();
        assert_eq!(hotkey_set["accelerator"], "Control+F8");
        assert_eq!(hotkey_set["registered"], false);
        assert!(hotkey_set["reason"].as_str().is_some());
        let bad = invoke("postprocess-sharpening:set", &encode_json(&json!([{"enabled": true, "percentage": 101}])).unwrap(), context(&store))
            .unwrap().unwrap_err();
        assert_eq!(bad, "Sharpening requires an enabled flag and a whole percentage from 0 to 100.");
        let payload = invoke("postprocess-sharpening:get", &encode_json(&json!([{}])).unwrap(), context(&store))
            .unwrap().unwrap_err();
        assert_eq!(payload, "postprocess-sharpening:get takes no payload");
        let asr_bad = invoke("arc-super-resolution:set", &encode_json(&json!([{"enabled": true, "method": "xess"}])).unwrap(), context(&store))
            .unwrap().unwrap_err();
        assert_eq!(asr_bad, "Arc Super Resolution requires an enabled flag.");
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn version_payload_carries_version_and_commit() {
        let (root, store) = fixture();
        let result = invoke("app-version", &json!({"t":"array","v":[]}), context(&store)).unwrap().unwrap();
        let payload = decode(&result).unwrap().into_json().unwrap();
        assert_eq!(payload["version"], json!(env!("CARGO_PKG_VERSION")));
        assert!(payload["commit"].as_str().is_some_and(|commit| !commit.is_empty()));
        assert!(invoke("app-version", &json!({"t":"array","v":[{"t":"undefined"}]}), context(&store)).unwrap().is_err());
        let elevated = invoke("app-elevated", &json!({"t":"array","v":[]}), context(&store)).unwrap().unwrap();
        let elevated = decode(&elevated).unwrap().into_json().unwrap();
        assert!(elevated["elevated"].is_boolean());
        assert_eq!(elevated["workerApply"], !elevated["elevated"].as_bool().unwrap());
        assert!(invoke("app-elevated", &json!({"t":"array","v":[{"t":"null"}]}), context(&store)).unwrap().is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn native_system_channels_are_owned_before_the_proxy() {
        let (root, store) = fixture();
        let build = invoke("app:build-info", &json!({"t":"array","v":[]}), context(&store)).unwrap().unwrap();
        assert_eq!(decode(&build).unwrap().into_json().unwrap(), json!({"kind":"dev"}));
        assert!(invoke("driver-info", &json!({"t":"array","v":[]}),
            ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store })
            .expect("mock mode claims the channel").is_err());
        assert!(invoke("open-external", &json!({"t":"array","v":[{"t":"string","v":"https://github.com.evil.example/YamsSE/Arc-Power"}]}), context(&store)).unwrap().is_err());
        assert!(invoke("open-external", &json!({"t":"array","v":[]}), context(&store)).unwrap().is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn recording_folder_uses_the_native_store_location() {
        let (root, store) = fixture();
        let location = root.join("clips");
        let location_text = location.to_str().unwrap();
        let patch = json!([{"location": location_text}]);
        store.invoke("recording-save-settings", &encode_json(&patch).unwrap()).unwrap();
        assert_eq!(recording_folder_path(&store).unwrap(), location_text);
        assert!(invoke("recording-open-folder", &json!({"t":"array","v":[{"t":"boolean","v":true}]}), context(&store)).unwrap().is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn recording_storage_info_uses_the_native_location() {
        let (root, store) = fixture();
        let location = root.join("clips");
        let patch = json!([{"location": location.to_str().unwrap()}]);
        store.invoke("recording-save-settings", &encode_json(&patch).unwrap()).unwrap();
        let reply = invoke("recording-storage-info", &json!({"t":"array","v":[]}), context(&store)).unwrap().unwrap();
        let value = decode(&reply).unwrap().into_json().unwrap();
        assert_eq!(value["location"], json!(location.to_str().unwrap()));
        assert!(value["freeBytes"].is_u64() || value["freeBytes"].is_null());
        assert!(value["totalBytes"].is_u64() || value["totalBytes"].is_null());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn recording_process_list_is_deduplicated_and_sorted() {
        let (root, store) = fixture();
        let reply = invoke("recording-processes-list", &json!({"t":"array","v":[]}), context(&store)).unwrap().unwrap();
        let value = decode(&reply).unwrap().into_json().unwrap();
        let list = value.as_array().unwrap();
        let mut seen = std::collections::HashSet::new();
        for name in list {
            let text = name.as_str().unwrap();
            assert!(text.ends_with(".exe"));
            assert!(text.len() <= 4096);
            assert!(seen.insert(text.to_owned()));
        }
        let lowered = list.iter().map(|name| name.as_str().unwrap().to_lowercase()).collect::<Vec<_>>();
        let mut sorted = lowered.clone(); sorted.sort();
        assert_eq!(lowered, sorted);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn recording_clip_copy_resolves_only_files_inside_the_recording_root() {
        let (root, store) = fixture();
        let folder = root.join("clips");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("clip.mp4"), b"video").unwrap();
        std::fs::write(root.join("outside.mp4"), b"outside").unwrap();
        let patch = json!([{"location": folder.to_str().unwrap()}]);
        store.invoke("recording-save-settings", &encode_json(&patch).unwrap()).unwrap();
        store.invoke("recording-record-clip", &encode_json(&json!([{"relativePath":"clip.mp4"}])).unwrap()).unwrap();
        let listed = native_json(&store, "recording-list-clips", json!([])).unwrap();
        let list = listed.get("result").unwrap_or(&listed).as_array().unwrap();
        let id = list[0]["id"].as_str().unwrap();
        assert_eq!(std::fs::canonicalize(recording_clip_path(&store, id).unwrap()).unwrap(),
            std::fs::canonicalize(folder.join("clip.mp4")).unwrap());
        assert!(recording_clip_path(&store, "short").is_err());
        assert!(recording_clip_path(&store, "does-not-exist").is_err());
        store.invoke("recording-record-clip", &encode_json(&json!([{"relativePath":"../outside.mp4"}])).unwrap()).unwrap();
        let listed = native_json(&store, "recording-list-clips", json!([])).unwrap();
        let traversal = listed.get("result").unwrap_or(&listed).as_array().unwrap().iter()
            .find(|clip| clip["relativePath"] == json!("../outside.mp4")).unwrap()["id"].as_str().unwrap().to_owned();
        assert!(recording_clip_path(&store, &traversal).is_err());
        assert!(invoke("recording-clip-copy", &json!({"t":"array","v":[{"t":"string","v":"short"}]}), context(&store)).unwrap().is_err());
        assert!(invoke("recording-clip-copy", &json!({"t":"array","v":[]}), context(&store)).unwrap().is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn recording_capture_targets_are_native_and_strict() {
        let (root, store) = fixture();
        let reply = invoke("recording-capture-targets", &json!({"t":"array","v":[{"t":"boolean","v":true}]}), context(&store)).unwrap().unwrap();
        let value = decode(&reply).unwrap().into_json().unwrap();
        assert!(value["displays"].is_array());
        assert!(value["windows"].is_array());
        assert!(invoke("recording-capture-targets", &json!({"t":"array","v":[{"t":"string","v":"yes"}]}), context(&store)).unwrap().is_err());
        assert!(invoke("recording-capture-targets", &json!({"t":"array","v":[{},{}]}), context(&store)).unwrap().is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn recording_folder_selection_creates_the_chosen_folder_and_preserves_cancel() {
        let (root, store) = fixture();
        let selected = root.join("chosen");
        let reply = recording_folder_selection(&store, Some(selected.to_str().unwrap().to_owned())).unwrap();
        assert_eq!(reply["canceled"], json!(false));
        assert_eq!(reply["location"], json!(selected.to_str().unwrap()));
        assert!(selected.is_dir());
        let canceled = recording_folder_selection(&store, None).unwrap();
        assert_eq!(canceled["canceled"], json!(true));
        assert!(canceled["settings"].is_object());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn game_catalog_add_and_cancel_use_the_native_store() {
        let (root, store) = fixture();
        let game = root.join("Game.exe");
        std::fs::write(&game, b"fixture").unwrap();
        let added = add_game_catalog_path(&store, game.to_str().unwrap()).unwrap();
        assert_eq!(added["canceled"], json!(false));
        assert!(added["catalog"].as_array().unwrap().iter()
            .any(|entry| entry["exePath"].as_str().is_some_and(|path| path.eq_ignore_ascii_case(game.to_str().unwrap()))));
        let canceled = game_catalog_canceled(&store).unwrap();
        assert_eq!(canceled["canceled"], json!(true));
        assert_eq!(canceled["catalog"].as_array().unwrap().len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn dialog_handlers_reject_payloads_before_showing_ui() {
        let (root, store) = fixture();
        assert!(invoke("recording-choose-folder", &json!({"t":"array","v":[{"t":"boolean","v":true}]}), context(&store)).unwrap().is_err());
        assert!(invoke("game-catalog-add", &json!({"t":"array","v":[{"t":"boolean","v":true}]}), context(&store)).unwrap().is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn read_only_store_channels_are_native_and_shaped() {
        let (root, store) = fixture();
        let profiles = decode(&invoke("profiles-list", &json!({"t":"array","v":[]}), context(&store)).unwrap().unwrap()).unwrap().into_json().unwrap();
        assert!(profiles["profiles"].is_array());
        assert!(profiles["settings"].is_object());
        let device = decode(&invoke("device-get", &json!({"t":"array","v":[]}), context(&store)).unwrap().unwrap()).unwrap().into_json().unwrap();
        assert!(device.get("deviceId").is_some());
        assert!(device.get("deviceKey").is_some());
        let catalog = decode(&invoke("game-catalog-list", &json!({"t":"array","v":[]}), context(&store)).unwrap().unwrap()).unwrap().into_json().unwrap();
        assert!(catalog["catalog"].is_array());
        assert!(catalog["settings"].is_array());
        let associations = decode(&invoke("game-profiles-list", &json!({"t":"array","v":[]}), context(&store)).unwrap().unwrap()).unwrap().into_json().unwrap();
        assert!(associations["associations"].is_array());
        let reports = decode(&invoke("stability-reports-list", &json!({"t":"array","v":[]}), context(&store)).unwrap().unwrap()).unwrap().into_json().unwrap();
        assert!(reports.is_array());
        let latest = decode(&invoke("stability-report-latest", &json!({"t":"array","v":[]}), context(&store)).unwrap().unwrap()).unwrap().into_json().unwrap();
        assert!(latest.is_null());
        // Layouts: the same native dispatcher owns the snapshot read and the
        // mutations, so the channel answers natively in a non-mock run.
        let layouts = decode(&invoke("overlay-layouts-list", &json!({"t":"array","v":[]}), context(&store)).unwrap().unwrap()).unwrap().into_json().unwrap();
        assert_eq!(layouts["schemaVersion"], 1);
        assert_eq!(layouts["activeId"], "default");
        assert_eq!(layouts["layouts"].as_array().unwrap().len(), 1);
        assert_eq!(layouts["layouts"][0]["id"], "default");
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn game_session_channels_are_native_and_delegate_in_mock_mode() {
        let (root, store) = fixture();
        let session = json!({
            "id": "a", "catalogPath": "c:\\games\\game.exe",
            "endMs": 1_700_000_000_000_u64, "durationMs": 1000,
            "fpsSampleCount": 0, "sampledMeanFps": null,
        });
        native_json(&store, "game-session-append", json!([session])).unwrap();
        let list = decode(&invoke("game-session-list", &json!({"t":"array","v":[]}), context(&store)).unwrap().unwrap()).unwrap().into_json().unwrap();
        assert_eq!(list.as_array().unwrap().len(), 1);
        assert_eq!(list[0]["id"], "a");
        let latest = decode(&invoke("game-session-latest", &json!({"t":"array","v":[]}), context(&store)).unwrap().unwrap()).unwrap().into_json().unwrap();
        assert_eq!(latest["c:\\games\\game.exe"]["id"], "a");
        let mock = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        for channel in ["game-session-list", "game-session-latest"] {
            assert!(invoke(channel, &json!({"t":"array","v":[]}), mock).expect("mock mode claims the channel").is_err(),
                "{channel} fails closed in mock mode");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn overlay_layout_channels_are_native_and_delegate_only_for_mock_or_unsafe_payloads() {
        use super::super::overlay_layout_channels::CHANNELS;
        let (root, store) = fixture();
        let mock = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        let list_args = encode_json(&json!([])).unwrap();

        // All five channels answer natively outside mock mode, and the snapshot
        // read is the same shape the handler replies with.
        let snapshot = decode(&invoke("overlay-layouts-list", &list_args, context(&store)).unwrap().unwrap()).unwrap();
        let snapshot = snapshot.into_json().unwrap();
        assert_eq!(snapshot.as_object().unwrap().keys().map(String::as_str).collect::<Vec<_>>(),
            ["schemaVersion", "activeId", "layouts"]);
        assert_eq!(snapshot["activeId"], "default");
        let saved = decode(&invoke("overlay-layout-save", &encode_json(&json!([{"id":"custom","name":"Game"}]))
            .unwrap(), context(&store)).unwrap().unwrap()).unwrap().into_json().unwrap();
        assert_eq!(saved["layouts"][1]["id"], "custom");
        let renamed = decode(&invoke("overlay-layout-rename", &encode_json(&json!([{"id":"custom","name":"Renamed"}]))
            .unwrap(), context(&store)).unwrap().unwrap()).unwrap().into_json().unwrap();
        assert_eq!(renamed["layouts"][1]["name"], "Renamed");
        let selected = decode(&invoke("overlay-layout-select", &encode_json(&json!(["custom"]))
            .unwrap(), context(&store)).unwrap().unwrap()).unwrap().into_json().unwrap();
        assert_eq!(selected["activeId"], "custom");
        let deleted = decode(&invoke("overlay-layout-delete", &encode_json(&json!(["custom"]))
            .unwrap(), context(&store)).unwrap().unwrap()).unwrap().into_json().unwrap();
        assert_eq!(deleted["layouts"].as_array().unwrap().len(), 1);
        // A landed mutation published the settings it applied.
        assert_eq!(store.settings_store().load_settings_sync().unwrap().unwrap()["overlayPosition"], "top-left");

        // Mock mode keeps the compatibility service for every channel.
        for channel in CHANNELS {
            assert!(invoke(channel, &list_args, mock).expect("mock mode claims the channel").is_err(),
                "{channel} fails closed in mock mode");
        }

        // Direct special-number and bigint values in fields with known JS
        // coercions are handled natively. A top-level null keeps its TypeError.
        let exotic_save = [
            json!({"t":"array","v":[{"t":"object","v":[["id",{"t":"undefined"}],["scale",{"t":"number","v":"NaN"}]]}]}),
            json!({"t":"array","v":[{"t":"object","v":[["id",{"t":"bigint","v":"123"}]]}]}),
            json!({"t":"array","v":[{"t":"object","v":[["id",{"t":"string","v":"x"}],["background",{"t":"object","v":[["opacity",{"t":"number","v":"Infinity"}]]}]]}]}),
            json!({"t":"array","v":[{"t":"null"}]}),
        ];
        for args in &exotic_save[..3] { assert!(invoke("overlay-layout-save", args, context(&store)).is_some(), "safe coercion stays native {args}"); }
        assert!(invoke("overlay-layout-save", &exotic_save[3], context(&store)).is_none(), "null keeps its TypeError");
        let unsafe_number = json!({"t":"array","v":[{"t":"object","v":[["id",{"t":"string","v":"unsafe"}],["scale",{"t":"object","v":[["toString",{"t":"string","v":"shadowed"}]]}]]}]});
        assert!(invoke("overlay-layout-save", &unsafe_number, context(&store)).is_none(), "ambiguous numeric coercion delegates");
        // The destructuring TypeError must keep its own message.
        assert!(invoke("overlay-layout-rename", &json!({"t":"array","v":[{"t":"null"}]}), context(&store)).is_none());
        // A non-string id can never match a layout: the same not-found error.
        let weird = json!({"t":"array","v":[{"t":"object","v":[["id",{"t":"number","v":"NaN"}],["name",{"t":"bigint","v":"123"}]]}]});
        let error = invoke("overlay-layout-rename", &weird, context(&store)).unwrap().unwrap_err();
        assert_eq!(error, "Overlay layout not found");
        // An explicit undefined member is the handler's "absent" value, so it
        // stays native: it inherits the same defaults an omitted field does.
        let absent = json!({"t":"array","v":[{"t":"object","v":[["id",{"t":"string","v":"absent"}],["name",{"t":"undefined"}]]}]});
        let reply = decode(&invoke("overlay-layout-save", &absent, context(&store)).unwrap().unwrap()).unwrap().into_json().unwrap();
        assert_eq!(reply["layouts"][1]["name"], "Default");
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn health_channel_is_native_and_wire_encoded() {
        let (root, store) = fixture();
        let reply = invoke("health", &encode_json(&json!([])).unwrap(), context(&store))
            .expect("health is native").expect("health must answer");
        let report = decode(&reply).unwrap().into_json().unwrap();
        assert_eq!(report["backend"], json!("igcl"));
        assert_eq!(report["igclLoaded"], json!(true));
        assert!(report.get("driverVersion").is_some());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn native_settings_patch_replies_are_wire_encoded_for_the_renderer_bridge() {
        // The renderer decodes EVERY bridge reply with decodeWire. A native
        // settings patch used to return its plain settings object here, so the
        // Settings page reported "Invalid wire value" for every native key
        // while delegated keys (whose reply comes from the broker) worked.
        let (root, store) = fixture();
        std::fs::write(root.join("settings.json"),
            br#"{"schemaVersion":3,"theme":"dark","startMinimized":false}"#).unwrap();
        let reply = service(&store, "profiles-settings-save", json!({"startMinimized": true}));
        assert_eq!(reply["startMinimized"], json!(true));
        assert_eq!(reply["theme"], json!("dark"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn amd_static_compute_units_match_published_models() {
        assert_eq!(amd_compute_units_of("AMD Radeon RX 9070 XT"), Some(64));
        assert_eq!(amd_compute_units_of("Radeon (TM) RX 9070 GRE 12GB"), Some(48));
        assert_eq!(amd_compute_units_of("AMD Radeon RX 9070 16GB"), Some(56));
        assert_eq!(amd_compute_units_of("Radeon RX 9060 XT"), Some(32));
        assert_eq!(amd_compute_units_of("Radeon RX 9060"), Some(28));
        assert_eq!(amd_compute_units_of("Radeon RX 9050"), Some(16));
        assert_eq!(amd_compute_units_of("Radeon RX 7900 XTX"), None);
    }
    #[test]
    fn settings_patch_channel_is_native_only_for_the_phase1_key_set() {
        let (root, store) = fixture();
        let mock = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        for patch in [json!({"theme":"light"}), json!({"startWithWindows":true}), json!({"arcSleep":{"idleEnabled":true}})] {
            let args = encode_json(&json!([patch])).unwrap();
            assert!(invoke("profiles-settings-save", &args, mock).expect("mock mode claims the channel").is_err(),
                "mock mode fails closed");
        }
        // Every React-owned key, and every mixed patch, delegates the WHOLE
        // patch before the settings file is read or written.
        let settings_path = root.join("settings.json");
        std::fs::write(&settings_path, br#"{"schemaVersion":3,"theme":"red"}"#).unwrap();
        let before = std::fs::read(&settings_path).unwrap();
        let before_modified = std::fs::metadata(&settings_path).unwrap().modified().unwrap();
        let mut patches: Vec<Value> = crate::backend::settings_patch::DELEGATED_KEYS.iter()
            .map(|key| json!({(*key): true})).collect();
        patches.push(json!({"startWithWindows":true,"reactOnlyA":true}));
        patches.push(json!({"activeProfileIds":{"gpu-a":"p1"},"reactOnlyB":true}));
        patches.push(json!({"theme":"red","reactOnlyC":true}));
        patches.push(json!({"arcSleep":{"idleFps":45},"reactOnlyD":true}));
        patches.push(json!({"notAKey":1}));
        for patch in patches {
            let args = encode_json(&json!([patch])).unwrap();
            assert!(invoke("profiles-settings-save", &args, context(&store)).is_none(), "{patch} delegates");
        }
        assert_eq!(std::fs::read(&settings_path).unwrap(), before);
        assert_eq!(std::fs::metadata(&settings_path).unwrap().modified().unwrap(), before_modified);
        // A delegated patch must not even populate the settings cache.
        assert_eq!(store.settings_store().load_settings_sync().unwrap(), None);

        // A Phase-1 patch is answered natively - including a store read failure
        // - so the arm never falls back to Electron once it owns the payload.
        // The registration write itself is driven through settings_patch's own
        // seam: a real Run/task registration has no place in the test suite.
        std::fs::write(&settings_path, b"not a settings document").unwrap();
        let invalid = invoke("profiles-settings-save", &encode_json(&json!([{"theme":"light"}])).unwrap(),
            context(&store));
        assert!(invalid.expect("Phase-1 patches are native").is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn profile_write_channels_are_native_and_defer_in_mock_mode() {
        let (root, store) = fixture();
        let mock = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        let export_args = encode_json(&json!([])).unwrap();
        let save_args = encode_json(&json!([{
            "id": "p1", "name": "  Native  ", "ocOnBoot": true,
            "createdAt": "2026-01-01T00:00:00.000Z",
            "deviceKey": "gpu-a", "deviceName": "B580",
            "extension": {"keep": true},
            "settings": {"powerLimitW": 210},
        }]))
        .unwrap();
        let delete_args = encode_json(&json!(["p1"])).unwrap();
        let update_mock_args = encode_json(&json!([{}])).unwrap();
        let import_args = encode_json(&json!([{
            "format": "arc-power-profile-transfer", "schemaVersion": 1, "profiles": [],
        }]))
        .unwrap();
        // profiles-save is store-only and stays native in mock mode.
        for (channel, args) in [
            ("profiles-export", &export_args),
            ("profiles-update-settings", &update_mock_args),
            ("profiles-delete", &delete_args),
            ("profiles-import", &import_args),
        ] {
            assert!(invoke(channel, args, mock).expect("mock mode claims the channel").is_err(),
                "{channel} fails closed in mock mode");
        }
        let saved = invoke("profiles-save", &save_args, context(&store))
            .unwrap()
            .unwrap();
        let saved = decode(&saved).unwrap().into_json().unwrap();
        assert_eq!(saved["profiles"][0]["name"], "Native");
        assert_eq!(saved["profiles"][0]["settings"]["powerLimitW"], 210);
        native_json(&store, "save-profile", json!([{
            "id":"p1","name":"Native","createdAt":"2026-01-01T00:00:00.000Z",
            "schemaVersion":7,"deviceKey":"gpu-a","deviceName":"B580","ocOnBoot":true,
            "extension":{"keep":true},"settings":{"powerLimitW":210},
        }])).unwrap();
        let expected = native_json(&store, "load-profiles", json!([])).unwrap()
            .as_array().unwrap()[0].clone();
        let update = |device_key: &str, snapshot: &Value, settings: Value| {
            invoke("profiles-update-settings", &encode_json(&json!([{
                "id":"p1","deviceKey":device_key,"expectedProfile":snapshot,"settings":settings,
            }])).unwrap(), context(&store))
                .unwrap().unwrap()
        };
        let updated = decode(&update("gpu-a", &expected, json!({"powerLimitW":220})))
            .unwrap().into_json().unwrap();
        assert_eq!(updated["status"], "updated");
        assert_eq!(updated["profiles"][0]["extension"], json!({"keep":true}));
        assert_eq!(updated["profiles"][0]["settings"]["powerLimitW"], 220);
        let stale = decode(&update("gpu-a", &expected, json!({"powerLimitW":230})))
            .unwrap().into_json().unwrap();
        assert_eq!(stale, json!({"status":"conflict","reason":"stale"}));
        let wrong_owner = decode(&update("gpu-b", &expected, json!({"powerLimitW":230})))
            .unwrap().into_json().unwrap();
        assert_eq!(wrong_owner, json!({"status":"conflict","reason":"owner-mismatch"}));
        let deleted = invoke("profiles-delete", &delete_args, context(&store))
            .unwrap()
            .unwrap();
        let deleted = decode(&deleted).unwrap().into_json().unwrap();
        assert_eq!(deleted["profiles"], json!([]));
        let after_delete = decode(&update("gpu-a", &expected, json!({"powerLimitW":230})))
            .unwrap().into_json().unwrap();
        assert_eq!(after_delete, json!({"status":"conflict","reason":"not-found"}));
        assert!(native_json(&store, "load-profiles", json!([])).unwrap().as_array().unwrap().is_empty());
        assert!(invoke("profiles-delete", &json!({"t":"array","v":[]}), context(&store))
            .unwrap()
            .is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn profile_settings_update_waits_for_import_mutation_gate_and_rechecks_snapshot() {
        use std::sync::mpsc;
        use std::time::Duration;

        let _scenario = super::super::settings_patch::PROFILE_QUEUE_INTERLEAVING_TEST_LOCK.lock().unwrap();
        let (root, store) = fixture();
        native_json(&store, "save-profile", json!([{
            "id": "p1", "name": "Native",
            "createdAt": "2026-01-01T00:00:00.000Z",
            "deviceKey": "gpu-a", "deviceName": "B580",
            "settings": {"powerLimitW": 210},
        }])).unwrap();
        let expected = native_json(&store, "load-profiles", json!([])).unwrap()
            .as_array().unwrap()[0].clone();
        let update_args = encode_json(&json!([{
            "id": "p1", "deviceKey": "gpu-a", "expectedProfile": expected,
            "settings": {"powerLimitW": 220},
        }])).unwrap();

        std::thread::scope(|scope| {
            let (import_snapshot_tx, import_snapshot_rx) = mpsc::channel();
            let (release_import_tx, release_import_rx) = mpsc::channel();
            let import_store = &store;
            scope.spawn(move || {
                super::super::settings_patch::with_save_queue(|| {
                    // This is the import transaction's pre-image. It must
                    // remain protected until its replacement is committed.
                    let mut imported = native_json(import_store, "load-profiles", json!([]))?;
                    imported[0]["settings"]["powerLimitW"] = json!(230);
                    import_snapshot_tx.send(()).unwrap();
                    release_import_rx.recv().unwrap();
                    native_json(import_store, "save-profiles", json!([imported]))?;
                    Ok(())
                }).unwrap();
            });
            import_snapshot_rx.recv_timeout(Duration::from_secs(2)).unwrap();

            let (update_started_tx, update_started_rx) = mpsc::channel();
            let (update_done_tx, update_done_rx) = mpsc::channel();
            let update_store = &store;
            scope.spawn(move || {
                update_started_tx.send(()).unwrap();
                let reply = invoke("profiles-update-settings", &update_args, context(update_store))
                    .unwrap().unwrap();
                update_done_tx.send(decode(&reply).unwrap().into_json().unwrap()).unwrap();
            });
            update_started_rx.recv_timeout(Duration::from_secs(2)).unwrap();

            // If the editor update does not take the same operation-level
            // queue, it can succeed against this pre-import snapshot.
            let early_update = match update_done_rx.recv_timeout(Duration::from_secs(1)) {
                Ok(update) => Some(update),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(error) => panic!("update worker disconnected: {error}"),
            };
            release_import_tx.send(()).unwrap();
            let update = early_update.unwrap_or_else(|| {
                update_done_rx.recv_timeout(Duration::from_secs(2)).unwrap()
            });
            assert_eq!(
                update["status"], "conflict",
                "an editor opened before the import must not report a successful stale write"
            );
            assert_eq!(update["reason"], "stale");
        });

        let profiles = native_json(&store, "load-profiles", json!([])).unwrap();
        assert_eq!(profiles[0]["settings"]["powerLimitW"], 230);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn profile_save_waits_for_import_preimage_commit_and_preserves_new_row() {
        use std::sync::mpsc;
        use std::time::Duration;

        let _scenario = super::super::settings_patch::PROFILE_QUEUE_INTERLEAVING_TEST_LOCK.lock().unwrap();
        let (root, store) = fixture();
        let save_args = encode_json(&json!([{
            "id": "concurrent-save",
            "name": "Saved after import",
            "createdAt": "2026-01-01T00:00:00.000Z",
            "deviceKey": "gpu-b",
            "ocOnBoot": false,
            "settings": {"powerLimitW": 210},
        }])).unwrap();

        std::thread::scope(|scope| {
            let (import_snapshot_tx, import_snapshot_rx) = mpsc::channel();
            let (release_import_tx, release_import_rx) = mpsc::channel();
            let import_store = &store;
            scope.spawn(move || {
                super::super::settings_patch::with_save_queue(|| {
                    // Model the import's full-document replacement from the
                    // pre-image it read while owning the shared operation gate.
                    let mut imported = native_json(import_store, "load-profiles", json!([]))?;
                    imported.as_array_mut().unwrap().push(json!({
                        "id": "imported-profile",
                        "name": "Imported",
                        "createdAt": "2026-01-01T00:00:00.000Z",
                        "deviceKey": "gpu-a",
                        "settings": {"powerLimitW": 180},
                    }));
                    import_snapshot_tx.send(()).unwrap();
                    release_import_rx.recv().unwrap();
                    native_json(import_store, "save-profiles", json!([imported]))?;
                    Ok(())
                }).unwrap();
            });
            import_snapshot_rx.recv_timeout(Duration::from_secs(2)).unwrap();

            let (save_started_tx, save_started_rx) = mpsc::channel();
            let (save_done_tx, save_done_rx) = mpsc::channel();
            let save_store = &store;
            scope.spawn(move || {
                save_started_tx.send(()).unwrap();
                let reply = invoke("profiles-save", &save_args, context(save_store))
                    .unwrap().unwrap();
                save_done_tx.send(decode(&reply).unwrap().into_json().unwrap()).unwrap();
            });
            save_started_rx.recv_timeout(Duration::from_secs(2)).unwrap();

            let early_save = match save_done_rx.recv_timeout(Duration::from_secs(1)) {
                Ok(result) => Some(result),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(error) => panic!("save worker disconnected: {error}"),
            };
            release_import_tx.send(()).unwrap();
            let save_result = early_save.clone().unwrap_or_else(|| {
                save_done_rx.recv_timeout(Duration::from_secs(2)).unwrap()
            });

            assert!(
                early_save.is_none(),
                "profiles-save must wait until the import commits its pre-image"
            );
            assert!(save_result["profiles"].as_array().unwrap()
                .iter().any(|profile| profile["id"] == "concurrent-save"));
        });

        let profiles = native_json(&store, "load-profiles", json!([])).unwrap();
        assert!(profiles.as_array().unwrap()
            .iter().any(|profile| profile["id"] == "concurrent-save"));
        assert!(profiles.as_array().unwrap()
            .iter().any(|profile| profile["id"] == "imported-profile"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn profile_rename_waits_for_import_preimage_commit_and_preserves_both_changes() {
        use std::sync::mpsc;
        use std::time::Duration;

        let _scenario = super::super::settings_patch::PROFILE_QUEUE_INTERLEAVING_TEST_LOCK.lock().unwrap();
        let (root, store) = fixture();
        native_json(&store, "save-profile", json!([{
            "id": "p1",
            "name": "Before",
            "createdAt": "2026-01-01T00:00:00.000Z",
            "deviceKey": "gpu-a",
            "settings": {"powerLimitW": 210},
        }])).unwrap();
        let rename_args = encode_json(&json!(["p1", "Renamed"])).unwrap();

        std::thread::scope(|scope| {
            let (import_snapshot_tx, import_snapshot_rx) = mpsc::channel();
            let (release_import_tx, release_import_rx) = mpsc::channel();
            let import_store = &store;
            scope.spawn(move || {
                super::super::settings_patch::with_save_queue(|| {
                    let mut imported = native_json(import_store, "load-profiles", json!([]))?;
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
                    native_json(import_store, "save-profiles", json!([imported]))?;
                    Ok(())
                }).unwrap();
            });
            import_snapshot_rx.recv_timeout(Duration::from_secs(2)).unwrap();

            let (rename_started_tx, rename_started_rx) = mpsc::channel();
            let (rename_done_tx, rename_done_rx) = mpsc::channel();
            let rename_store = &store;
            scope.spawn(move || {
                rename_started_tx.send(()).unwrap();
                let result = invoke("profiles-rename", &rename_args, context(rename_store))
                    .unwrap().map(|reply| decode(&reply).unwrap().into_json().unwrap());
                rename_done_tx.send(result).unwrap();
            });
            rename_started_rx.recv_timeout(Duration::from_secs(2)).unwrap();

            let early_rename = match rename_done_rx.recv_timeout(Duration::from_secs(1)) {
                Ok(result) => Some(result),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(error) => panic!("rename worker disconnected: {error}"),
            };
            release_import_tx.send(()).unwrap();
            let rename_result = early_rename.clone().unwrap_or_else(|| {
                rename_done_rx.recv_timeout(Duration::from_secs(2)).unwrap()
            });

            assert!(
                early_rename.is_none(),
                "profiles-rename must wait until the import commits its pre-image"
            );
            assert!(rename_result.is_ok());
        });

        let profiles = native_json(&store, "load-profiles", json!([])).unwrap();
        assert_eq!(profiles[0]["name"], "Renamed");
        assert_eq!(profiles[0]["settings"]["powerLimitW"], 230);
        assert!(profiles.as_array().unwrap().iter()
            .any(|profile| profile["id"] == "imported-profile"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn profile_delete_cleans_native_game_associations() {
        let (root, store) = fixture();
        let saved = invoke(
            "profiles-save",
            &encode_json(&json!([{
                "id": "p1", "name": "Game", "ocOnBoot": false,
                "createdAt": "2026-01-01T00:00:00.000Z", "settings": {},
            }]))
            .unwrap(),
            context(&store),
        )
        .unwrap()
        .unwrap();
        assert_eq!(decode(&saved).unwrap().into_json().unwrap()["profiles"][0]["id"], "p1");
        let game_dir = root.join("steamapps").join("common").join("Fixture Game");
        std::fs::create_dir_all(&game_dir).unwrap();
        let exe = game_dir.join("Cyberpunk2077.exe");
        std::fs::write(&exe, b"fixture only").unwrap();
        let associated = service(&store, "game-profile-save", json!({
            "profileId": "p1", "exePath": json!(exe.to_string_lossy()),
            "displayName": "Fixture Game", "enabled": true,
        }));
        assert_eq!(associated["associations"].as_array().unwrap().len(), 1);
        let deleted = invoke(
            "profiles-delete",
            &encode_json(&json!(["p1"])).unwrap(),
            context(&store),
        )
        .unwrap()
        .unwrap();
        assert_eq!(decode(&deleted).unwrap().into_json().unwrap()["profiles"], json!([]));
        let associations = invoke(
            "game-profiles-list",
            &json!({"t":"array","v":[]}),
            context(&store),
        )
        .unwrap()
        .unwrap();
        let associations = decode(&associations).unwrap().into_json().unwrap();
        assert_eq!(associations["associations"], json!([]));
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn profile_rename_preserves_the_store_contract() {
        let (root, store) = fixture();
        native_json(&store, "save-profile", json!([{"id":"p1","name":"Old","deviceKey":"pci:x"}])).unwrap();
        let renamed = invoke("profiles-rename", &encode_json(&json!(["p1","  New  "])).unwrap(), context(&store)).unwrap().unwrap();
        let renamed = decode(&renamed).unwrap().into_json().unwrap();
        assert_eq!(renamed["profiles"][0]["name"], "New");
        assert_eq!(renamed["profiles"][0]["deviceKey"], "pci:x");
        assert!(invoke("profiles-rename", &encode_json(&json!(["missing","Name"])).unwrap(), context(&store)).unwrap().is_err());
        assert!(invoke("profiles-rename", &encode_json(&json!(["p1"," "])).unwrap(), context(&store)).unwrap().is_err());
        assert!(invoke("profiles-rename", &encode_json(&json!(["p1"])).unwrap(), context(&store)).unwrap().is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn oc_mode_persists_scalar_and_per_device_settings() {
        let mut settings = json!({"ocMode":"stock"});
        assert_eq!(oc_mode_get(&settings, None)["ocMode"], "stock");
        assert_eq!(oc_mode_set(&mut settings, "advanced", None)["ocMode"], "advanced");
        assert_eq!(oc_mode_set(&mut settings, "stock", Some("pci:x"))["deviceKey"], "pci:x");
        assert_eq!(oc_mode_get(&settings, Some("pci:x"))["ocMode"], "stock");
        assert_eq!(oc_mode_get(&settings, Some("pci:y"))["ocMode"], "advanced");
        let invalid = json!({"ocMode":"bogus","ocModes":{"pci:x":"nope"}});
        assert_eq!(oc_mode_get(&invalid, None)["ocMode"], "stock");
        assert_eq!(oc_mode_get(&invalid, Some("pci:x"))["ocMode"], "stock");
    }

    #[test]
    fn oc_mode_channel_reads_the_scalar_without_hardware() {
        let (root, store) = fixture();
        let result = invoke("oc-mode-get", &encode_json(&json!([null])).unwrap(), context(&store)).unwrap().unwrap();
        assert_eq!(decode(&result).unwrap().into_json().unwrap()["ocMode"], "advanced");
        assert!(invoke("oc-mode-get", &encode_json(&json!([])).unwrap(), context(&store)).unwrap().is_err());
        assert!(invoke("oc-mode-get", &encode_json(&json!(["bad"])).unwrap(), context(&store)).unwrap().is_err());
        assert!(invoke("oc-mode-set", &encode_json(&json!(["bogus", null, null, null])).unwrap(), context(&store)).unwrap().is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn oc_mode_channels_proxy_in_mock_mode() {
        // Mock runs must not split ownership of the OC mode between the
        // native settings store and Electron's MockBackend caps - the Tuning
        // toggle re-reads caps and would snap back otherwise.
        let (root, store) = fixture();
        let mock = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        let get = encode_json(&json!([null])).unwrap();
        let set = encode_json(&json!(["stock", null, null, "advanced"])).unwrap();
        let read = invoke("oc-mode-get", &get, mock).expect("mock owns the read").unwrap();
        assert_eq!(decode(&read).unwrap().into_json().unwrap()["ocMode"], "advanced");
        let written = invoke("oc-mode-set", &set, mock).expect("mock owns the write").unwrap();
        assert_eq!(decode(&written).unwrap().into_json().unwrap()["ocMode"], "stock");
        // The no-id form owns the scalar fallback, exactly like the JS mock.
        let saved = native_json(&store, "load-settings", json!([])).unwrap();
        assert_eq!(saved["ocMode"], "stock");
        // The real host still claims both channels and persists the write.
        // The mock above already persisted the scalar, so the host reads stock.
        let read = invoke("oc-mode-get", &get, context(&store)).unwrap().unwrap();
        assert_eq!(decode(&read).unwrap().into_json().unwrap()["ocMode"], "stock");
        let written = invoke("oc-mode-set", &set, context(&store)).unwrap().unwrap();
        assert_eq!(decode(&written).unwrap().into_json().unwrap()["ocMode"], "stock");
        let saved = native_json(&store, "load-settings", json!([])).unwrap();
        assert_eq!(saved["ocMode"], "stock");
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn list_devices_is_mock_owned_in_mock_mode() {
        let (root, store) = fixture();
        let reply = invoke("list-devices", &json!({"t":"array","v":[]}),
            ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store })
            .expect("mock owns list-devices").unwrap();
        let devices = decode(&reply).unwrap().into_json().unwrap();
        assert!(devices.as_array().is_some_and(|rows| !rows.is_empty()));
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn device_selection_channels_proxy_in_mock_mode() {
        let (root, store) = fixture();
        let mock = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        // device-set is mock-owned (it persists the selection); the other
        // selection channels have no mock implementation and fail closed.
        assert!(invoke("device-set", &encode_json(&json!([0])).unwrap(), mock)
            .expect("mock owns device-set").is_ok());
        for (channel, payload) in [
            ("device-preferred-get", json!([])),
            ("device-selection-generation-get", json!([])),
            ("device-selection-request", json!(["pci:gpu"])),
            ("device-selection-push", json!([{"deviceId": 0, "deviceKey": null, "caps": {}, "state": {}}])),
        ] {
            assert!(invoke(channel, &encode_json(&payload).unwrap(), mock)
                .expect("mock mode claims the channel").is_err(), "{channel}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn gpu_commands_proxy_in_mock_mode_and_validate_device_ids() {
        let (root, store) = fixture();
        let encoded = encode_json(&json!([0])).unwrap();
        let mock = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        assert!(invoke("get-capabilities", &encoded, mock).expect("mock owns caps").is_ok());
        assert!(invoke("get-current-settings", &encoded, mock).expect("mock owns state").is_ok());
        assert!(invoke("get-capabilities", &json!({"t":"array","v":[]}), context(&store)).unwrap().is_err());
        assert!(invoke("get-current-settings", &json!({"t":"array","v":[-1]}), context(&store)).unwrap().is_err());
        assert_eq!(device_id_arg("test", &encoded).unwrap(), 0);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn native_caps_are_stock_only() {
        assert_eq!(stock_waiver(&json!({}), "pci:x"), Some(false));
        assert_eq!(stock_waiver(&json!({"waiverAccepted":true}), "pci:x"), Some(true));
        assert_eq!(stock_waiver(&json!({"ocMode":"advanced"}), "pci:x"), None);
        assert_eq!(stock_waiver(&json!({"ocMode":"advanced","ocModes":{"pci:x":"stock"}}), "pci:x"), Some(false));
        assert_eq!(stock_waiver(&json!({"ocMode":"stock","ocModes":{"pci:x":"advanced"}}), "pci:x"), None);
        assert_eq!(stock_waiver(&json!({"ocModes":{"pci:y":"advanced"}}), "pci:x"), Some(false));
    }
    #[test]
    fn advanced_mode_acceptance_is_native_and_persisted() {
        let (root, store) = fixture();
        let empty = json!({"t":"array","v":[]});
        let get = invoke("advanced-mode-accepted-get", &empty, context(&store)).unwrap().unwrap();
        assert_eq!(decode(&get).unwrap().into_json().unwrap()["accepted"], false);
        let set = invoke("advanced-mode-accepted-set", &empty, context(&store)).unwrap().unwrap();
        assert_eq!(decode(&set).unwrap().into_json().unwrap()["accepted"], true);
        let again = invoke("advanced-mode-accepted-get", &empty, context(&store)).unwrap().unwrap();
        assert_eq!(decode(&again).unwrap().into_json().unwrap()["accepted"], true);
        let settings = native_json(&store, "load-settings", json!([])).unwrap();
        assert_eq!(settings["advancedModeAccepted"], true);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn waiver_get_proxies_in_mock_mode_and_validates_ids() {
        let (root, store) = fixture();
        let args = encode_json(&json!([0])).unwrap();
        let mock = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        assert!(invoke("waiver-get", &args, mock).expect("mock owns the read").is_ok());
        assert!(invoke("waiver-accept", &args, mock).expect("mock owns the write").is_ok());
        assert!(invoke("waiver-get", &json!({"t":"array","v":[]}), context(&store)).unwrap().is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn waiver_read_errors_are_native_in_packaged_builds_and_defer_in_dev() {
        assert!(waiver_read_failure(BuildKind::Dev, "IGCL failed").is_none());
        for kind in [BuildKind::Portable, BuildKind::Installed] {
            assert_eq!(waiver_read_failure(kind, "IGCL failed").unwrap().unwrap_err(),
                "Unable to read GPU waiver eligibility: IGCL failed");
        }
    }
    #[test]
    fn waiver_accept_requires_physical_target_in_packaged_builds() {
        let target = apply_target("pci:0x00008086:0x0000e20b@3:0.0", 3);
        let legacy = encode_json(&json!([0])).unwrap();
        assert!(waiver_accept_args(&legacy, BuildKind::Dev).unwrap().1.is_none());
        assert!(waiver_accept_args(&legacy, BuildKind::Portable).is_err());
        let valid = encode_json(&json!([0, target])).unwrap();
        let expected = waiver_accept_args(&valid, BuildKind::Installed).unwrap().1.unwrap();
        let changed = apply_target("pci:0x00008086:0x0000e20b@4:0.0", 4);
        let changed = super::super::gpu_apply_identity::identity_from_row(&changed["physicalTarget"]).unwrap();
        assert!(super::super::gpu_apply_identity::ensure_same_target(&expected, &changed).is_err());
    }
    #[test]
    fn gpu_read_errors_are_native_in_packaged_builds_and_defer_in_dev() {
        for channel in ["get-capabilities", "get-current-settings"] {
            assert!(gpu_read_failure(BuildKind::Dev, channel, "fixture failure").is_none());
            for kind in [BuildKind::Portable, BuildKind::Installed] {
                assert_eq!(gpu_read_failure(kind, channel, "fixture failure").unwrap().unwrap_err(),
                    format!("{channel}: unable to read GPU: fixture failure"));
            }
        }
    }
    #[test]
    fn a_non_intel_adapter_gets_a_successful_read_only_caps_and_state_document() {
        let row = json!({
            "name": "AMD Radeon RX 9070 XT",
            "deviceKey": "pnp:PCI\\VEN_1002&DEV_7550&SUBSYS_88111EAE",
            "deviceKeys": ["pnp:PCI\\VEN_1002&DEV_7550&SUBSYS_88111EAE"],
            "pciDeviceId": "0x00007550",
            "gpuVendor": "amd",
            "memType": Value::Null,
        });
        let caps = unsupported_vendor_capabilities(Some(&row));
        assert_eq!(caps["deviceKey"], row["deviceKey"], "the boot target check needs the row key");
        assert_eq!(caps["deviceName"], "AMD Radeon RX 9070 XT");
        assert_eq!(caps["oemName"], "AMD");
        assert_eq!(caps["overclockingSupported"], false);
        assert_eq!(caps["waiverAccepted"], false);
        assert_eq!(caps["unsupportedVendor"], true);
        assert_eq!(caps["ocMode"], "stock");
        assert_eq!(caps["controls"], json!({}));
        assert_eq!(caps["fan"]["canControl"], false);

        let state = unsupported_vendor_state(Some(&row));
        assert_eq!(state["deviceKey"], row["deviceKey"]);
        for key in ["powerLimitW", "gpuVoltOffsetV", "tempLimitC", "fanMode", "vfCurve"] {
            assert_eq!(state[key], Value::Null, "{key} must stay an honest null");
        }

        // A missing row still answers instead of surfacing a driver error.
        let fallback = unsupported_vendor_capabilities(None);
        assert_eq!(fallback["unsupportedVendor"], true);
        assert_eq!(fallback["deviceKey"], Value::Null);
    }

    #[test]
    fn a_non_intel_adapter_gets_a_successful_graphics_state_with_unavailable() {
        let row = json!({
            "name": "AMD Radeon RX 9070 XT",
            "deviceKey": "pnp:PCI\\VEN_1002&DEV_7550&SUBSYS_88111EAE",
            "gpuVendor": "amd",
        });
        let state = unsupported_vendor_graphics_state(Some(&row));
        assert_eq!(state["unavailable"]["code"], json!("unsupported-vendor"));
        assert!(state["unavailable"]["message"].as_str().unwrap().contains("AMD"));
        assert_eq!(state["supported"]["frameGen"], json!(false));
        assert_eq!(state["supported"]["flipModes"], json!(false));
        assert_eq!(state["supported"]["frameLimit"], json!(false));
        assert_eq!(state["supported"]["lowLatency"], json!(false));
        assert_eq!(state["frameLimitSource"], json!("igcl"));

        // A missing row still answers rather than surfacing a driver error.
        let fallback = unsupported_vendor_graphics_state(None);
        assert_eq!(fallback["unavailable"]["code"], json!("unsupported-vendor"));
        assert!(fallback["unavailable"]["message"].as_str().unwrap().contains("non-Intel"));
    }

    #[test]
    fn a_denied_graphics_read_never_enters_the_graphics_read_path() {
        let row = json!({"id": 7, "gpuVendor": "nvidia", "deviceKey": "pnp:PCI\\VEN_10DE&DEV_2684"});
        let panic_read = || panic!("the graphics read path must not be entered for a denied adapter");

        // The denial closure proves precedence: it panics if the graphics read
        // path is entered at all for a resolved non-Intel row. Row resolution
        // already happened in `denied_igcl_row` and may itself have enumerated
        // (a hybrid inventory reaches `locate_dll`/`ctlInit`); what is proven
        // here is that the read closure never runs, so the denied adapter is
        // never opened or written.
        let reply = graphics_read_or_deny(Some(Some(row.clone())), 7, None, panic_read)
            .expect("the denial is a successful reply, not an error")
            .expect("the denial produces a state");
        assert_eq!(reply["unavailable"]["code"], json!("unsupported-vendor"));
        assert!(reply["unavailable"]["message"].as_str().unwrap().contains("NVIDIA"));

        // A supplied key the denied row cannot verify is the Intel path's
        // stale-target error, so a renderer targeting bug is not reported as a
        // successful "unsupported" surface.
        assert_eq!(
            graphics_read_or_deny(Some(Some(row.clone())), 7, Some("pnp:PCI\\VEN_10DE&DEV_0000"), panic_read)
                .unwrap_err(),
            "stale GPU target: device id 7 could not verify pnp:PCI\\VEN_10DE&DEV_0000"
        );
        // The verifying key still answers normally.
        let matched = graphics_read_or_deny(Some(Some(row)), 7, Some("pnp:PCI\\VEN_10DE&DEV_2684"), panic_read)
            .unwrap()
            .unwrap();
        assert_eq!(matched["unavailable"]["code"], json!("unsupported-vendor"));

        // A proven non-Intel machine whose ordinal resolves to no row cannot
        // prove which adapter was asked for, so the denial stands aside and the
        // ordinary path reports the identity/stale-target error. The inventory
        // gate still keeps IGCL out of that path.
        let fell_through = graphics_read_or_deny(Some(None), 0, None, || Ok(Some(json!({"fromRead": true}))))
            .unwrap()
            .unwrap();
        assert_eq!(fell_through["fromRead"], json!(true));

        // `None` keeps the historical Intel path, including delegation.
        let delegated = graphics_read_or_deny(None, 0, None, || Ok(None)).unwrap();
        assert!(delegated.is_none());
    }

    #[test]
    fn a_denied_graphics_apply_never_enters_the_graphics_apply_path() {
        let row = json!({"id": 3, "gpuVendor": "amd", "deviceKey": "pnp:PCI\\VEN_1002&DEV_7550"});
        let payload = json!({"flipMode": "vsync-on", "frameLimit": {"enabled": true, "value": 60}});
        let panic_apply = || panic!("the graphics apply path must not be entered for a denied adapter");
        let reply = graphics_apply_or_deny(Some(Some(row.clone())), 3, &payload, None, panic_apply)
            .unwrap()
            .unwrap();
        assert_eq!(reply["ok"], json!(false));
        assert_eq!(reply["perControl"]["flipMode"]["errorCode"], json!("unsupported"));
        assert_eq!(reply["perControl"]["frameLimit"]["errorCode"], json!("unsupported"));
        assert_eq!(reply["graphicsState"]["unavailable"]["code"], json!("unsupported-vendor"));
        assert!(reply["graphicsState"]["unavailable"]["message"].as_str().unwrap().contains("AMD"));

        // A stale supplied key keeps its expression before any payload work.
        assert_eq!(
            graphics_apply_or_deny(Some(Some(row.clone())), 3, &payload, Some("pnp:PCI\\VEN_1002&DEV_0000"), panic_apply)
                .unwrap_err(),
            "stale GPU target: device id 3 could not verify pnp:PCI\\VEN_1002&DEV_0000"
        );

        // An unresolvable ordinal stands the denial aside; the ordinary path
        // owns the stale-target answer.
        let fell_through = graphics_apply_or_deny(Some(None), 0, &json!({}), None, || {
            Ok(Some(json!({"fromApply": true})))
        })
        .unwrap()
        .unwrap();
        assert_eq!(fell_through["fromApply"], json!(true));

        // A malformed payload is still an argument error, exactly like the
        // Intel path: the denial must not turn it into an empty success.
        let malformed = graphics_apply_or_deny(Some(Some(row)), 3, &json!([1]), None, panic_apply);
        assert_eq!(
            malformed.unwrap_err(),
            "graphics-settings payload must be a plain object"
        );
    }

    #[test]
    fn a_denied_graphics_apply_keeps_the_intel_argument_errors() {
        let row = json!({"id": 0, "gpuVendor": "amd", "deviceKey": "pnp:PCI\\VEN_1002&DEV_7550"});
        let panic_apply = || panic!("the graphics apply path must not be entered for a denied adapter");
        // Same texts `graphics::sanitize_graphics_settings` returns for the
        // Intel path; a denial must not swallow a renderer argument bug into a
        // per-control "unsupported" report.
        let bogus = graphics_apply_or_deny(Some(Some(row.clone())), 0, &json!({"flipMode": "bogus"}), None, panic_apply);
        assert!(
            bogus.unwrap_err().starts_with("flipMode must be one of: "),
            "the value error must survive the denial unchanged"
        );
        let unknown = graphics_apply_or_deny(Some(Some(row.clone())), 0, &json!({"nope": 1}), None, panic_apply);
        assert_eq!(unknown.unwrap_err(), "unknown graphics setting: nope");
        let bad_limit = graphics_apply_or_deny(Some(Some(row.clone())), 0, &json!({"frameLimit": {"enabled": true}}), None, panic_apply);
        assert_eq!(
            bad_limit.unwrap_err(),
            "frameLimit must be { enabled: boolean, value: number }"
        );
        // A valid payload is untouched by that parity: still a successful,
        // per-control "unsupported" reply.
        let valid = graphics_apply_or_deny(
            Some(Some(row)), 0, &json!({"flipMode": "vsync-on", "frameLimit": {"enabled": true, "value": 5}}), None, panic_apply,
        )
        .unwrap()
        .unwrap();
        assert_eq!(valid["graphicsState"]["unavailable"]["code"], json!("unsupported-vendor"));
        assert_eq!(valid["perControl"]["frameLimit"]["errorCode"], json!("unsupported"));
        assert_eq!(valid["ok"], json!(false));
    }

    #[test]
    fn monitor_log_choose_folder_in_mock_mode_cancels_without_a_dialog() {
        let (root, store) = fixture();
        let mock_context = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        let reply = invoke("monitor-log-choose-folder", &encode_json(&json!([])).unwrap(), mock_context).unwrap().unwrap();
        let decoded = decode(&reply).unwrap().into_json().unwrap();
        assert_eq!(decoded["canceled"], json!(true));
        assert!(decoded["dir"].as_str().is_some_and(|dir| !dir.is_empty()), "mock reply carries the effective dir");
        let payload_context = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        assert!(invoke("monitor-log-choose-folder", &encode_json(&json!([true])).unwrap(), payload_context).unwrap().is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn monitor_log_rejects_malformed_payloads() {
        let (root, store) = fixture();
        assert!(invoke("monitor-log-append", &json!({"t":"array","v":[]}), context(&store)).unwrap().is_err());
        assert!(invoke("monitor-log-append", &encode_json(&json!([1])).unwrap(), context(&store)).unwrap().is_err());
        assert!(invoke("monitor-log-append", &encode_json(&json!(["sample"])).unwrap(), context(&store)).unwrap().is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
    fn apply_target(key: &str, bus: u64) -> Value {
        json!({"deviceKey":key,"physicalTarget":{
            "deviceKey":key,"pciVendorId":"0x00008086","pciDeviceId":"0x0000e20b",
            "bdf":{"bus":bus,"device":0,"function":0},"luid":"0x00000001:0x00000002"
        }})
    }

    #[test]
    fn native_apply_payload_accepts_only_the_native_subset_with_selected_identity_proof() {
        let key = "pci:0x00008086:0x0000e20b@3:0.0";
        let expected = apply_target(key, 3);
        let encoded = encode_json(&json!([0, {"powerLimitW": 100, "gpuFreqOffsetMhz": 10}, {"expectedTarget":expected}])).unwrap();
        assert_eq!(native_apply_payload(&encoded).unwrap().unwrap().device_id, 0);
        // The supervised-apply opt-in is the one accepted additive option.
        for stress_test in [true, false] {
            let encoded = encode_json(&json!([0, {"powerLimitW": 100},
                {"expectedTarget": expected.clone(), "stressTest": stress_test}])).unwrap();
            assert_eq!(native_apply_payload(&encoded).unwrap().unwrap().device_id, 0,
                "the Direct shape accepts stressTest:{stress_test}");
        }
        // A non-boolean value and any other extra key keep the broker route.
        let non_bool = encode_json(&json!([0, {"powerLimitW": 100},
            {"expectedTarget": expected.clone(), "stressTest": "yes"}])).unwrap();
        assert!(native_apply_payload(&non_bool).unwrap().is_none());
        let extra = encode_json(&json!([0, {"powerLimitW": 100},
            {"expectedTarget": expected.clone(), "stressTest": true, "futureOption": true}])).unwrap();
        assert!(native_apply_payload(&extra).unwrap().is_none());
        // The optional key never weakens the expectedTarget proof.
        let bad_target = encode_json(&json!([0, {"powerLimitW": 100},
            {"expectedTarget": {"deviceKey": "gpu-a", "physicalTarget": {}}, "stressTest": true}])).unwrap();
        assert!(native_apply_payload(&bad_target).is_err());
        let with_empty_opts = encode_json(&json!([0, {"tempLimitC": 80}, {}])).unwrap();
        assert!(native_apply_payload(&with_empty_opts).unwrap().is_none(), "absent proof delegates");
        let without_proof = encode_json(&json!([0, {"powerLimitW": 100}])).unwrap();
        assert!(native_apply_payload(&without_proof).unwrap().is_none(), "absent proof delegates");
        let undefined_opts = json!({"t":"array","v":[
            {"t":"number","v":0},
            {"t":"object","v":[["powerLimitW",{"t":"number","v":100}]]},
            {"t":"undefined"}
        ]});
        assert!(native_apply_payload(&undefined_opts).unwrap().is_none(), "absent proof delegates");
        let with_vf = encode_json(&json!([0, {"vfCurve": [
            {"voltageV": 0.8, "freqMhz": 2000}, {"voltageV": 1.0, "freqMhz": 2500}
        ]}, {"expectedTarget":expected}])).unwrap();
        assert!(native_apply_payload(&with_vf).unwrap().is_some());
        let with_fan = encode_json(&json!([0, {
            "fanMode": "curve",
            "fanCurve": [{"t": 40, "speedPct": 30}, {"t": 80, "speedPct": 70}]
        }, {"expectedTarget":expected}])).unwrap();
        assert!(native_apply_payload(&with_fan).unwrap().is_some());
        let with_lock = encode_json(&json!([0, {"gpuLock": {"voltageV": 0.95, "freqMhz": 2400}}, {"expectedTarget":expected}])).unwrap();
        assert!(native_apply_payload(&with_lock).unwrap().is_some());
        let with_temperature = encode_json(&json!([0, {"tempLimitC": 80}, {"expectedTarget":expected.clone()}])).unwrap();
        assert!(native_apply_payload(&with_temperature).unwrap().is_none(), "temperature applies remain broker-owned");
        let mixed_temperature = encode_json(&json!([0, {"tempLimitC": 80, "gpuFreqOffsetMhz": 10}, {"expectedTarget":expected.clone()}])).unwrap();
        assert!(native_apply_payload(&mixed_temperature).unwrap().is_none(), "mixed temperature applies remain broker-owned");
        for rejected in [
            encode_json(&json!([0, {"fanMode": "turbo"}])).unwrap(),
            encode_json(&json!([0, {"fanCurve": "not-an-array"}])).unwrap(),
            encode_json(&json!([0, {"gpuLock": {"voltageV": "0.95", "freqMhz": 2400}}])).unwrap(),
            encode_json(&json!([0, {"gpuLock": {"voltageV": 0.95}}])).unwrap(),
            encode_json(&json!([0, {"powerLimitW": "100"}])).unwrap(),
            encode_json(&json!([0, {"powerLimitW": 100}, {"profileApply": true}])).unwrap(),
            encode_json(&json!([0, {"vfCurveResetToDefault": true}])).unwrap(),
            encode_json(&json!([0, {"vfCurveBaseline": []}])).unwrap(),
            encode_json(&json!([0, {"vfCurve": "not-an-array"}])).unwrap(),
            encode_json(&json!([0])).unwrap(),
            encode_json(&json!([0, {"powerLimitW": 100}, {"expectedTarget":{"deviceKey":"gpu-a","physicalTarget":{}}}])).unwrap(),
            encode_json(&json!([0, {"powerLimitW": 100}, {"expectedTarget":expected}, 4])).unwrap(),
        ] {
            assert!(!matches!(native_apply_payload(&rejected), Ok(Some(_))));
        }
    }

    #[test]
    fn native_temperature_apply_candidate_accepts_the_tuning_stress_test_option() {
        let key = "pci:0x00008086:0x0000e20b@3:0.0";
        let expected = apply_target(key, 3);
        // Tuning sends {expectedTarget, stressTest} with a lone tempLimitC;
        // the leased shape must mirror Direct and accept a bool either way.
        for stress_test in [true, false] {
            let encoded = encode_json(&json!([0, {"tempLimitC": 90},
                {"expectedTarget": expected.clone(), "stressTest": stress_test}])).unwrap();
            let request = native_temperature_apply_candidate(&encoded).unwrap()
                .expect("leased temperature accepts a bool stressTest");
            assert_eq!(request.settings.get("tempLimitC").and_then(Value::as_f64), Some(90.0));
            assert_eq!(request.device_key, key);
        }
        // Missing stressTest keeps the existing leased route.
        let encoded = encode_json(&json!([0, {"tempLimitC": 90},
            {"expectedTarget": expected.clone()}])).unwrap();
        assert!(native_temperature_apply_candidate(&encoded).unwrap().is_some());
        // A non-bool stressTest, any extra option key, or a multi-setting
        // payload still fails closed to the broker route.
        for opts in [
            json!({"expectedTarget": expected.clone(), "stressTest": "yes"}),
            json!({"expectedTarget": expected.clone(), "stressTest": true, "futureOption": true}),
        ] {
            let encoded = encode_json(&json!([0, {"tempLimitC": 90}, opts])).unwrap();
            assert!(native_temperature_apply_candidate(&encoded).unwrap().is_none(),
                "non-bool or extra leased options decline");
        }
        let mixed = encode_json(&json!([0, {"tempLimitC": 90, "powerLimitW": 100},
            {"expectedTarget": expected.clone(), "stressTest": false}])).unwrap();
        assert!(native_temperature_apply_candidate(&mixed).unwrap().is_none(),
            "settings len != 1 declines");
        // A non-finite tempLimitC (wire SpecialNumber) must decline.
        let opts = encode_json(&json!({"expectedTarget": expected.clone(), "stressTest": false})).unwrap();
        let non_finite = json!({"t": "array", "v": [
            {"t": "number", "v": 0},
            {"t": "object", "v": [["tempLimitC", {"t": "number", "v": "Infinity"}]]},
            opts,
        ]});
        assert!(native_temperature_apply_candidate(&non_finite).unwrap().is_none(),
            "non-finite tempLimitC declines");
        // The proof is not weakened by the optional key.
        let bad_target = encode_json(&json!([0, {"tempLimitC": 90},
            {"expectedTarget": {"deviceKey": "gpu-a", "physicalTarget": {}}, "stressTest": true}])).unwrap();
        assert!(native_temperature_apply_candidate(&bad_target).is_err());
    }

    #[test]
    fn native_apply_payload_admits_the_runner_lease_option() {
        let key = "pci:0x00008086:0x0000e20b@3:0.0";
        let expected = apply_target(key, 3);
        let lease = json!({"runId": "run-7", "generation": 3});
        // The renderer shape Auto Tuning sends: [deviceId, patch,
        // {expectedTarget, runnerLease}].
        let renderer = encode_json(&json!([0, {"gpuFreqOffsetMhz": 25},
            {"expectedTarget": expected.clone(), "runnerLease": lease.clone()}])).unwrap();
        assert_eq!(native_apply_payload(&renderer).unwrap().unwrap().device_id, 0,
            "the runner lease is admitted beside the target proof");
        // The lease composes with the supervised-apply opt-in.
        let with_stress = encode_json(&json!([0, {"gpuFreqOffsetMhz": 25},
            {"expectedTarget": expected.clone(), "stressTest": true, "runnerLease": lease.clone()}])).unwrap();
        assert!(native_apply_payload(&with_stress).unwrap().is_some());
        // The lease is admitted by presence: a malformed one reaches the
        // mediation refusal instead of taking the broker route as if absent.
        let malformed = encode_json(&json!([0, {"gpuFreqOffsetMhz": 25},
            {"expectedTarget": expected.clone(), "runnerLease": {"runId": "run-7"}}])).unwrap();
        assert!(native_apply_payload(&malformed).unwrap().is_some());
        // A future option still declines, even beside a lease.
        let unknown = encode_json(&json!([0, {"gpuFreqOffsetMhz": 25},
            {"expectedTarget": expected.clone(), "runnerLease": lease.clone(), "futureOption": true}])).unwrap();
        assert!(native_apply_payload(&unknown).unwrap().is_none());
        // A lease alone is never the target proof.
        let lease_only = encode_json(&json!([0, {"gpuFreqOffsetMhz": 25},
            {"runnerLease": lease.clone()}])).unwrap();
        assert!(native_apply_payload(&lease_only).unwrap().is_none());
        // The leased-temperature shape mirrors Direct.
        let leased_temperature = encode_json(&json!([0, {"tempLimitC": 90},
            {"expectedTarget": expected.clone(), "runnerLease": lease.clone()}])).unwrap();
        assert!(native_temperature_apply_candidate(&leased_temperature).unwrap().is_some(),
            "a leased single-temperature apply admits the runner lease");
        // Profiles stay strict: the Profiles page sends no lease.
        let profile = encode_json(&json!([0, {"powerLimitW": 200},
            {"profileApply": true, "expectedTarget": expected, "runnerLease": lease}])).unwrap();
        assert!(native_apply_payload(&profile).unwrap().is_none());
    }

    #[test]
    fn profile_apply_stays_brokered_after_physical_target_proof_validation() {
        let missing = encode_json(&json!([0, {"powerLimitW": 200}])).unwrap();
        assert!(native_apply_payload(&missing).unwrap().is_none(), "absent proof delegates");

        let profile_without_proof = encode_json(&json!([0, {"powerLimitW": 200}, {"profileApply": true}])).unwrap();
        assert!(native_apply_payload(&profile_without_proof).unwrap().is_none(), "absent proof delegates");

        let expected = apply_target("pci:0x00008086:0x0000e20b@3:0.0", 3);
        let profile = encode_json(&json!([0, {"powerLimitW": 200}, {"profileApply": true, "expectedTarget": expected.clone()}])).unwrap();
        assert!(native_apply_payload(&profile).unwrap().is_none(), "profile apply remains broker-owned");

        let unknown_option = encode_json(&json!([0, {"powerLimitW": 200}, {
            "profileApply": true, "expectedTarget": expected.clone(), "futureOption": true,
        }])).unwrap();
        assert!(native_apply_payload(&unknown_option).unwrap().is_none(), "unknown apply policy stays broker-owned");

        let unsupported = encode_json(&json!([0, {"vfCurveResetToDefault": true}, {"expectedTarget":expected.clone()}])).unwrap();
        assert!(native_apply_payload(&unsupported).unwrap().is_none(), "valid proof permits the compatibility broker route");

        let invalid_profile = encode_json(&json!([0, {"powerLimitW": 200}, {"profileApply": true,
            "expectedTarget":{"deviceKey":"gpu-a","physicalTarget":{}}}])).unwrap();
        assert!(native_apply_payload(&invalid_profile).is_err());

        let invalid = encode_json(&json!([0, {"powerLimitW": 200}, {"expectedTarget":{"deviceKey":"gpu-a","physicalTarget":{}}}])).unwrap();
        assert!(native_apply_payload(&invalid).is_err());
    }

    #[test]
    fn direct_vf_metadata_requires_an_isolated_curve_and_mixed_temperature_declines() {
        let expected = apply_target("pci:0x00008086:0x0000e20b@3:0.0", 3);
        let curve = json!([{"voltageV":0.8,"freqMhz":2000},{"voltageV":1.0,"freqMhz":2500}]);
        let args = |settings: Value| encode_json(&json!([0, settings, {"expectedTarget":expected.clone()}])).unwrap();
        for settings in [json!({"vfCurve":curve,"vfCurveBaseline":curve}),
            json!({"vfCurve":curve,"vfCurveResetToDefault":true})] {
            assert!(native_apply_payload(&args(settings)).unwrap().is_some());
        }
        let mixed_vf = args(json!({"vfCurve":curve,"vfCurveBaseline":curve,"powerLimitW":150}));
        assert!(native_apply_payload(&mixed_vf).unwrap().is_none());
        assert!(native_direct_apply_decline_reason(&mixed_vf).unwrap().contains("VF curve separately"));
        let mixed_temp = args(json!({"tempLimitC":80,"powerLimitW":150}));
        assert!(native_direct_apply_decline_reason(&mixed_temp).unwrap().contains("temperature limit separately"));
        let bad_baseline = args(json!({"vfCurve":curve,"vfCurveBaseline":[]}));
        assert!(native_apply_payload(&bad_baseline).unwrap().is_none());
    }

    #[test]
    fn manual_adaptive_normalization_is_direct_only_and_explicit() {
        let expected = apply_target("pci:0x00008086:0x0000e20b@3:0.0", 3);
        let curve = json!([{"voltageV":0.8,"freqMhz":2000},{"voltageV":1.0,"freqMhz":2500}]);
        let direct = |settings: Value| {
            encode_json(&json!([0, settings, {"expectedTarget": expected.clone()}])).unwrap()
        };
        // Explicit true on a direct manual apply parses natively.
        let adaptive = direct(json!({"vfCurve": curve, "vfCurveAdaptiveNormalization": true}));
        assert!(native_apply_payload(&adaptive).unwrap().is_some());
        assert_eq!(native_direct_apply_decline_reason(&adaptive), None);
        // With a baseline the flag is VF metadata, not a mixed-control apply.
        let based = direct(json!({
            "vfCurve": curve, "vfCurveBaseline": curve, "vfCurveAdaptiveNormalization": true,
        }));
        assert!(native_apply_payload(&based).unwrap().is_some());
        assert_eq!(native_direct_apply_decline_reason(&based), None);
        let mixed = direct(json!({
            "vfCurve": curve, "vfCurveBaseline": curve,
            "vfCurveAdaptiveNormalization": true, "powerLimitW": 150,
        }));
        assert!(native_direct_apply_decline_reason(&mixed).unwrap().contains("VF curve separately"));
        // Invalid values still parse on the direct shape; vf_apply treats
        // anything but Bool(true) as strict, never as adaptive.
        let invalid = direct(json!({"vfCurve": curve, "vfCurveAdaptiveNormalization": "true"}));
        assert!(native_apply_payload(&invalid).unwrap().is_some());

        // The same key on a saved profile never reaches the native profile
        // path (no profile bleed): it stays broker-owned.
        let profile = encode_json(&json!([0,
            {"vfCurve": curve, "vfCurveAdaptiveNormalization": true},
            {"profileApply": true, "expectedTarget": expected}])).unwrap();
        assert!(native_profile_apply_candidate(&profile).unwrap().is_none());

        // The options gate itself: direct + explicit true + not search.
        let settings = json!({"vfCurveAdaptiveNormalization": true});
        assert!(vf_manual_adaptive_normalization(&settings, false, false));
        assert!(!vf_manual_adaptive_normalization(&settings, true, false), "profile bleed");
        assert!(!vf_manual_adaptive_normalization(&settings, false, true), "search bleed");
        assert!(!vf_manual_adaptive_normalization(&json!({}), false, false), "absent is strict");
        assert!(!vf_manual_adaptive_normalization(
            &json!({"vfCurveAdaptiveNormalization": 1}), false, false), "invalid is strict");
    }

    #[test]
    fn manual_strict_and_restore_markers_are_direct_only_and_explicit() {
        let expected = apply_target("pci:0x00008086:0x0000e20b@3:0.0", 3);
        let curve = json!([{"voltageV":0.8,"freqMhz":2000},{"voltageV":1.0,"freqMhz":2500}]);
        let direct = |settings: Value| {
            encode_json(&json!([0, settings, {"expectedTarget": expected.clone()}])).unwrap()
        };
        let profile = |settings: Value| {
            encode_json(&json!([0, settings,
                {"profileApply": true, "expectedTarget": expected.clone()}])).unwrap()
        };

        // Strict marker: parses direct, delegates on a saved profile, and
        // as VF metadata it does not turn a baseline apply mixed.
        let strict = direct(json!({"vfCurve": curve, "vfCurveStrictNormalization": true}));
        assert!(native_apply_payload(&strict).unwrap().is_some());
        assert_eq!(native_direct_apply_decline_reason(&strict), None);
        let strict_based = direct(json!({
            "vfCurve": curve, "vfCurveBaseline": curve, "vfCurveStrictNormalization": true,
        }));
        assert!(native_apply_payload(&strict_based).unwrap().is_some());
        assert_eq!(native_direct_apply_decline_reason(&strict_based), None);
        let strict_profile = profile(json!({"vfCurve": curve, "vfCurveStrictNormalization": true}));
        assert!(native_profile_apply_candidate(&strict_profile).unwrap().is_none(),
            "a saved profile can never enable strict");

        // Restore marker: Bool(true) parses direct (alone or with a
        // baseline, still isolated VF metadata); any other value and any
        // profile shape delegate instead of being guessed.
        let restore = direct(json!({"vfCurve": curve, "vfCurveRestoreWrite": true}));
        assert!(native_apply_payload(&restore).unwrap().is_some());
        assert_eq!(native_direct_apply_decline_reason(&restore), None);
        let restore_based = direct(json!({
            "vfCurve": curve, "vfCurveBaseline": curve, "vfCurveRestoreWrite": true,
        }));
        assert!(native_apply_payload(&restore_based).unwrap().is_some());
        assert_eq!(native_direct_apply_decline_reason(&restore_based), None);
        let restore_mixed = direct(json!({
            "vfCurve": curve, "vfCurveBaseline": curve,
            "vfCurveRestoreWrite": true, "powerLimitW": 150,
        }));
        assert!(native_direct_apply_decline_reason(&restore_mixed).unwrap().contains("VF curve separately"));
        assert!(native_apply_payload(&restore_mixed).unwrap().is_none(),
            "S4: a manual batch shape carrying restore delegates fail-closed, never native restore");
        let restore_invalid = direct(json!({"vfCurve": curve, "vfCurveRestoreWrite": 1}));
        assert!(native_apply_payload(&restore_invalid).unwrap().is_none());
        let restore_profile = profile(json!({"vfCurve": curve, "vfCurveRestoreWrite": true}));
        assert!(native_profile_apply_candidate(&restore_profile).unwrap().is_none(),
            "a saved profile can never classify as restore");

        // Classification gates themselves.
        let strict_settings = json!({"vfCurveStrictNormalization": true});
        assert!(vf_manual_strict_normalization(&strict_settings, false, false));
        assert!(!vf_manual_strict_normalization(&strict_settings, true, false), "profile bleed");
        assert!(!vf_manual_strict_normalization(&strict_settings, false, true), "search bleed");
        assert!(!vf_manual_strict_normalization(&json!({}), false, false), "absent is bounded");
        assert!(!vf_manual_strict_normalization(
            &json!({"vfCurveStrictNormalization": 1}), false, false), "invalid is bounded");
        assert!(!vf_manual_strict_normalization(
            &json!({"vfCurveStrictNormalization": true, "vfCurveRestoreWrite": true}),
            false, false), "restore wins over strict");
        assert!(!vf_manual_adaptive_normalization(
            &json!({"vfCurveAdaptiveNormalization": true, "vfCurveStrictNormalization": true}),
            false, false), "strict strips adaptive");

        // B1: restore authority is the native journal, never the direct
        // marker/shape. Without journal authorization every marker
        // shape fails closed; only a pending journal for THIS device
        // whose captured target matches the requested curve authorizes.
        let journal_curve = vec![
            crate::backend::vf_curve::VfCurvePoint { voltage_v: 0.8, freq_mhz: 2000.0 },
            crate::backend::vf_curve::VfCurvePoint { voltage_v: 1.0, freq_mhz: 2500.0 },
        ];
        let make_journal = |device_key: &str, phase: &str| crate::backend::auto_oc::Journal {
            schema_version: 2, run_id: "run-1".into(), device_key: device_key.into(),
            phase: phase.into(), attempt: 1, target_mhz: 0, last_verified_mhz: 0,
            stock_power_limit: None, stock_temp_limit: None, stock_fan_mode: None,
            started_at: "2026-12-14T00:00:00Z".into(), updated_at: "2026-12-14T00:00:00Z".into(),
            stage: Some("manual".into()), target: None, stock_volt_offset_raw: None,
            stock_freq_offset_mhz: None, stock_vram_freq_offset: None, vf: None,
            stock_vf_curve: Some(journal_curve.clone()),
            tdr_policy_override: false, tdr_policy: None,
        };
        let authorized = make_journal("gpu-a", "soaking");
        let no_journal: Option<&crate::backend::auto_oc::Journal> = None;
        let restore_settings = json!({"vfCurveRestoreWrite": true});
        assert!(!vf_restore_normalization(&restore_settings, false, false, no_journal, None, "gpu-a"),
            "B1: the marker boolean alone is never proof");
        let restore_exact = json!({"vfCurve": curve, "vfCurveRestoreWrite": true});
        let restore_based_settings = json!({"vfCurve": curve, "vfCurveBaseline": curve, "vfCurveRestoreWrite": true});
        assert!(!vf_restore_normalization(&restore_exact, false, false, no_journal, None, "gpu-a"),
            "B1: syntactically valid direct restore without journal authorization fails closed");
        assert!(!vf_restore_normalization(&restore_based_settings, false, false, no_journal, None, "gpu-a"),
            "B1: baseline shape alone is not authorization");
        // B1 provenance: a renderer-writable journal alone never
        // authorizes. The native-captured provenance record (device
        // read at first journal write, first-capture-wins) must exist
        // and match BOTH the journal target and the requested curve.
        let stock_curve_points = vec![
            crate::backend::vf_curve::VfCurvePoint { voltage_v: 0.8, freq_mhz: 1900.0 },
            crate::backend::vf_curve::VfCurvePoint { voltage_v: 1.0, freq_mhz: 2400.0 },
        ];
        let provenance = crate::backend::auto_oc_journal::RestoreProvenance {
            device_key: "gpu-a".into(), run_id: "run-1".into(), started_at: "2026-12-14T00:00:00Z".into(),
            baseline_target_curve: journal_curve.clone(),
            stock_target_curve: Some(stock_curve_points.clone()),
            retired: false, capture_failed: false,
        };
        assert!(!vf_restore_normalization(&restore_exact, false, false, Some(&authorized), None, "gpu-a"),
            "B1: pending matching journal WITHOUT native provenance fails closed (renderer-writable path)");
        assert!(vf_restore_normalization(&restore_exact, false, false, Some(&authorized), Some(&provenance), "gpu-a"),
            "journal curve-leg shape with matching pending journal + provenance");
        assert!(vf_restore_normalization(&restore_based_settings, false, false, Some(&authorized), Some(&provenance), "gpu-a"),
            "validated baseline restore shape with matching pending journal + provenance");
        let mutated_journal = make_journal("gpu-a", "soaking");
        let mut mutated_journal = mutated_journal;
        mutated_journal.stock_vf_curve = Some(vec![
            crate::backend::vf_curve::VfCurvePoint { voltage_v: 0.8, freq_mhz: 2100.0 },
            crate::backend::vf_curve::VfCurvePoint { voltage_v: 1.0, freq_mhz: 2500.0 },
        ]);
        let forged_request = json!({"vfCurve": [{"voltageV":0.8,"freqMhz":2100},{"voltageV":1.0,"freqMhz":2500}], "vfCurveRestoreWrite": true});
        assert!(!vf_restore_normalization(&forged_request, false, false, Some(&mutated_journal), Some(&provenance), "gpu-a"),
            "B1: a journal rewritten after capture cannot confer authority on a forged target");
        assert!(!vf_restore_normalization(&restore_exact, false, false, Some(&mutated_journal), Some(&provenance), "gpu-a"),
            "B1: journal target mutated away from provenance fails closed");
        // B1.3: schema-v1 journal (no stockVfCurve target at all) still
        // authorizes against the native baseline obligation alone.
        let mut v1_journal = authorized.clone();
        v1_journal.stock_vf_curve = None;
        assert!(vf_restore_normalization(&restore_exact, false, false, Some(&v1_journal), Some(&provenance), "gpu-a"),
            "B1.3: schema-v1 journal + native baseline obligation authorizes");
        // B1.3: schema-v2 journal records STOCK as its restore curve while
        // the modal finally restores the distinct captured baseline.
        // Both obligations are native; either requested target authorizes
        // as long as the journal target matches its own obligation.
        let mut v2_journal = authorized.clone();
        v2_journal.stock_vf_curve = None;
        v2_journal.vf = Some(crate::backend::auto_oc::VfJournal {
            point_index: 1, point_voltage_v: 1.0, target_freq_mhz: 2400.0,
            voltage_trial_mv: -10, step: 1,
            stock_curve: stock_curve_points.clone(),
            restore_curve: stock_curve_points.clone(),
            verified_curve: stock_curve_points.clone(),
        });
        assert!(vf_restore_normalization(&restore_exact, false, false, Some(&v2_journal), Some(&provenance), "gpu-a"),
            "B1.3: v2 journal (stock target) + baseline request authorize independently");
        let stock_request = json!({"vfCurve": [{"voltageV":0.8,"freqMhz":1900},{"voltageV":1.0,"freqMhz":2400}], "vfCurveRestoreWrite": true});
        assert!(vf_restore_normalization(&stock_request, false, false, Some(&v2_journal), Some(&provenance), "gpu-a"),
            "B1.3: v2 journal + stock-obligation request authorizes");
        let mut v2_forged = v2_journal.clone();
        v2_forged.vf.as_mut().unwrap().restore_curve = vec![
            crate::backend::vf_curve::VfCurvePoint { voltage_v: 0.8, freq_mhz: 2100.0 },
            crate::backend::vf_curve::VfCurvePoint { voltage_v: 1.0, freq_mhz: 2500.0 },
        ];
        assert!(!vf_restore_normalization(&restore_exact, false, false, Some(&v2_forged), Some(&provenance), "gpu-a"),
            "B1.3: a journal target matching NEITHER obligation fails closed");
        let retired_provenance = crate::backend::auto_oc_journal::RestoreProvenance {
            retired: true, ..provenance.clone()
        };
        assert!(!vf_restore_normalization(&restore_exact, false, false, Some(&authorized), Some(&retired_provenance), "gpu-a"),
            "B1.1: retired provenance (completed run) never authorizes a replay");
        let wrong_device_provenance = crate::backend::auto_oc_journal::RestoreProvenance {
            device_key: "gpu-b".into(), ..provenance.clone()
        };
        assert!(!vf_restore_normalization(&restore_exact, false, false, Some(&authorized), Some(&wrong_device_provenance), "gpu-a"),
            "B1: provenance for another device never authorizes");
        let wrong_device = make_journal("gpu-b", "soaking");
        assert!(!vf_restore_normalization(&restore_exact, false, false, Some(&wrong_device), Some(&provenance), "gpu-a"),
            "B1: a journal for another device never authorizes");
        let completed = make_journal("gpu-a", "completed");
        assert!(!vf_restore_normalization(&restore_exact, false, false, Some(&completed), Some(&provenance), "gpu-a"),
            "B1: a completed journal is not a live restore authority");
        let mismatched = json!({"vfCurve": [{"voltageV":0.8,"freqMhz":2100},{"voltageV":1.0,"freqMhz":2500}], "vfCurveRestoreWrite": true});
        assert!(!vf_restore_normalization(&mismatched, false, false, Some(&authorized), Some(&provenance), "gpu-a"),
            "B1: a target mismatching the journal capture fails closed");
        assert!(!vf_restore_normalization(&restore_exact, true, false, Some(&authorized), Some(&provenance), "gpu-a"), "profile bleed");
        assert!(!vf_restore_normalization(&restore_exact, false, true, Some(&authorized), Some(&provenance), "gpu-a"), "search bleed");
        assert!(!vf_restore_normalization(&json!({}), false, false, Some(&authorized), Some(&provenance), "gpu-a"), "absent is not restore");
        assert!(!vf_restore_normalization(
            &json!({"vfCurve": curve, "vfCurveRestoreWrite": true, "vfCurveAutoTuned": true}),
            false, false, Some(&authorized), Some(&provenance), "gpu-a"), "autotuned bleed");
        assert!(!vf_restore_normalization(
            &json!({"vfCurve": curve, "vfCurveBaseline": curve, "vfCurveRestoreWrite": true, "powerLimitW": 150}),
            false, false, Some(&authorized), Some(&provenance), "gpu-a"), "B1: a manual batch shape carrying the marker fails closed even with a journal");
        assert!(!vf_restore_normalization(
            &json!({"vfCurve": curve, "vfCurveRestoreWrite": true, "vfCurveStrictNormalization": true}),
            false, false, Some(&authorized), Some(&provenance), "gpu-a"), "B1: a crafted dual-marker payload fails closed, never restore");
        assert!(vf_restore_normalization(
            &json!({"vfCurveResetToDefault": true}), false, false, no_journal, None, "gpu-a"),
            "the stock-reset leg classifies restore (core binds the target to a fresh STOCK read)");
        assert!(!vf_restore_normalization(
            &json!({"vfCurveResetToDefault": true}), true, false, Some(&authorized), Some(&provenance), "gpu-a"),
            "a resolved saved-profile stock reset is a profile apply, never restore");
        assert!(!vf_manual_adaptive_normalization(
            &json!({"vfCurveAdaptiveNormalization": true, "vfCurveRestoreWrite": true}),
            false, false), "restore strips adaptive");
    }

    #[test]
    fn restore_admission_sequence_blocks_forgery_replay_and_survives_restart() {
        // B1.1-B1.3 admission sequence against a real durable store:
        // malformed rejection leaves no authority; genuine admission
        // (journal write, then native capture) authorizes the baseline;
        // a forged journal rewrite cannot confer authority; authority
        // survives restart; completion tombstones it so replay fails.
        let (root, store) = fixture();
        let journal_store = store.auto_oc_journal();
        let pt = |voltage_v: f64, freq_mhz: f64| crate::backend::vf_curve::VfCurvePoint { voltage_v, freq_mhz };
        let baseline = vec![pt(0.8, 2000.0), pt(1.0, 2500.0)];
        let stock = vec![pt(0.8, 1900.0), pt(1.0, 2400.0)];
        let v1 = json!({"schemaVersion": 1, "runId": "run-9", "deviceKey": "gpu-a",
            "phase": "soaking", "attempt": 1, "targetMhz": 0, "lastVerifiedMhz": 0,
            "stockPowerLimit": null, "stockTempLimit": null, "stockFanMode": null,
            "startedAt": "t0", "updatedAt": "t0"});
        assert!(journal_store.write(&json!({"runId": "run-9"})).is_err(), "malformed record rejected");
        assert!(journal_store.restore_provenance("gpu-a", "run-9", "t0").is_none(),
            "rejected admission leaves no authority");
        journal_store.write(&v1).unwrap();
        journal_store.capture_restore_provenance("gpu-a", "run-9", "t0", &baseline, Some(&stock)).unwrap();
        let journal = journal_store.read().unwrap().unwrap();
        let provenance = journal_store.restore_provenance("gpu-a", "run-9", "t0");
        let baseline_req = json!({"vfCurve": [{"voltageV": 0.8, "freqMhz": 2000}, {"voltageV": 1.0, "freqMhz": 2500}], "vfCurveRestoreWrite": true});
        assert!(vf_restore_normalization(&baseline_req, false, false, Some(&journal), provenance.as_ref(), "gpu-a"),
            "genuine admission authorizes the captured baseline (schema v1, no journal target)");
        let mut forged = v1.clone();
        forged["startedAt"] = json!("t-forged");
        forged["updatedAt"] = json!("t-forged");
        journal_store.write(&forged).unwrap();
        let journal2 = journal_store.read().unwrap().unwrap();
        let prov2 = journal_store.restore_provenance("gpu-a", "run-9", "t0");
        let forged_req = json!({"vfCurve": [{"voltageV": 0.8, "freqMhz": 2100}, {"voltageV": 1.0, "freqMhz": 2500}], "vfCurveRestoreWrite": true});
        assert!(!vf_restore_normalization(&forged_req, false, false, Some(&journal2), prov2.as_ref(), "gpu-a"),
            "forged journal update (rebound start) cannot confer authority");
        assert!(!vf_restore_normalization(&baseline_req, false, false, Some(&journal2), prov2.as_ref(), "gpu-a"),
            "journal target mutated away from both obligations fails closed");
        drop(store);
        let reopened = crate::backend::auto_oc_journal::AutoOcJournalStore::new(root.clone()).unwrap();
        assert!(reopened.restore_provenance("gpu-a", "run-9", "t0").is_some_and(|p| !p.retired),
            "provenance survives restart");
        reopened.write(&v1).unwrap();
        let journal4 = reopened.read().unwrap().unwrap();
        let prov4 = reopened.restore_provenance("gpu-a", "run-9", "t0");
        assert!(vf_restore_normalization(&baseline_req, false, false, Some(&journal4), prov4.as_ref(), "gpu-a"),
            "restarted genuine admission still authorizes");
        reopened.clear_if_matches(&journal4).unwrap();
        assert!(reopened.restore_provenance("gpu-a", "run-9", "t0").is_some_and(|p| p.retired),
            "completion tombstones the provenance");
        reopened.write(&v1).unwrap();
        let journal5 = reopened.read().unwrap().unwrap();
        let recaptured = reopened.capture_restore_provenance("gpu-a", "run-9", "t0", &baseline, Some(&stock)).unwrap();
        assert!(recaptured.retired, "replayed retired ids cannot recapture authority");
        assert!(!vf_restore_normalization(&baseline_req, false, false, Some(&journal5), Some(&recaptured), "gpu-a"),
            "replayed retired run never re-authorizes");
        drop(reopened);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mixed_adaptive_search_flags_parse_direct_and_autotuned_direct_delegates() {
        let expected = apply_target("pci:0x00008086:0x0000e20b@3:0.0", 3);
        let curve = json!([{"voltageV":0.8,"freqMhz":2000},{"voltageV":1.0,"freqMhz":2500}]);
        let direct = |settings: Value| {
            encode_json(&json!([0, settings, {"expectedTarget": expected.clone()}])).unwrap()
        };
        // Mixed adaptive+search on a direct payload parses natively; the
        // handler strips adaptive in the search context (search wins).
        let mixed = direct(json!({
            "vfCurve": curve, "vfCurveBaseline": curve,
            "vfCurveSearchAdmission": true, "vfCurveAdaptiveNormalization": true,
        }));
        assert!(native_apply_payload(&mixed).unwrap().is_some());
        // vfCurveAutoTuned is not a Direct key: it delegate-fails-closed
        // rather than reaching the native writer with ambiguous flags.
        let autotuned_direct = direct(json!({
            "vfCurve": curve, "vfCurveAdaptiveNormalization": true, "vfCurveAutoTuned": true,
        }));
        assert!(native_apply_payload(&autotuned_direct).unwrap().is_none());
    }
    #[test]
    fn profile_candidate_parses_native_vf_profiles_and_delegates_unsupported_metadata() {
        let expected = apply_target("pci:0x00008086:0x0000e20b@3:0.0", 3);
        let profile = |settings: Value| {
            encode_json(&json!([0, settings, {"profileApply": true, "expectedTarget": expected.clone()}])).unwrap()
        };
        let parsed = native_profile_apply_candidate(&profile(json!({
            "powerLimitW": 240, "gpuFreqOffsetMhz": 10,
            "fanMode": "curve", "fixedFanPct": null, "gpuLock": {"voltageV": 0.95, "freqMhz": 2400},
        }))).unwrap().unwrap();
        assert_eq!(parsed.device_id, 0);
        assert_eq!(parsed.expected_identity.device_key, "pci:0x00008086:0x0000e20b@3:0.0");
        assert!(parsed.settings.get("powerLimitW").is_some());
        // A profile carrying a temperature parses too; its caller must hold a
        // broker lease before the native body may run.
        let with_temperature = native_profile_apply_candidate(&profile(json!({
            "tempLimitC": 88, "powerLimitW": 240,
        }))).unwrap().unwrap();
        assert_eq!(with_temperature.settings.get("tempLimitC").and_then(Value::as_f64), Some(88.0));

        // Baseline metadata is admitted only far enough to receive an explicit
        // pre-write native refusal. Custom and stock-reference profiles use
        // the fresh STOCK validation below.
        for delegated in [
            json!({"vfCurveBaseline": []}),
            json!({}),
        ] {
            assert!(native_profile_apply_candidate(&profile(delegated)).unwrap().is_none(),
                "VF profiles and empty payloads keep the broker route");
        }
        // Malformed values stay delegated rather than guessed.
        assert!(native_profile_apply_candidate(&profile(json!({"fanMode": "turbo"}))).unwrap().is_none());
        assert!(native_profile_apply_candidate(&profile(json!({"powerLimitW": "240"}))).unwrap().is_none());
        assert!(native_profile_apply_candidate(&profile(json!({"tempLimitC": "88"}))).unwrap().is_none());
        assert!(native_profile_apply_candidate(&profile(json!({"vfCurveProfileStock": true}))).unwrap().is_some());
        let points = json!([
            {"voltageV":0.8,"freqMhz":2000},
            {"voltageV":1.0,"freqMhz":2500},
        ]);
        assert!(native_profile_apply_candidate(&profile(json!({"vfCurve": points}))).unwrap().is_some());
        assert!(native_profile_apply_candidate(&profile(json!({
            "vfCurve": points, "vfCurveStockReference": points,
        }))).unwrap().is_some(), "new saved custom profiles carry their STOCK reference");
        assert!(native_profile_apply_candidate(&profile(json!({"vfCurveResetToDefault": true}))).unwrap().is_none(),
            "reset intent without a curve must not silently no-op");
        assert!(native_profile_apply_candidate(&profile(json!({
            "vfCurveProfileStock": true, "gpuFreqOffsetMhz": 10,
        }))).unwrap().is_none(), "stock VF marker cannot accompany nonzero core offsets");
        assert!(native_profile_apply_candidate(&profile(json!({
            "vfCurveProfileStock": true,
            "vfCurve": [{"voltageV": 0.8, "freqMhz": 2000}, {"voltageV": 1.0, "freqMhz": 2500}],
        }))).unwrap().is_none(), "stock VF marker cannot accompany a custom curve");
        assert!(native_profile_apply_candidate(&profile(json!({
            "vfCurveProfileStock": true, "tempLimitC": 108,
        }))).unwrap().is_some(), "stock curve profiles may use the temperature refusal plan");
    }

    #[test]
    fn stock_vf_profile_requires_an_equivalent_final_curve_readback() {
        let settings = json!({"vfCurve": [
            {"voltageV": 0.8, "freqMhz": 2000},
            {"voltageV": 1.0, "freqMhz": 2500},
        ]});
        let exact = json!({"perControl":{"vfCurve":{"readBackCurve":[
            {"voltageV": 0.8, "freqMhz": 2000},
            {"voltageV": 1.0, "freqMhz": 2500},
        ]}}});
        let changed = json!({"perControl":{"vfCurve":{"readBackCurve":[
            {"voltageV": 0.8, "freqMhz": 2000},
            {"voltageV": 1.0, "freqMhz": 2490},
        ]}}});
        assert!(stock_vf_readback_matches(&settings, &exact));
        assert!(!stock_vf_readback_matches(&settings, &changed),
            "a valid but non-stock driver curve cannot report stock reset success");
    }

    #[test]
    fn stock_preflight_failure_finishes_mixed_temperature_profiles_without_poisoning_cache() {
        let failure = profile_vf_failure(
            &json!({"vfCurveProfileStock":true,"tempLimitC":88}),
            "readback-unverified",
            "The driver STOCK VF curve could not be read.",
            Value::Null,
        );
        assert_eq!(failure["result"]["perControl"]["vfCurve"]["ok"], false);
        assert_eq!(failure["result"]["perControl"]["tempLimitC"]["ok"], false);
        assert_eq!(failure["result"]["perControl"]["tempLimitC"]["errorCode"], "dependency-failed");
    }

    #[test]
    fn native_apply_transaction_candidate_admits_only_temperature_free_profiles() {
        let expected = apply_target("pci:0x00008086:0x0000e20b@3:0.0", 3);
        let encoded = |settings: Value, opts: Value| {
            encode_json(&json!([0, settings, opts])).unwrap()
        };
        // A temperature-free profile enters the plain native FIFO branch.
        assert!(native_apply_transaction_candidate(&encoded(
            json!({"powerLimitW": 240}),
            json!({"profileApply": true, "expectedTarget": expected.clone()}),
        )));
        // A temperature-bearing profile must not: its lease transaction owns
        // the shared coordinator while the body runs.
        assert!(!native_apply_transaction_candidate(&encoded(
            json!({"tempLimitC": 88}),
            json!({"profileApply": true, "expectedTarget": expected.clone()}),
        )));
        assert!(!native_apply_transaction_candidate(&encoded(
            json!({"tempLimitC": 88, "powerLimitW": 240}),
            json!({"profileApply": true, "expectedTarget": expected.clone()}),
        )));
        // Direct applies keep their existing admission.
        assert!(native_apply_transaction_candidate(&encoded(
            json!({"powerLimitW": 100}),
            json!({"expectedTarget": expected.clone()}),
        )));
        assert!(!native_apply_transaction_candidate(&encoded(
            json!({"tempLimitC": 85}),
            json!({"expectedTarget": expected}),
        )));
    }

    #[test]
    fn alchemist_temperature_profiles_keep_the_lease_separate_from_sysman_controls() {
        let key = "pci:0x00008086:0x000056a0@3:0.0";
        let expected = json!({"deviceKey":key,"physicalTarget":{
            "deviceKey":key,"pciVendorId":"0x00008086","pciDeviceId":"0x000056a0",
            "bdf":{"bus":3,"device":0,"function":0},"luid":"0x00000001:0x00000002"
        }});
        let encoded = |settings: Value| encode_json(&json!([0, settings, {
            "profileApply":true,"expectedTarget":expected.clone(),
        }])).unwrap();

        // A-series advanced temperature uses the Celsius V1/legacy lane. Its
        // lease owns the entire profile transaction even when other controls
        // will route through Sysman.
        for settings in [
            json!({"tempLimitC":105}),
            json!({"tempLimitC":105,"powerLimitW":350}),
            json!({"tempLimitC":105,"gpuVoltOffsetV":-0.05}),
            json!({"tempLimitC":105,"powerLimitW":350,"gpuVoltOffsetV":-0.05}),
        ] {
            let args = encoded(settings);
            assert!(!native_apply_transaction_candidate(&args),
                "temperature-bearing A-series profile must use the single lease transaction");
            let request = native_profile_apply_request(&args).unwrap().unwrap();
            assert!(request.requested_temperature.is_some());
        }

        // The same A-series Sysman power/voltage controls without temperature
        // retain the established plain native FIFO route.
        for settings in [
            json!({"powerLimitW":350}),
            json!({"gpuVoltOffsetV":-0.05}),
            json!({"powerLimitW":350,"gpuVoltOffsetV":-0.05}),
        ] {
            let args = encoded(settings);
            assert!(native_apply_transaction_candidate(&args),
                "temperature-free Sysman controls must remain on the plain native FIFO");
            assert_eq!(native_profile_apply_request(&args).unwrap().unwrap().requested_temperature, None);
        }
    }

    #[test]
    fn profile_request_exposes_the_temperature_lease_route() {
        let expected = apply_target("pci:0x00008086:0x0000e20b@3:0.0", 3);
        let mixed = encode_json(&json!([0, {"tempLimitC": 88, "powerLimitW": 240}, {
            "profileApply": true, "expectedTarget": expected.clone(),
        }])).unwrap();
        let request = native_profile_apply_request(&mixed).unwrap().unwrap();
        assert_eq!(request.device_id, 0);
        assert_eq!(request.device_key, "pci:0x00008086:0x0000e20b@3:0.0");
        assert_eq!(request.requested_temperature, Some(88.0));
        assert_eq!(request.settings, json!({"tempLimitC": 88, "powerLimitW": 240}));
        // A temperature-free profile never takes the lease route.
        let plain = encode_json(&json!([0, {"powerLimitW": 240}, {
            "profileApply": true, "expectedTarget": expected,
        }])).unwrap();
        assert_eq!(native_profile_apply_request(&plain).unwrap().unwrap().requested_temperature, None);
    }

    #[test]
    fn temperature_apply_stays_brokered_until_shared_cache_contract_is_complete() {
        let (root, store) = fixture();
        let expected = apply_target("pci:0x00008086:0x0000e20b@3:0.0", 3);
        let mock = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        let missing_proof = encode_json(&json!([0, {"tempLimitC": 100}])).unwrap();
        assert!(native_apply_payload(&missing_proof).unwrap().is_none(), "absent proof delegates");
        for settings in [
            json!({"tempLimitC": 100}),
            json!({"tempLimitC": 100, "powerLimitW": 200}),
        ] {
            let encoded = encode_json(&json!([0, settings, {"expectedTarget":expected.clone()}])).unwrap();
            assert!(native_apply_payload(&encoded).unwrap().is_none(),
                "temperature cache synchronization and apply serialization remain broker-owned");
            assert!(invoke("apply-settings", &encoded, context(&store)).is_none(),
                "normal Tauri routing keeps temperature writes in the broker");
            let mock_reply = invoke("apply-settings", &encoded, mock).expect("mock owns apply");
            assert!(mock_reply.is_ok(), "{mock_reply:?}");
        }
        let broker_profile = encode_json(&json!([0, {"tempLimitC": 100}, {
            "profileApply": true, "expectedTarget": expected,
        }])).unwrap();
        assert!(native_apply_payload(&broker_profile).unwrap().is_none(),
            "profile applies retain broker-side preparation");
        assert!(invoke("apply-settings", &broker_profile, context(&store)).is_none(),
            "profile temperature applies retain broker FIFO and refusal-cache publication");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn panther_lake_apply_settings_never_delegates_on_early_declines() {
        // B-1: PTL proof must convert the pre-gate broker delegations to the
        // held refusal; None would forward the write to the compatibility
        // broker, which has no PTL predicate.
        let (root, store) = fixture();
        let ptl_expected = json!({"deviceKey":"pci:0x00008086:0x0000b080@3:0.0","physicalTarget":{
            "deviceKey":"pci:0x00008086:0x0000b080@3:0.0","pciVendorId":"0x00008086","pciDeviceId":"0x0000b080",
            "bdf":{"bus":3,"device":0,"function":0},"luid":"0x00000001:0x00000002"}});
        let held = super::super::device_limits::PANTHER_LAKE_TUNING_HELD_MESSAGE;
        // Profile + temperature with no lease (pre-gate return None today).
        let profile_args = encode_json(&json!([0, {"tempLimitC": 88},
            {"profileApply": true, "expectedTarget": ptl_expected.clone()}])).unwrap();
        assert_eq!(
            invoke("apply-settings", &profile_args, context(&store)).expect("PTL must not delegate"),
            Err(held.to_owned()),
            "profile+temp no-lease PTL decline must be held, never None");
        // Leased call carrying no temperature control (pre-gate return None today).
        let leased_args = encode_json(&json!([0, {"powerLimitW": 240},
            {"expectedTarget": ptl_expected}])).unwrap();
        let (reply, _) = invoke_with_temperature_lease(
            "apply-settings", &leased_args, context(&store), &WireValue::Null)
            .expect("PTL must not delegate");
        assert_eq!(reply, Err(held.to_owned()),
            "leased no-temperature PTL decline must be held, never None");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_the_missing_fan_probe_cache_allows_proven_broker_fallback() {
        assert!(native_capability_error_deferable("fan probe verdict is not cached"));
        assert!(!native_capability_error_deferable("GPU identity changed during apply; refresh and try again"));
        assert!(!native_capability_error_deferable("IGCL failed"));
        assert!(!native_only_capabilities_fallback_allowed(BuildKind::Dev, "fan probe verdict is not cached"),
            "development keeps the broker's verified probe path");
        assert!(native_only_capabilities_fallback_allowed(BuildKind::Portable, "fan probe verdict is not cached"));
        assert!(native_only_capabilities_fallback_allowed(BuildKind::Installed, "fan probe verdict is not cached"));
        assert!(!native_only_capabilities_fallback_allowed(BuildKind::Installed, "IGCL failed"));
    }

    #[test]
    fn native_only_apply_uses_read_only_fan_caps_and_keeps_unrelated_errors_brokered() {
        assert!(native_only_capabilities_fallback_allowed(BuildKind::Installed, "fan probe verdict is not cached"));
        assert!(native_only_capabilities_fallback_allowed(BuildKind::Portable, "fan probe verdict is not cached"));
        assert!(!native_only_capabilities_fallback_allowed(BuildKind::Dev, "fan probe verdict is not cached"));
        assert!(!native_only_capabilities_fallback_allowed(BuildKind::Installed, "IGCL failed"));
    }

    #[test]
    fn saved_overclock_profile_refuses_only_v1_controls_when_runtime_is_unavailable() {
        // Read-only mirror of the user's saved Overclock payload. This pure
        // plan runs before any setter and mirrors Electron's mixed-profile
        // behavior when the bundled 2023 runtime is unavailable.
        let saved = json!({
            "powerLimitW": 260,
            "gpuVoltOffsetV": 30,
            "gpuFreqOffsetMhz": 150,
            "tempLimitC": 100,
            "vramFreqOffsetGts": 2400,
            "fanMode": "auto",
        });
        let unavailable_caps = json!({
            "extendedRanges": false,
            "extendedControls": {"powerLimitW": false, "tempLimitC": false},
            "ranges": {
                "powerLimitW": {"units":"W", "min":105, "max":315},
                "tempLimitC": {"units":"C", "min":50, "max":115},
            }
        });
        for local_mode in ["stock", "advanced"] {
            let (routed, refused) = native_profile_extended_unavailable_plan(&saved, &unavailable_caps, &json!({"powerLimitW":260,"tempLimitC":100}));
            assert_eq!(refused["powerLimitW"]["errorCode"], "unsupported", "{local_mode}");
            assert_eq!(refused["tempLimitC"]["errorCode"], "unsupported", "{local_mode}");
            assert_eq!(routed, json!({
                "gpuVoltOffsetV": 30,
                "gpuFreqOffsetMhz": 150,
                "vramFreqOffsetGts": 2400,
                "fanMode": "auto",
            }), "{local_mode}: compatible profile controls remain native-owned");
        }
        let available_caps = json!({
            "extendedRanges": true,
            "extendedControls": {"powerLimitW": true, "tempLimitC": true},
            "ranges": unavailable_caps["ranges"].clone(),
        });
        let (routed, refused) = native_profile_extended_unavailable_plan(&saved, &available_caps, &json!({"powerLimitW":260,"tempLimitC":100}));
        assert_eq!(routed, saved, "a capable runtime keeps every saved setting routed");
        assert!(refused.as_object().unwrap().is_empty());

    }

    #[test]
    fn unavailable_legacy_does_not_block_profile_values_within_driver_witness() {
        let requested = json!({"powerLimitW":247,"tempLimitC":90,"gpuFreqOffsetMhz":25});
        let raw = json!({"powerLimitW":{"units":"W","max":247},"tempLimitC":{"units":"C","max":90}});
        let caps = json!({"extendedRanges":false,"extendedControls":{"powerLimitW":false,"tempLimitC":false}});
        let (_, legacy) = super::super::apply_gates::split_profile_by_driver_witness(&requested, Some(&raw), false).unwrap();
        let (routed, refused) = native_profile_extended_unavailable_plan(&requested, &caps, &legacy);
        assert_eq!(routed, requested);
        assert_eq!(refused, json!({}));
        let above = json!({"powerLimitW":248,"tempLimitC":91,"gpuFreqOffsetMhz":25});
        let (_, legacy) = super::super::apply_gates::split_profile_by_driver_witness(&above, Some(&raw), false).unwrap();
        let (routed, refused) = native_profile_extended_unavailable_plan(&above, &caps, &legacy);
        assert_eq!(routed, json!({"gpuFreqOffsetMhz":25}));
        assert_eq!(refused["powerLimitW"]["errorCode"], "unsupported");
        assert_eq!(refused["tempLimitC"]["errorCode"], "unsupported");
    }

    #[test]
    fn temperature_lease_mode_is_compared_with_the_stored_mode_for_profiles() {
        assert!(temperature_lease_mode_matches_stored(Some("stock"), "stock"));
        assert!(!temperature_lease_mode_matches_stored(Some("advanced"), "stock"));
        assert!(temperature_lease_mode_matches_stored(None, "stock"));
    }

    #[test]
    fn temperature_lease_accepts_native_celsius_and_battlemage_percent_units() {
        let row = json!({
            "deviceKey":"pci:0x00008086:0x0000e20b@3:0.0",
            "pciVendorId":"0x00008086","pciDeviceId":"0x0000e20b",
            "bdf":{"bus":3,"device":0,"function":0},"luid":"0x00000001:0x00000002",
            "electronOrdinal":0
        });
        let expected = super::super::gpu_apply_identity::identity_from_row(&row).unwrap();
        let snapshot = |units: &str| encode_json(&json!({
            "type":"temperature-refusal-cache:begin","schemaVersion":1,
            "epoch":"0123456789abcdef0123456789abcdef","transactionSequence":1,
            "cacheGeneration":0,"target":row,
            "ranges":{"tempLimitC":{"units":units,"min":60,"max":100,"step":1}},
            "requestedSettings":{"tempLimitC":100},
            "cache":{"status":"available","ceilings":{"tempLimitC":null}},
            "ocMode":"stock"
        })).unwrap();
        let celsius = decode(&snapshot("C")).unwrap();
        let percent = decode(&snapshot("%")).unwrap();
        assert!(validate_temperature_lease_snapshot(&celsius, 0, &json!({"tempLimitC":100}), &expected).is_ok());
        assert!(validate_temperature_lease_snapshot(&percent, 0, &json!({"tempLimitC":100}), &expected).is_ok(),
            "Battlemage's IGCL temperature limit is reported as a percent-shaped control");
        let stale_unit_cache = encode_json(&json!({
            "type":"temperature-refusal-cache:begin","schemaVersion":1,
            "epoch":"0123456789abcdef0123456789abcdef","transactionSequence":1,
            "cacheGeneration":0,"target":row,
            "ranges":{"tempLimitC":{"units":"%","min":60,"max":100,"step":1}},
            "requestedSettings":{"tempLimitC":100},
            "cache":{"status":"available","ceilings":{"tempLimitC":90},"units":{"tempLimitC":"C"}},
            "ocMode":"stock"
        })).unwrap();
        let stale_result = validate_temperature_lease_snapshot(&decode(&stale_unit_cache).unwrap(), 0,
            &json!({"tempLimitC":100}), &expected);
        assert!(matches!(stale_result, Err(error) if error.contains("units changed")));
        assert!(temperature_ranges_compatible(
            Some(&json!({"units":"%","min":60,"max":100,"step":1})),
            &json!({"units":"%","min":60,"max":100,"step":1}),
        ));
        assert!(!temperature_ranges_compatible(
            Some(&json!({"units":"C","min":60,"max":100,"step":1})),
            &json!({"units":"%","min":60,"max":100,"step":1}),
        ), "equal numeric ranges with different units are never interchangeable");
        let unsupported = decode(&snapshot("F")).unwrap();
        assert!(validate_temperature_lease_snapshot(&unsupported, 0, &json!({"tempLimitC":100}), &expected).is_err());
    }

    #[test]
    fn pinned_apply_target_rejects_ordinal_reorder_before_capability_reads() {
        let expected_row = json!({"deviceKey":"pci:0x00008086:0x0000e20b@3:0.0",
            "pciVendorId":"0x00008086","pciDeviceId":"0x0000e20b",
            "bdf":{"bus":3,"device":0,"function":0},"luid":"0x00000001:0x00000002"});
        let expected = super::super::gpu_apply_identity::identity_from_row(&expected_row).unwrap();
        let reordered_at_ordinal = json!({"deviceKey":"pci:0x00008086:0x0000e20b@4:0.0",
            "pciVendorId":"0x00008086","pciDeviceId":"0x0000e20b",
            "bdf":{"bus":4,"device":0,"function":0},"luid":"0x00000001:0x00000003"});
        assert!(validate_apply_target_row(&reordered_at_ordinal, &expected).is_err());
        assert!(validate_apply_target_row(&expected_row, &expected).is_ok());
        assert_eq!(super::super::gpu_apply_identity::unique_target_index(
            &[reordered_at_ordinal.clone(), expected_row.clone()], &expected).unwrap(), 1);
    }
    #[test]
    #[ignore = "live native apply plumbing; empty payload, no writes"]
    fn live_native_apply_empty_payload_when_requested() {
        let (root, store) = fixture_mode("stock");
        let args = encode_json(&json!([0, {}])).unwrap();
        let reply = invoke("apply-settings", &args, context(&store)).expect("native path available")
            .expect("native apply reply");
        let value = decode(&reply).unwrap().into_json().unwrap();
        assert_eq!(value["result"]["ok"], true);
        assert!(value["state"].is_object());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn stream_channels_proxy_in_mock_mode() {
        let (root, store) = fixture();
        let mock = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        let empty = json!({"t":"array","v":[]});
        for channel in ["stream-status", "stream-scenes", "stream-connect", "stream-disconnect", "stream-start", "stream-stop", "stream-duck", "stream-duck-restore"] {
            assert!(invoke(channel, &empty, mock).expect("mock mode claims the channel").is_err(), "{channel}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn apply_settings_is_native_and_fails_closed_before_any_deferral() {
        let (root, store) = fixture();
        let empty = json!({"t":"array","v":[]});
        // The native mock owns apply in mock mode; a payload without a device
        // id is refused there exactly like the JS mock's assertValidDeviceId.
        let mock = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        assert!(invoke("apply-settings", &empty, mock).expect("mock owns apply").is_err());
        // In a real run an absent renderer target proof no longer fails
        // closed; it delegates to the broker, which performs its own target
        // handling. Only a *present but malformed* proof refuses.
        assert!(invoke("apply-settings", &empty, context(&store)).is_none(),
            "absent proof delegates to the broker");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn driver_monitor_channels_are_native_and_defer_in_mock_mode() {
        let (root, store) = fixture();
        let empty = json!({"t":"array","v":[]});
        let mock = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        for channel in ["driver-monitor-status", "driver-monitor-check"] {
            assert!(invoke(channel, &empty, mock).expect("mock mode claims the channel").is_err(), "{channel}");
        }
        assert!(!root.join("driver-observations.json").exists(), "mock mode must not write the sidecar");
        for channel in ["driver-monitor-status", "driver-monitor-check"] {
            let error = invoke(channel, &encode_json(&json!([1])).unwrap(), context(&store)).unwrap().unwrap_err();
            assert_eq!(error, format!("{channel} takes no payload"));
        }

        let status = invoke("driver-monitor-status", &empty, context(&store)).unwrap().unwrap();
        let status = decode(&status).unwrap().into_json().unwrap();
        assert_eq!(status, json!({"schemaVersion":1,"observations":{},"transitions":{}}));

        crate::backend::driver_monitor::set_check_seam(json!([
            {"deviceKey":"pci:0x00008086:0x000056a0@3:0.0","driverVersion":"32.0.101.9030"}
        ]), Some("9-1-2026".to_owned()));
        let checked = invoke("driver-monitor-check", &empty, context(&store)).unwrap().unwrap();
        let checked = decode(&checked).unwrap().into_json().unwrap();
        assert_eq!(checked["observations"]["pci:0x00008086:0x000056a0@3:0.0"]["driverVersion"], "32.0.101.9030");
        assert_eq!(checked["observations"]["pci:0x00008086:0x000056a0@3:0.0"]["driverDate"], "9-1-2026");
        assert_eq!(checked["changes"], json!([]));
        assert!(root.join("driver-observations.json").is_file());
        let persisted = invoke("driver-monitor-status", &empty, context(&store)).unwrap().unwrap();
        let persisted = decode(&persisted).unwrap().into_json().unwrap();
        assert_eq!(persisted["observations"]["pci:0x00008086:0x000056a0@3:0.0"]["driverVersion"], "32.0.101.9030");
        // A changed version produces one native transition.
        crate::backend::driver_monitor::set_check_seam(json!([
            {"deviceKey":"pci:0x00008086:0x000056a0@3:0.0","driverVersion":"32.0.101.9031"}
        ]), Some("9-1-2026".to_owned()));
        let changed = invoke("driver-monitor-check", &empty, context(&store)).unwrap().unwrap();
        let changed = decode(&changed).unwrap().into_json().unwrap();
        assert_eq!(changed["changes"].as_array().unwrap().len(), 1);
        assert_eq!(changed["transitions"].as_object().unwrap().len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn intel_driver_read_only_channels_are_native_and_validate_arguments_exactly() {        let (root, store) = fixture();
        let empty = json!({"t":"array","v":[]});
        let mock = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        for channel in ["intel-driver-update-check", "intel-driver-library", "intel-driver-release",
            "intel-driver-download-status", "intel-driver-download-active", "intel-driver-download-page-open"] {
            assert!(invoke(channel, &empty, mock).expect("mock mode claims the channel").is_err(), "{channel}");
        }
        let error = |channel: &str, payload: Value| {
            invoke(channel, &encode_json(&payload).unwrap(), context(&store)).unwrap().unwrap_err()
        };
        assert_eq!(error("intel-driver-update-check", json!([1])), "intel-driver-update-check takes no payload");
        assert_eq!(error("intel-driver-library", json!(["other"])), "intel-driver-library: invalid kind");
        assert_eq!(error("intel-driver-library", json!(["arc", "extra"])), "intel-driver-library takes one payload");
        assert_eq!(error("intel-driver-release", json!(["arc", "../escape"])), "intel-driver-release: invalid version");
        assert_eq!(error("intel-driver-release", json!(["other", "32.0.101.9030"])), "intel-driver-release: invalid kind");
        assert_eq!(error("intel-driver-release", json!(["arc", "32.0.101.9030", "extra"])), "intel-driver-release takes two payloads");
        assert_eq!(error("intel-driver-download-status", json!(["arc", "32.0.101"])), "intel-driver-download-status: invalid version");
        assert_eq!(error("intel-driver-download-status", json!(["arc", "32.0.101.9030", "extra"])), "intel-driver-download-status takes two payloads");
        assert_eq!(error("intel-driver-download-active", json!([1])), "intel-driver-download-active takes no payload");
        assert_eq!(error("intel-driver-download-active", json!(["arc"])), "intel-driver-download-active takes no payload");
        assert_eq!(error("intel-driver-download-page-open", json!([])), "intel-driver-download-page-open: invalid kind");
        assert_eq!(error("intel-driver-download-page-open", json!(["arc", "bad"])), "intel-driver-download-page-open: invalid version");
        assert_eq!(error("intel-driver-download-page-open", json!(["arc", "32.0.101.9030", "extra"])), "intel-driver-download-page-open takes one or two payloads");

        let version = "32.0.101.9030";
        let status = invoke("intel-driver-download-status", &encode_json(&json!(["arc", version])).unwrap(), context(&store)).unwrap().unwrap();
        assert_eq!(decode(&status).unwrap().into_json().unwrap(), json!({"downloaded":false,"sizeBytes":null}));
        let target = root.join("DriverDownloads").join("arc").join(version).join("gfx_win_101.exe");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, [0x4d, 0x5a, 0, 0]).unwrap();
        let status = invoke("intel-driver-download-status", &encode_json(&json!(["arc", version])).unwrap(), context(&store)).unwrap().unwrap();
        assert_eq!(decode(&status).unwrap().into_json().unwrap(), json!({"downloaded":true,"sizeBytes":4}));
        let active = invoke("intel-driver-download-active", &empty, context(&store)).unwrap().unwrap();
        assert_eq!(decode(&active).unwrap().into_json().unwrap(), json!({"downloads":[]}));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn intel_driver_download_channels_are_native_and_validate_arguments_exactly() {
        let (root, store) = fixture();
        let empty = json!({"t":"array","v":[]});
        let mock = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        for channel in ["intel-driver-download-start", "intel-driver-download-cancel",
            "intel-driver-download-delete", "intel-driver-install"] {
            assert!(invoke(channel, &empty, mock).expect("mock mode claims the channel").is_err(), "{channel}");
        }
        let error = |channel: &str, payload: Value| {
            invoke(channel, &encode_json(&payload).unwrap(), context(&store)).unwrap().unwrap_err()
        };
        assert_eq!(error("intel-driver-download-start", json!(["arc"])), "intel-driver-download-start: invalid version");
        assert_eq!(error("intel-driver-download-start", json!(["other", "32.0.101.9030", true])), "intel-driver-download-start: invalid kind");
        assert_eq!(error("intel-driver-download-start", json!(["arc", "32.0.101.9030", false])), "Intel license agreement must be explicitly accepted");
        assert_eq!(error("intel-driver-download-start", json!(["arc", "32.0.101.9030", true, "extra"])), "intel-driver-download-start takes three payloads");
        assert_eq!(error("intel-driver-download-cancel", json!([])), "intel-driver-download-cancel: invalid kind");
        assert_eq!(error("intel-driver-download-cancel", json!(["arc", "extra"])), "intel-driver-download-cancel takes one payload");
        assert_eq!(error("intel-driver-download-delete", json!(["arc", "../escape"])), "intel-driver-download-delete: invalid version");
        assert_eq!(error("intel-driver-download-delete", json!(["arc", "32.0.101.9030", "extra"])), "intel-driver-download-delete takes two payloads");
        assert_eq!(error("intel-driver-install", json!(["arc", "../escape"])), "intel-driver-install: invalid version");
        assert_eq!(error("intel-driver-install", json!(["arc", "32.0.101.9030", "extra"])), "intel-driver-install takes two payloads");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn display_channels_remain_broker_owned_in_mock_runs() {
        let (root, store) = fixture();
        let mock = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        // Mock runs remain Electron-owned. Supplying the new expected-key
        // argument must not enable native display reads in mock mode.
        assert!(invoke("display:get", &encode_json(&json!([0])).unwrap(), mock).expect("mock owns display reads").is_ok());
        assert!(invoke("display:get", &encode_json(&json!([0, "pci:gpu-a"])).unwrap(), mock).expect("mock owns display reads").is_ok());
        assert!(invoke("display:apply", &encode_json(&json!([0, {}])).unwrap(), mock).expect("mock mode claims the channel").is_err());
        // The guard is irrelevant while the arm is absent, but it must not
        // admit an unelevated host either.
        assert!(!graphics_native_available(false, false));
        assert!(!root.join("settings.json").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn display_get_bridge_accepts_native_or_delegates_pre_mutation_declines() {
        let args = encode_json(&json!([2, "pci:gpu-a"])).unwrap();
        let payload = json!({"deviceKey":"pci:gpu-a", "adapterName":"Arc", "displays":[]});
        let mut calls = 0;

        assert!(route_display_get("display:get", &args, false, |_, _| {
            calls += 1;
            Ok(Some(payload.clone()))
        }).is_none());
        assert_eq!(calls, 0, "mock or unelevated routing must not touch the native seam");

        let no_expected_key = encode_json(&json!([2])).unwrap();
        assert_eq!(route_display_get("display:get", &no_expected_key, true, |_, _| {
            calls += 1;
            Ok(Some(payload.clone()))
        }), Some(Err("The selected graphics adapter identity is unavailable; refresh Display and try again.".into())));
        assert_eq!(calls, 0, "callers without physical identity must fail before native IO");

        let routed = route_display_get("display:get", &args, true, |device_id, key| {
            calls += 1;
            assert_eq!(device_id, 2);
            assert_eq!(key, "pci:gpu-a");
            Ok(Some(payload.clone()))
        });
        assert_eq!(calls, 1);
        assert_eq!(routed, Some(Ok(encode_json(&payload).unwrap())));

        // A keyed decline before reconciliation releases the native lock and
        // delegates; the broker now revalidates the same expected key under
        // its own Display lock.
        let mut declined = false;
        assert!(route_display_get("display:get", &args, true, |_, _| {
            declined = true;
            Ok(None)
        }).is_none());
        assert!(declined);
        // Reconciliation errors fail closed: do not hide an uncertain store
        // update by asking the broker to re-run the same read.
        assert_eq!(
            route_display_get("display:get", &args, true, |_, _| Err("reconciliation failed".into())),
            Some(Err("reconciliation failed".into())),
        );
        let stale_target = "The selected graphics adapter changed; refresh Display and try again.";
        assert_eq!(
            route_display_get("display:get", &args, true, |_, _| Err(stale_target.into())),
            Some(Err(stale_target.into())),
            "hard native errors are never downgraded into broker retries",
        );
        let runtime_unavailable = "The IGCL display runtime is unavailable.";
        assert_eq!(
            route_display_get("display:get", &args, true, |_, _| Err(runtime_unavailable.into())),
            Some(Err(runtime_unavailable.into())),
            "runtime errors from the native operation remain visible",
        );
    }

    #[test]
    fn display_get_args_validate_like_assert_valid_device_id() {
        let args = |payload: Value| encode_json(&payload).unwrap();
        assert_eq!(display_get_args("display:get", &args(json!([3]))).unwrap(), (3, None));
        assert_eq!(display_get_args("display:get", &args(json!([3, "pci:gpu-a"]))).unwrap(), (3, Some("pci:gpu-a".into())));
        // `invalid device id: ${JSON.stringify(v)}` for every non-id value.
        assert_eq!(display_get_args("display:get", &args(json!([-1]))).unwrap_err(), "invalid device id: -1");
        assert_eq!(display_get_args("display:get", &args(json!([1.5]))).unwrap_err(), "invalid device id: 1.5");
        assert_eq!(display_get_args("display:get", &args(json!(["0"]))).unwrap_err(), "invalid device id: \"0\"");
        assert_eq!(display_get_args("display:get", &args(json!([null]))).unwrap_err(), "invalid device id: null");
        assert_eq!(display_get_args("display:get", &args(json!([]))).unwrap_err(), "invalid device id: undefined");
        assert_eq!(display_get_args("display:get", &args(json!([0, 1]))).unwrap_err(), "invalid GPU target: expected device key must be a nonempty string");
        assert_eq!(display_get_args("display:get", &args(json!([0, "pci:gpu-a", "extra"]))).unwrap_err(), "display:get expects one device id and an optional expected device key");
    }

    #[test]
    fn display_get_outcomes_classify_the_attribution_line() {
        let args = encode_json(&json!([2, "pci:gpu-a"])).unwrap();
        // The documented pre-reconciliation decline: broker retries.
        let (outcome, summary, routed) = classify_display_get("display:get", &args, true, |_, _| Ok(None));
        assert_eq!(outcome, DisplayRouteOutcome::Declined("ownership"));
        assert_eq!(outcome.label(), "declined:ownership");
        assert!(routed.is_none(), "the label claims a fallback, so one must occur");
        // The summary is filled from the parse this call already did.
        assert_eq!(summary.device.as_deref(), Some("2"));
        assert_eq!(summary.device_key.as_deref(), Some("pci:gpu-a"));
        assert_eq!(summary.display_key, None);
        assert_eq!(
            display_get_line(&summary, outcome),
            "[display] get device=2 deviceKey=pci:gpu-a displayKey=n/a outcome=declined:ownership",
        );

        // Missing identity answers with an error; the broker never sees it, so
        // the label must not read as a decline.
        let no_expected_key = encode_json(&json!([2])).unwrap();
        let (outcome, _, routed) = classify_display_get("display:get", &no_expected_key, true, |_, _| Ok(None));
        assert_eq!(outcome.label(), "error:identity");
        assert!(routed.is_some_and(|routed| routed.is_err()), "an error answer is not a fallback");

        // An argument shape error is an error answer too.
        let invalid = encode_json(&json!([-1])).unwrap();
        let (outcome, _, routed) = classify_display_get("display:get", &invalid, true, |_, _| Ok(None));
        assert_eq!(outcome.label(), "error:shape");
        assert!(routed.is_some_and(|routed| routed.is_err()), "an error answer is not a fallback");

        let payload = json!({"deviceKey":"pci:gpu-a", "adapterName":"Arc", "displays":[]});
        let (outcome, _, routed) = classify_display_get("display:get", &args, true, |_, _| Ok(Some(payload.clone())));
        assert_eq!(outcome.label(), "native");
        assert_eq!(routed, Some(Ok(encode_json(&payload).unwrap())));

        // A payload the transport cannot encode is an error answer, never
        // `native`: the renderer receives the encode error.
        let mut deep = json!(1);
        for _ in 0..70 { deep = json!({"n": deep}); }
        let (outcome, _, routed) = classify_display_get("display:get", &args, true, |_, _| Ok(Some(deep.clone())));
        assert_eq!(outcome.label(), "error:encode");
        assert_eq!(routed, Some(encode_json(&deep)), "the error answer must be byte-identical");

        // A native error after reconciliation is never a broker retry.
        let (outcome, _, routed) = classify_display_get("display:get", &args, true, |_, _| Err("fail".into()));
        assert_eq!(outcome.label(), "error:fail-closed");
        assert_eq!(routed, Some(Err("fail".into())));
    }

    #[test]
    fn display_apply_outcomes_classify_the_attribution_line() {
        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let args = encode_json(&json!([4, {
            "deviceKey": device_key,
            "displayKey": format!("{device_key}|display|encoder-a|edid|abcd1234"),
            "patch": { "scalingMode": "centered" }
        }])).unwrap();

        // A pre-write decline never wrote: the broker safely retries.
        let (outcome, summary, routed) = classify_display_apply("display:apply", &args, true, |_, _, _, _| Ok(None));
        assert_eq!(outcome, DisplayRouteOutcome::Delegated("ownership"));
        assert_eq!(outcome.label(), "delegated:ownership");
        assert!(routed.is_none(), "the label claims a fallback, so one must occur");
        assert_eq!(summary.device.as_deref(), Some("4"));
        assert_eq!(summary.controls.as_deref(), Some("scalingMode"));

        let (outcome, _, routed) = classify_display_apply("display:apply", &args, true, |_, _, _, _| Err("fail".into()));
        assert_eq!(outcome.label(), "error:fail-closed");
        assert_eq!(routed, Some(Err("fail".into())), "an error answer is not a fallback");

        let payload = json!({"ok": true, "perControl": {}, "displayState": {}});
        let (outcome, _, routed) = classify_display_apply("display:apply", &args, true, |_, _, _, _| Ok(Some(payload.clone())));
        assert_eq!(outcome.label(), "native");
        assert_eq!(routed, Some(Ok(encode_json(&payload).unwrap())));

        // A payload with a key the transport refuses cannot encode: the native
        // apply succeeded, but the answer is an error, so the label says so.
        let unencodable = json!({"ok": true, "constructor": 1});
        let (outcome, _, routed) = classify_display_apply("display:apply", &args, true, |_, _, _, _| Ok(Some(unencodable.clone())));
        assert_eq!(outcome.label(), "error:encode");
        assert_eq!(routed, Some(encode_json(&unencodable)), "the error answer must be byte-identical");

        // A display key from another adapter is an identity decline.
        let foreign = encode_json(&json!([4, {
            "deviceKey": device_key,
            "displayKey": "pci:other|display|encoder-a|edid|abcd1234",
            "patch": { "scalingMode": "centered" }
        }])).unwrap();
        let (outcome, _, routed) = classify_display_apply("display:apply", &foreign, true, |_, _, _, _| Ok(None));
        assert_eq!(outcome.label(), "delegated:identity");
        assert!(routed.is_none());
    }

    #[test]
    fn display_apply_log_line_carries_every_attributed_field() {
        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        let args = encode_json(&json!([4, {
            "deviceKey": device_key,
            "displayKey": display_key,
            "patch": { "scalingMode": "stretched", "displayScalingMethod": "stretched" }
        }])).unwrap();
        let (outcome, summary, routed) =
            classify_display_apply("display:apply", &args, true, |_, _, _, _| Ok(None));
        assert!(routed.is_none());
        // The real logger path runs (never panics), and the whole line is
        // asserted: this is the check that would have caught the wire-form bug.
        log_display_apply(&summary, outcome);
        assert_eq!(
            display_apply_line(&summary, outcome),
            format!(
                "[display] apply device=4 deviceKey={device_key} displayKey={display_key} \
                 controls=scalingMode+displayScalingMethod outcome=delegated:ownership"
            ),
        );
    }

    #[test]
    fn display_log_summary_bounds_a_huge_patch_without_re_decoding() {
        // 1,000 control keys: the classifier keeps 16 and only counts the rest.
        let mut patch = Map::new();
        for index in 0..1_000 { patch.insert(format!("control{index}"), json!(true)); }
        let args = encode_json(&json!([4, {
            "deviceKey": "pci:gpu-a",
            "displayKey": "pci:gpu-a|display|encoder-a",
            "patch": patch,
        }])).unwrap();
        // Every key is unknown, so the plan declines before the native seam -
        // which must never be touched.
        let (outcome, summary, routed) = classify_display_apply(
            "display:apply", &args, true,
            |_, _, _, _| panic!("an unknown control must decline before native IO"),
        );
        assert_eq!(outcome.label(), "delegated:shape");
        assert!(routed.is_none());
        assert_eq!(summary.controls.as_deref(), Some("all(16)+984"));
        // The line builder takes only the summary: there is no request left to
        // re-decode, and the line stays bounded.
        let line = display_apply_line(&summary, outcome);
        assert!(line.ends_with("controls=all(16)+984 outcome=delegated:shape"));
        assert!(line.len() < 512, "the line stays bounded");
    }

    #[test]
    fn display_control_summary_names_requested_controls_in_execution_order() {
        let summary = |patch: Value| {
            let patch = patch;
            display_control_summary(patch.as_object().unwrap().keys().map(String::as_str))
        };
        assert_eq!(
            summary(json!({
                "scalingMode": "custom",
                "displayScalingMethod": "custom",
                "scalingCustom": {"x": 50, "y": 50}
            })).as_deref(),
            Some("scalingMode+displayScalingMethod"),
            "the Custom pair is a companion, not a control",
        );
        assert_eq!(
            summary(json!({"saturation": 1.2, "hue": 3.0})).as_deref(),
            Some("hue+saturation"),
            "the map's own key order is never the logged order",
        );
        assert_eq!(
            summary(json!({
                "quantizationRange": "full",
                "wireFormat": {"model": "RGB", "depth": 8},
                "hue": 1.0,
                "variableRefreshRate": true,
                "globalVrrMode": "disabled"
            })).as_deref(),
            Some("all(5)"),
            "a wide Apply-all request stays one short token",
        );
        assert_eq!(
            summary(json!({"replaceExistingColorSettings": true})).as_deref(),
            None,
            "the acknowledgement flag alone is not a control set",
        );
    }

    #[test]
    fn display_log_lines_escape_injected_control_characters() {
        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let forged_device = format!("{device_key}\n[runtime] forged");
        let args = encode_json(&json!([4, {
            "deviceKey": forged_device,
            "displayKey": format!("{forged_device}|display|forged\t\u{7f}\r"),
            "patch": { "scalingMode": "centered" }
        }])).unwrap();
        let (outcome, summary, routed) =
            classify_display_apply("display:apply", &args, true, |_, _, _, _| Ok(None));
        assert!(routed.is_none());
        let line = display_apply_line(&summary, outcome);
        assert_eq!(line.lines().count(), 1, "a forged key must not start a second line");
        assert!(!line.contains('\n') && !line.contains('\r') && !line.contains('\t'));
        assert!(line.contains("\\n[runtime] forged"), "the newline is escaped, not dropped");
        assert!(line.contains("forged\\t\\u{7f}\\r"), "every control character is escaped");
        assert!(line.ends_with("outcome=delegated:ownership"));

        let get_args = encode_json(&json!([2, "pci:gpu-a\n[runtime] forged"])).unwrap();
        let (outcome, summary, _) =
            classify_display_get("display:get", &get_args, true, |_, _| Ok(None));
        let get_line = display_get_line(&summary, outcome);
        assert_eq!(get_line.lines().count(), 1, "the get line is one line too");
        assert!(get_line.contains("\\n[runtime] forged"));

        // The cap applies to the escaped text and never splits an escape.
        let control_key = "\n".repeat(200);
        let escaped_controls = display_log_text(&control_key);
        assert_eq!(escaped_controls.chars().count(), 96);
        assert_eq!(escaped_controls.matches("\\n").count(), 48);
        let long_key = "k".repeat(200);
        assert_eq!(display_log_text(&long_key).chars().count(), 96);
    }

    #[test]
    fn display_apply_bridge_routes_only_one_valid_retro_scaling_field() {
        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        let args = encode_json(&json!([4, {
            "deviceKey": device_key,
            "displayKey": display_key,
            "patch": { "scalingMethod": { "enabled": true, "method": "nearest-neighbour" } }
        }])).unwrap();
        let response = json!({
            "ok": true,
            "perControl": { "scalingMethod": { "ok": true } },
            "displayState": { "deviceKey": device_key, "displays": [] },
        });
        let mut calls = 0;
        let routed = route_display_apply("display:apply", &args, true,
            |id, key, display, plan| {
                calls += 1;
                assert_eq!(id, 4);
                assert_eq!(key, device_key);
                assert_eq!(display, display_key);
                assert_eq!(plan.fields(), vec![NativeDisplayApplyField::RetroScaling(
                    super::super::display_retro_scaling_apply::RetroScalingWrite {
                        enabled: true,
                        method: super::super::display_retro_scaling_apply::RetroScalingMethod::NearestNeighbour,
                    }
                )]);
                Ok(Some(response.clone()))
            });
        assert_eq!(calls, 1);
        assert_eq!(routed, Some(Ok(encode_json(&response).unwrap())));
    }

    #[test]
    fn display_apply_bridge_routes_ordinary_scaling_mode_selections_natively() {
        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        // The renderer's four verified ordinary shapes (graphics.ts
        // displayPayloadForControl): the raw flag alone, the GPU method alias,
        // and either of those plus the Retro disable companion.
        let shapes = [
            json!({ "scalingMode": "centered" }),
            json!({ "scalingMode": "stretched", "displayScalingMethod": "stretched" }),
            json!({
                "scalingMode": "identity",
                "displayScalingMethod": "maintain-display-scaling",
                "scalingMethod": { "enabled": false, "method": "nearest-neighbour" }
            }),
            json!({
                "scalingMode": "aspect-ratio-centered-max",
                "scalingMethod": { "enabled": false, "method": "integer" }
            }),
        ];
        for patch in shapes {
            let args = encode_json(&json!([4, {
                "deviceKey": device_key,
                "displayKey": display_key,
                "patch": patch,
            }])).unwrap();
            let mut calls = 0;
            let routed = route_display_apply("display:apply", &args, true, |id, key, display, _| {
                calls += 1;
                assert_eq!((id, key, display), (4, device_key, display_key.as_str()));
                // A pre-write decline inside the native arm is a broker retry.
                Ok(None)
            });
            assert_eq!(calls, 1, "an ordinary Scaling Mode selection must route natively: {patch}");
            assert_eq!(routed, None);
        }
    }

    #[test]
    fn display_apply_bridge_routes_retro_entry_pair_as_one_adapter_transaction() {
        use super::super::display_retro_scaling_apply::{RetroScalingMethod, RetroScalingWrite};

        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        let entry = json!({
            "scalingMode": "identity",
            "scalingMethod": { "enabled": true, "method": "integer" },
        });
        let cases = [
            (entry.clone(), false, false),
            (json!({
                "scalingMode": "identity",
                "displayScalingMethod": "nearest-neighbour",
                "scalingMethod": { "enabled": true, "method": "nearest-neighbour" },
            }), true, false),
            (json!({
                "quantizationRange": "full",
                "scalingMode": "identity",
                "scalingMethod": { "enabled": true, "method": "integer" },
                "hue": 12,
            }), false, true),
        ];
        for (patch, has_method_alias, composed) in cases {
            let args = encode_json(&json!([4, {
                "deviceKey": device_key,
                "displayKey": display_key,
                "patch": patch,
            }])).unwrap();
            let mut calls = 0;
            let routed = route_display_apply("display:apply", &args, true,
                |id, key, display, plan| {
                    calls += 1;
                    assert_eq!((id, key, display), (4, device_key, display_key.as_str()));
                    let fields = plan.fields();
                    let entry_field = fields.iter().find(|field|
                        matches!(field, NativeDisplayApplyField::RetroScalingEntry { .. }))
                        .expect("the entry pair is one native Retro step");
                    assert_eq!(*entry_field, NativeDisplayApplyField::RetroScalingEntry {
                        write: RetroScalingWrite {
                            enabled: true,
                            method: if has_method_alias { RetroScalingMethod::NearestNeighbour }
                                else { RetroScalingMethod::Integer },
                        },
                        has_method_alias,
                    });
                    assert!(plan.control_keys().contains(&"scalingMethod"));
                    if has_method_alias {
                        assert!(plan.control_keys().contains(&"displayScalingMethod"));
                        assert!(plan.control_keys().contains(&"scalingMode"));
                    } else {
                        assert!(!plan.control_keys().contains(&"scalingMode"));
                    }
                    assert!(!fields.iter().any(|field|
                        matches!(field, NativeDisplayApplyField::ScalingMode(_))),
                        "Electron mirrors identity and does not call the raw scaling setter");
                    if composed {
                        assert_eq!(fields.get(1), Some(entry_field),
                            "the entry write follows earlier controls and occupies the renderer's scaling slot");
                        assert!(matches!(fields.first(), Some(NativeDisplayApplyField::QuantizationRange(2))));
                        assert!(matches!(fields.last(), Some(NativeDisplayApplyField::Color(_))));
                    } else {
                        assert_eq!(fields, vec![*entry_field]);
                    }
                    Ok(None)
                });
            assert_eq!(calls, 1, "the complete UI entry request routes as one native plan: {patch}");
            assert_eq!(routed, None);
        }
    }

    #[test]
    fn retro_entry_response_mirrors_the_single_retro_result_like_electron() {
        use super::super::display_retro_scaling_apply::{
            RetroScalingApplyResult, RetroScalingMethod, RetroScalingObservation,
        };

        let applied = RetroScalingApplyResult {
            ok: true,
            error_code: None,
            message: None,
            read_back: Some(RetroScalingObservation {
                enabled: true,
                method: Some(RetroScalingMethod::Integer),
            }),
            read_back_equal: true,
            silent_noop: Some(false),
            rollback_attempted: false,
            rollback_verified: false,
            state_may_have_changed: false,
        };
        for has_method_alias in [false, true] {
            let controls = retro_scaling_entry_per_control(&applied, has_method_alias);
            assert_eq!(controls["scalingMethod"]["ok"], json!(true));
            assert_eq!(controls.contains_key("displayScalingMethod"), has_method_alias);
            if has_method_alias {
                assert_eq!(controls["scalingMode"]["ok"], json!(true));
                assert_eq!(controls["scalingMode"]["internal"], json!(true));
                assert_eq!(controls["displayScalingMethod"]["internal"], json!(true));
                assert_eq!(controls["displayScalingMethod"]["readBackEqual"], json!(true));
            } else {
                assert!(!controls.contains_key("scalingMode"),
                    "the renderer's alias-free entry shape has no scalingMode result in Electron");
            }
        }

        let failed_after_foreign_write = RetroScalingApplyResult {
            ok: false,
            error_code: Some("io-failed"),
            message: Some("current state may belong to another writer".into()),
            read_back: Some(RetroScalingObservation {
                enabled: true,
                method: Some(RetroScalingMethod::NearestNeighbour),
            }),
            read_back_equal: false,
            silent_noop: Some(false),
            rollback_attempted: false,
            rollback_verified: false,
            state_may_have_changed: true,
        };
        let controls = retro_scaling_entry_per_control(&failed_after_foreign_write, false);
        assert_eq!(controls["scalingMethod"]["ok"], json!(false));
        assert!(!controls.contains_key("scalingMode"));
        let controls = retro_scaling_entry_per_control(&failed_after_foreign_write, true);
        assert_eq!(controls["scalingMode"]["ok"], json!(false));
        assert_eq!(controls["scalingMode"]["internal"], json!(true));
        assert_eq!(controls["scalingMode"]["message"], json!("current state may belong to another writer"));
    }

    #[test]
    fn display_apply_bridge_routes_custom_scaling_pairs_natively() {
        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        // The renderer's Custom shape (graphics.ts:2282, :2308): the raw flag
        // and the remembered pair always travel together, with the IGS
        // hardware-modeset acknowledgement. The optional alias is the same
        // coupled selection Electron validates in scalingAliasPayloadError.
        let shapes = [
            (json!({ "scalingMode": "custom", "scalingCustom": { "x": 80, "y": 70, "hardwareModeSet": true } }), (80, 70), false, false),
            (json!({ "scalingMode": "custom", "scalingCustom": { "x": 100, "y": 100 } }), (100, 100), false, false),
            (json!({
                "scalingMode": "custom",
                "displayScalingMethod": "custom",
                "scalingCustom": { "x": 35, "y": 90, "hardwareModeSet": true }
            }), (35, 90), true, false),
            (json!({
                "scalingMode": "custom",
                "scalingCustom": { "x": 80, "y": 70 },
                "scalingMethod": { "enabled": false, "method": "integer" }
            }), (80, 70), false, true),
        ];
        for (patch, pair, has_method_alias, has_retro_disable) in shapes {
            let args = encode_json(&json!([4, {
                "deviceKey": device_key,
                "displayKey": display_key,
                "patch": patch,
            }])).unwrap();
            let mut calls = 0;
            let routed = route_display_apply("display:apply", &args, true, |id, key, display, field| {
                calls += 1;
                assert_eq!((id, key, display), (4, device_key, display_key.as_str()));
                // A Custom pair routes as the one Scaling Mode step of its plan.
                assert_eq!(field.fields().len(), 1, "a Custom pair is one control: {patch}");
                let NativeDisplayApplyField::ScalingMode(requested) = field.fields()[0] else {
                    panic!("a Custom pair must route as a scaling mode: {patch}");
                };
                assert_eq!(requested.scaling_type, 16);
                assert_eq!(requested.custom, Some(pair));
                assert_eq!(requested.has_method_alias, has_method_alias);
                assert_eq!(requested.retro_disable.is_some(), has_retro_disable);
                Ok(None)
            });
            assert_eq!(calls, 1, "a Custom pair must route natively: {patch}");
            assert_eq!(routed, None);
        }
    }

    #[test]
    fn display_apply_bridge_keeps_custom_and_unowned_scaling_keys_broker_owned() {
        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        let declined = [
            // A pairless Custom request stays broker-owned: Electron derives
            // the retained pair itself (`igcl-display-scaling.js:113-119`).
            json!({ "scalingMode": "custom" }),
            // Coordinates never travel alone; the renderer always pairs them
            // with `scalingMode: 'custom'` (graphics.ts:2282, :2308).
            json!({ "scalingCustom": { "x": 80, "y": 70, "hardwareModeSet": true } }),
            // Coordinates with any other raw mode are Electron's to refuse.
            json!({ "scalingMode": "centered", "scalingCustom": { "x": 80, "y": 70 } }),
            json!({ "scalingMode": "identity", "scalingCustom": { "x": 80, "y": 70 } }),
            // Out-of-range or mistyped coordinates are Electron's own
            // validation paths (`ipc-core.js:428-435`).
            json!({ "scalingMode": "custom", "scalingCustom": { "x": 101, "y": 70 } }),
            json!({ "scalingMode": "custom", "scalingCustom": { "x": 80.5, "y": 70 } }),
            json!({ "scalingMode": "custom", "scalingCustom": { "x": "80", "y": 70 } }),
            json!({ "scalingMode": "custom", "scalingCustom": { "x": 80, "y": 70, "hardwareModeSet": "yes" } }),
            // The native write couples hardware-mode to type 16, so an explicit
            // `false` cannot be represented here.
            json!({ "scalingMode": "custom", "scalingCustom": { "x": 80, "y": 70, "hardwareModeSet": false } }),
            json!({ "scalingMode": "custom", "scalingCustom": { "x": 80, "y": 70, "extra": true } }),
            // An alias that disagrees with the raw flag is Electron-owned.
            json!({ "scalingMode": "centered", "displayScalingMethod": "custom" }),
            json!({ "scalingMode": "custom", "displayScalingMethod": "centered", "scalingCustom": { "x": 80, "y": 70 } }),
            json!({ "scalingMode": "centered", "displayScalingMethod": "stretched" }),
            // An enabled Retro method only couples to the raw identity entry.
            json!({ "scalingMode": "centered", "scalingMethod": { "enabled": true, "method": "integer" } }),
            json!({ "scalingMode": "identity", "scalingMethod": { "enabled": true, "method": "integer", "extra": true } }),
            json!({ "scalingMode": "identity", "displayScalingMethod": "nearest-neighbour", "scalingMethod": { "enabled": true, "method": "integer" } }),
            // Unknown raw name / disable method.
            json!({ "scalingMode": "bogus" }),
            json!({ "scalingMode": "centered", "scalingMethod": { "enabled": false, "method": "bogus" } }),
        ];
        for patch in declined {
            let args = encode_json(&json!([4, {
                "deviceKey": device_key,
                "displayKey": display_key,
                "patch": patch,
            }])).unwrap();
            let mut calls = 0;
            assert!(route_display_apply("display:apply", &args, true, |_, _, _, _| {
                calls += 1;
                Ok(Some(json!({ "unexpected": true })))
            }).is_none(), "the whole request must decline before any native write: {patch}");
            assert_eq!(calls, 0, "no native arm may run for a broker-owned shape: {patch}");
        }
        // Control row: the Custom boundary must not swallow ordinary modes.
        let args = encode_json(&json!([4, {
            "deviceKey": device_key,
            "displayKey": display_key,
            "patch": { "scalingMode": "custom" },
        }])).unwrap();
        assert!(route_display_apply("display:apply", &args, true, |_, _, _, _| Ok(None)).is_none());
        let args = encode_json(&json!([4, {
            "deviceKey": device_key,
            "displayKey": display_key,
            "patch": { "scalingMode": "centered" },
        }])).unwrap();
        let mut calls = 0;
        assert!(route_display_apply("display:apply", &args, true, |_, _, _, _| {
            calls += 1;
            Ok(None)
        }).is_none());
        assert_eq!(calls, 1, "the Custom boundary must not swallow ordinary Scaling Mode");
    }

    #[test]
    fn display_apply_bridge_routes_color_patches_natively() {
        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        // Every verified renderer color shape: a single control, a pair, all
        // four, and the acknowledgement flag (which is not a control).
        let shapes = [
            json!({ "hue": 12 }),
            json!({ "hue": 12, "saturation": 1.2 }),
            json!({ "brightness": -8 }),
            json!({ "contrast": 0.9, "replaceExistingColorSettings": true }),
            json!({ "hue": 12, "saturation": 1.2, "brightness": -8, "contrast": 0.9 }),
            json!({ "hue": 12, "replaceExistingColorSettings": false }),
        ];
        for patch in shapes {
            let args = encode_json(&json!([4, {
                "deviceKey": device_key,
                "displayKey": display_key,
                "patch": patch.clone(),
            }])).unwrap();
            let mut calls = 0;
            let routed = route_display_apply("display:apply", &args, true, |id, key, display, field| {
                calls += 1;
                assert_eq!((id, key, display), (4, device_key, display_key.as_str()));
                assert_eq!(field.fields().len(), 1, "the colour patch is one control group set: {patch}");
                let NativeDisplayApplyField::Color(requested) = field.fields()[0] else {
                    panic!("a color patch must route as a color field: {patch}");
                };
                assert_eq!(requested.replace_existing, patch.get("replaceExistingColorSettings") == Some(&json!(true)));
                // The acknowledgement flag is never a control key.
                assert_eq!(requested.requested_keys().count(),
                    patch.as_object().unwrap().keys().filter(|key| *key != "replaceExistingColorSettings").count());
                Ok(None)
            });
            assert_eq!(calls, 1, "a color patch must route natively: {patch}");
            assert_eq!(routed, None);
        }
    }

    #[test]
    fn display_apply_bridge_keeps_unowned_color_shapes_broker_owned() {
        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        let declined = [
            // The acknowledgement flag alone is not a control and must never
            // reach a native seam.
            json!({ "replaceExistingColorSettings": true }),
            // An acknowledgement beside a non-colour control stays broker-owned:
            // the flag never becomes a control of its own.
            json!({ "replaceExistingColorSettings": true, "quantizationRange": "full" }),
            // Foreign keys and shapes Electron answers itself.
            json!({ "hue": 12, "superResolution": true }),
            json!({ "hue": 12, "aurora": true }),
            // Electron's own out-of-range path needs a string, not a number.
            json!({ "hue": "12" }),
            json!({ "hue": 12, "replaceExistingColorSettings": "yes" }),
        ];
        for patch in declined {
            let args = encode_json(&json!([4, {
                "deviceKey": device_key,
                "displayKey": display_key,
                "patch": patch,
            }])).unwrap();
            let mut calls = 0;
            assert!(route_display_apply("display:apply", &args, true, |_, _, _, _| {
                calls += 1;
                Ok(Some(json!({ "unexpected": true })))
            }).is_none(), "the whole request must decline before any native write: {patch}");
            assert_eq!(calls, 0, "no native arm may run for a broker-owned shape: {patch}");
        }
    }

    #[test]
    fn color_per_control_matches_electron_and_omits_absent_optionals() {
        use super::super::display_color_apply::{
            DisplayColorApplyOutcome, DisplayColorApplyResult, DisplayColorGroup, DisplayColorPatch,
        };
        let requested = DisplayColorPatch {
            hue: Some(12.0), saturation: Some(1.2), brightness: Some(-8.0), contrast: Some(0.9),
            replace_existing: true,
        };
        let accepted = |values| DisplayColorApplyResult {
            ok: true, error_code: None,
            message: Some(super::super::display_color_apply::DISPLAY_COLOR_SENT_MESSAGE.to_owned()),
            requested: Some(values), readback_unavailable: true, intent_saved: true,
            state_may_have_changed: false,
        };
        let applied = DisplayColorApplyOutcome { groups: vec![
            (DisplayColorGroup::HueSaturation, accepted((12.0, 1.2))),
            (DisplayColorGroup::BrightnessContrast, accepted((-8.0, 0.9))),
        ] };
        let per_control = display_color_per_control(&requested, &applied);
        assert_eq!(per_control.len(), 4, "one entry per requested control");
        assert_eq!(per_control.keys().map(String::as_str).collect::<Vec<_>>(),
            vec!["hue", "saturation", "brightness", "contrast"]);
        assert!(!per_control.contains_key(super::DISPLAY_COLOR_FLAG),
            "the acknowledgement flag is never a perControl entry");
        for key in ["hue", "saturation", "brightness", "contrast"] {
            let entry = &per_control[key];
            assert_eq!(entry["ok"], json!(true));
            assert_eq!(entry["verification"], json!("readback-unavailable"));
            assert_eq!(entry["message"], json!(
                "The driver accepted the color settings. Values shown are saved by Arc Power; current-value read-back is unavailable."));
            assert!(entry.get("errorCode").is_none(), "{key} must omit absent optionals");
        }
        assert!(per_control.values().all(|entry| !entry.is_null()), "no null placeholders");

        // A refused group reports every one of its requested controls, and only
        // those controls, with Electron's error envelope.
        let requested = DisplayColorPatch { hue: Some(12.0), contrast: Some(0.9), ..DisplayColorPatch::default() };
        let refused = DisplayColorApplyOutcome { groups: vec![
            (DisplayColorGroup::HueSaturation, DisplayColorApplyResult::failed(
                "unsupported", super::super::display_color_apply::DISPLAY_COLOR_REPLACE_REQUIRED_MESSAGE)),
            (DisplayColorGroup::BrightnessContrast, DisplayColorApplyResult::failed(
                "io-failed", "The driver rejected the display color settings.")),
        ] };
        let per_control = display_color_per_control(&requested, &refused);
        assert_eq!(per_control.keys().map(String::as_str).collect::<Vec<_>>(), vec!["hue", "contrast"]);
        assert_eq!(per_control["hue"], json!({
            "ok": false,
            "errorCode": "unsupported",
            "message": "Use Apply Arc Power settings to replace the corresponding IGS adjustments with Arc Power settings.",
        }));
        assert_eq!(per_control["contrast"]["errorCode"], json!("io-failed"));
        assert!(per_control["hue"].get("verification").is_none(), "a refusal never claims read-back");
    }

    #[test]
    fn display_apply_bridge_maps_every_ordinary_scaling_mode_name() {
        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        for (name, scaling_type) in [
            ("identity", 1),
            ("centered", 2),
            ("stretched", 4),
            ("aspect-ratio-centered-max", 8),
        ] {
            let args = encode_json(&json!([4, {
                "deviceKey": device_key,
                "displayKey": display_key,
                "patch": { "scalingMode": name },
            }])).unwrap();
            let routed = route_display_apply("display:apply", &args, true, |_, _, _, plan| {
                assert_eq!(plan.fields(), vec![NativeDisplayApplyField::ScalingMode(
                    super::super::display_scaling_apply::DisplayScalingPatch {
                        scaling_type,
                        custom: None,
                        has_method_alias: false,
                        retro_disable: None,
                    }
                )]);
                Ok(Some(json!({ "ok": true })))
            });
            assert!(routed.is_some(), "{name} must route natively");
        }
    }

    #[test]
    fn display_apply_bridge_maps_the_coupled_retro_exit_companion() {
        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        let args = encode_json(&json!([4, {
            "deviceKey": device_key,
            "displayKey": display_key,
            "patch": {
                "scalingMode": "identity",
                "displayScalingMethod": "maintain-display-scaling",
                "scalingMethod": { "enabled": false, "method": "nearest-neighbour" },
            },
        }])).unwrap();
        let routed = route_display_apply("display:apply", &args, true, |_, _, _, plan| {
            // A request made only of the Scaling Mode group keeps the shipped
            // single transaction: the disable pair is that transaction's
            // companion, never a second step (P2/P4 unchanged).
            assert_eq!(plan.fields(), vec![
                NativeDisplayApplyField::ScalingMode(
                    super::super::display_scaling_apply::DisplayScalingPatch {
                        scaling_type: 1,
                        custom: None,
                        has_method_alias: true,
                        retro_disable: Some(
                            super::super::display_retro_scaling_apply::RetroScalingMethod::NearestNeighbour,
                        ),
                    }
                ),
            ]);
            Ok(Some(json!({ "ok": true })))
        });
        assert!(routed.is_some());
    }

    #[test]
    fn scaling_mode_envelope_matches_electron_and_omits_absent_optionals() {
        let accepted = scaling_mode_apply_result();
        let per_control = display_scaling_mode_per_control(&accepted, 2);
        assert_eq!(per_control["ok"], json!(true));
        assert_eq!(per_control["readBackEqual"], json!(true));
        assert_eq!(per_control["activeReadBackEqual"], json!(true));
        assert_eq!(per_control["preferredReadBackEqual"], json!(true));
        assert_eq!(per_control["deferred"], json!(false));
        assert_eq!(per_control["verification"], json!("native-active"));
        assert_eq!(per_control["selectionSaved"], json!(true));
        assert_eq!(per_control["warning"], json!(DISPLAY_SCALING_FLASH_WARNING));
        assert_eq!(per_control["silentNoop"], json!(false));
        for absent in ["errorCode", "message", "nativePreferenceRestoreOk", "retroRestoreOk"] {
            assert!(!per_control.contains_key(absent), "{absent} must be omitted, never null");
        }
        assert!(per_control.values().all(|value| !value.is_null()), "no null placeholders");

        // A driver-deferred GPU preference is verified by its preferred tuple.
        let mut deferred = scaling_mode_apply_result();
        deferred.scaling.active_read_back_equal = false;
        deferred.scaling.deferred = true;
        let per_control = display_scaling_mode_per_control(&deferred, 4);
        assert_eq!(per_control["verification"], json!("native-preference"));
        assert_eq!(per_control["deferred"], json!(true));
        assert_eq!(per_control["message"], json!(DEFERRED_GPU_SCALING_MESSAGE));

        // Display Scaling names Electron's separate persisted selection.
        let per_control = display_scaling_mode_per_control(&scaling_mode_apply_result(), 1);
        assert_eq!(per_control["message"], json!(IDENTITY_SCALING_MESSAGE));
    }

    #[test]
    fn scaling_mode_refusal_envelope_has_no_set_boundary_fields() {
        use super::super::display_scaling_apply::DisplayScalingModeApplyResult;

        let refused = DisplayScalingModeApplyResult::failed(
            "unsupported", super::super::display_scaling_apply::RETRO_SCALING_ACTIVE_REFUSAL,
        );
        let per_control = display_scaling_mode_per_control(&refused, 2);
        assert_eq!(per_control["ok"], json!(false));
        assert_eq!(per_control["errorCode"], json!("unsupported"));
        assert_eq!(
            per_control["message"],
            json!(super::super::display_scaling_apply::RETRO_SCALING_ACTIVE_REFUSAL)
        );
        assert_eq!(per_control["readBackEqual"], json!(false));
        assert_eq!(per_control["deferred"], json!(false));
        assert_eq!(per_control["verification"], json!("unverified"));
        for absent in ["silentNoop", "selectionSaved", "warning", "retroRestoreOk"] {
            assert!(!per_control.contains_key(absent), "{absent} must be omitted");
        }

        // A successful SET with an unverified read-back is a silent no-op.
        let mut noop = scaling_mode_apply_result();
        noop.scaling.ok = false;
        noop.scaling.error_code = Some("io-failed");
        noop.scaling.message = Some("display scaling read-back did not verify requested type 2".into());
        noop.scaling.read_back_equal = false;
        noop.scaling.active_read_back_equal = false;
        noop.scaling.preferred_read_back_equal = false;
        noop.scaling.driver_apply_succeeded = false;
        noop.scaling.selection_saved = false;
        let per_control = display_scaling_mode_per_control(&noop, 2);
        assert_eq!(per_control["silentNoop"], json!(true));
        assert_eq!(per_control["readBackEqual"], json!(false));

        // A first-time Custom entry whose neutral initialization did not verify
        // stops before the requested pair's SET. The rollback is reported, but
        // the entry must not claim the requested selection was a silent no-op.
        let mut uninitialized = scaling_mode_apply_result();
        uninitialized.scaling.ok = false;
        uninitialized.scaling.error_code = Some("io-failed");
        uninitialized.scaling.message =
            Some("IGCL neutral custom scaling initialization did not verify".into());
        uninitialized.scaling.setter_succeeded = Some(true);
        uninitialized.scaling.requested_set = None;
        uninitialized.scaling.driver_apply_succeeded = false;
        uninitialized.scaling.read_back_equal = false;
        uninitialized.scaling.active_read_back_equal = false;
        uninitialized.scaling.preferred_read_back_equal = false;
        uninitialized.scaling.selection_saved = false;
        uninitialized.scaling.rollback_attempted = true;
        uninitialized.scaling.rollback_verified = true;
        let per_control = display_scaling_mode_per_control(&uninitialized, 16);
        assert!(!per_control.contains_key("silentNoop"),
            "the requested pair was never SET, so there is no silent no-op to report");
        assert_eq!(per_control["nativePreferenceRestoreOk"], json!(true));
        assert_eq!(per_control["verification"], json!("unverified"));
        assert_eq!(per_control["deferred"], json!(false));
        assert!(!per_control.contains_key("selectionSaved"));
        assert!(per_control.values().all(|value| !value.is_null()), "no null placeholders");

        // A first-time Custom entry whose initialization SET was accepted but
        // whose read-back is unavailable: no witness, therefore no rollback
        // write and no restoration claim. This is the exact per-control surface
        // the renderer shows for that failure.
        let mut unwitnessed = scaling_mode_apply_result();
        unwitnessed.scaling.ok = false;
        unwitnessed.scaling.error_code = Some("io-failed");
        unwitnessed.scaling.message = Some(
            "display scaling custom initialization read-back failed: display scaling GET failed: simulated post-SET read-back GET failure; no rollback was written".into());
        unwitnessed.scaling.read_back = None;
        unwitnessed.scaling.read_back_equal = false;
        unwitnessed.scaling.active_read_back_equal = false;
        unwitnessed.scaling.preferred_read_back_equal = false;
        unwitnessed.scaling.readback_reported = false;
        unwitnessed.scaling.driver_apply_succeeded = false;
        unwitnessed.scaling.setter_succeeded = Some(true);
        unwitnessed.scaling.requested_set = None;
        unwitnessed.scaling.deferred = false;
        unwitnessed.scaling.rollback_attempted = false;
        unwitnessed.scaling.rollback_verified = false;
        unwitnessed.scaling.state_may_have_changed = true;
        unwitnessed.scaling.selection_saved = false;
        let per_control = display_scaling_mode_per_control(&unwitnessed, 16);
        assert_eq!(per_control["ok"], json!(false));
        assert_eq!(per_control["errorCode"], json!("io-failed"));
        assert_eq!(per_control["readBackEqual"], json!(false));
        assert_eq!(per_control["activeReadBackEqual"], json!(false));
        assert_eq!(per_control["preferredReadBackEqual"], json!(false));
        assert_eq!(per_control["deferred"], json!(false));
        assert_eq!(per_control["verification"], json!("unverified"));
        for absent in ["selectionSaved", "warning", "silentNoop", "nativePreferenceRestoreOk", "retroRestoreOk"] {
            assert!(!per_control.contains_key(absent),
                "{absent} must be omitted when no read-back witness exists");
        }
        assert_eq!(
            per_control["message"],
            json!("display scaling custom initialization read-back failed: display scaling GET failed: simulated post-SET read-back GET failure; no rollback was written"),
        );
        assert!(per_control.values().all(|value| !value.is_null()), "no null placeholders");

        // A first-time Custom entry whose read-back proves a tuple this
        // transaction did not write (an external writer moved the mode). The
        // state is foreign, so no rollback is written and nothing claims a
        // restoration. This is the exact per-control surface for that failure.
        let mut foreign = scaling_mode_apply_result();
        foreign.scaling.ok = false;
        foreign.scaling.error_code = Some("io-failed");
        foreign.scaling.message = Some(
            "the display scaling state changed to a tuple this transaction did not set (enabled=true, type=2, custom=100x100, preferred=Some(2)) after the neutral Custom initialization; no rollback was written".into());
        foreign.scaling.read_back = None;
        foreign.scaling.read_back_equal = false;
        foreign.scaling.active_read_back_equal = false;
        foreign.scaling.preferred_read_back_equal = false;
        foreign.scaling.readback_reported = false;
        foreign.scaling.driver_apply_succeeded = false;
        foreign.scaling.setter_succeeded = Some(true);
        foreign.scaling.requested_set = None;
        foreign.scaling.deferred = false;
        foreign.scaling.rollback_attempted = false;
        foreign.scaling.rollback_verified = false;
        foreign.scaling.state_may_have_changed = true;
        foreign.scaling.selection_saved = false;
        let per_control = display_scaling_mode_per_control(&foreign, 16);
        assert_eq!(per_control["ok"], json!(false));
        assert_eq!(per_control["errorCode"], json!("io-failed"));
        assert_eq!(per_control["verification"], json!("unverified"));
        assert_eq!(per_control["readBackEqual"], json!(false));
        assert_eq!(per_control["deferred"], json!(false));
        for absent in ["selectionSaved", "warning", "silentNoop", "nativePreferenceRestoreOk", "retroRestoreOk"] {
            assert!(!per_control.contains_key(absent),
                "{absent} must be omitted for a foreign read-back too");
        }
        assert!(per_control["message"].as_str().unwrap_or_default().contains("did not set"));
        assert!(per_control.values().all(|value| !value.is_null()), "no null placeholders");
    }

    #[test]
    fn retro_restore_entries_match_electron_internal_shape() {
        let restored = retro_restore_per_control(Some(true)).unwrap();
        assert_eq!(restored["internal"], json!(true));
        assert_eq!(restored["ok"], json!(false));
        assert_eq!(restored["errorCode"], json!("io-failed"));
        assert_eq!(restored["readBackEqual"], json!(false));
        assert_eq!(restored["message"], json!(RETRO_SCALING_RESTORED_MESSAGE));

        let mut failed_restore = scaling_mode_apply_result();
        failed_restore.scaling.ok = false;
        failed_restore.scaling.error_code = Some("io-failed");
        failed_restore.scaling.message = Some("display scaling setter failed".into());
        failed_restore.scaling.selection_saved = false;
        failed_restore.retro_restore_ok = Some(false);
        let per_control = display_scaling_mode_per_control(&failed_restore, 2);
        assert_eq!(per_control["retroRestoreOk"], json!(false));
        assert_eq!(per_control["message"], json!(format!(
            "display scaling setter failed {RETRO_SCALING_RESTORE_FAILED_MESSAGE}"
        )));
        assert_eq!(
            retro_restore_per_control(Some(false)).unwrap()["message"],
            json!(RETRO_SCALING_RESTORE_FAILED_MESSAGE)
        );

        let mut restored_ok = failed_restore;
        restored_ok.retro_restore_ok = Some(true);
        let per_control = display_scaling_mode_per_control(&restored_ok, 2);
        assert_eq!(per_control["retroRestoreOk"], json!(true));
        assert_eq!(per_control["message"], json!("display scaling setter failed"));
        assert!(retro_restore_per_control(None).is_none());
    }

    fn scaling_mode_apply_result() -> super::super::display_scaling_apply::DisplayScalingModeApplyResult {
        use super::super::display_scaling_apply::{DisplayScalingApplyResult, DisplayScalingModeApplyResult};

        DisplayScalingModeApplyResult {
            scaling: DisplayScalingApplyResult {
                ok: true, error_code: None, message: None, read_back: None,
                read_back_equal: true, active_read_back_equal: true,
                preferred_read_back_equal: true, readback_reported: true,
                driver_apply_succeeded: true, setter_succeeded: Some(true),
                requested_set: Some(true),
                deferred: false, rollback_attempted: false, rollback_verified: false,
                state_may_have_changed: false, selection_saved: true, prior_state: None,
            },
            retro_restore_ok: None,
        }
    }

    #[test]
    fn retro_scaling_outcome_preserves_successful_set_silent_noop_parity() {
        use super::super::display_retro_scaling_apply::{
            RetroScalingApplyResult, RetroScalingObservation, RetroScalingMethod,
        };

        let mismatch = RetroScalingApplyResult {
            ok: false,
            error_code: Some("io-failed"),
            message: Some("read-back did not match".into()),
            read_back: Some(RetroScalingObservation {
                enabled: false,
                method: Some(RetroScalingMethod::Integer),
            }),
            read_back_equal: false,
            silent_noop: Some(true),
            rollback_attempted: false,
            rollback_verified: false,
            state_may_have_changed: false,
        };
        let response = retro_scaling_apply_outcome(&mismatch);
        assert_eq!(response["ok"], json!(false));
        assert_eq!(response["readBackEqual"], json!(false));
        assert_eq!(response["silentNoop"], json!(true));
        assert!(response["warning"].as_str().is_some());

        let failed_get = RetroScalingApplyResult {
            read_back: None,
            ..mismatch
        };
        let response = retro_scaling_apply_outcome(&failed_get);
        assert_eq!(response["readBackEqual"], json!(false));
        assert_eq!(response["silentNoop"], json!(true));

        let exact = RetroScalingApplyResult {
            ok: true,
            error_code: None,
            message: None,
            read_back: Some(RetroScalingObservation {
                enabled: true,
                method: Some(RetroScalingMethod::Integer),
            }),
            read_back_equal: true,
            silent_noop: Some(false),
            rollback_attempted: false,
            rollback_verified: false,
            state_may_have_changed: false,
        };
        assert_eq!(retro_scaling_apply_outcome(&exact)["silentNoop"], json!(false));
    }

    #[test]
    fn display_apply_bridge_routes_one_quantization_value() {
        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        let args = encode_json(&json!([4, {
            "deviceKey": device_key,
            "displayKey": display_key,
            "patch": { "quantizationRange": "full" }
        }])).unwrap();
        let response = json!({
            "ok": true,
            "perControl": { "quantizationRange": { "ok": true, "readBackEqual": true } },
            "displayState": { "deviceKey": device_key, "displays": [] },
        });
        let mut calls = 0;
        let routed = route_display_apply("display:apply", &args, true,
            |id, key, display, field| {
                calls += 1;
                assert_eq!(id, 4);
                assert_eq!(key, device_key);
                assert_eq!(display, display_key);
                assert_eq!(field.fields(), vec![NativeDisplayApplyField::QuantizationRange(2)]);
                Ok(Some(response.clone()))
            });
        assert_eq!(calls, 1);
        assert_eq!(routed, Some(Ok(encode_json(&response).unwrap())));
    }

    #[test]
    fn display_apply_bridge_routes_one_wire_format_pair() {
        use super::super::display_wire_format_apply::WireFormatPair;

        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        let args = encode_json(&json!([4, {
            "deviceKey": device_key,
            "displayKey": display_key,
            "patch": { "wireFormat": { "model": "YCbCr444", "depth": 10 } }
        }])).unwrap();
        let response = json!({
            "ok": true,
            "perControl": { "wireFormat": { "ok": true, "readBackEqual": true, "silentNoop": false } },
            "displayState": { "deviceKey": device_key, "displays": [] },
        });
        let mut calls = 0;
        let routed = route_display_apply("display:apply", &args, true,
            |id, key, display, field| {
                calls += 1;
                assert_eq!(id, 4);
                assert_eq!(key, device_key);
                assert_eq!(display, display_key);
                assert_eq!(field.fields(), vec![NativeDisplayApplyField::WireFormat(WireFormatPair {
                    color_model: 3,
                    color_depth: 4,
                })]);
                Ok(Some(response.clone()))
            });
        assert_eq!(calls, 1);
        assert_eq!(routed, Some(Ok(encode_json(&response).unwrap())));
    }

    #[test]
    fn display_apply_bridge_routes_one_global_vrr_mode() {
        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        let args = encode_json(&json!([4, {
            "deviceKey": device_key,
            "displayKey": display_key,
            "patch": { "globalVrrMode": "fullscreen-windowed" }
        }])).unwrap();
        let response = json!({
            "ok": false,
            "perControl": { "globalVrrMode": {
                "ok": false, "errorCode": "io-failed", "readBackEqual": false,
                "silentNoop": true, "writeTransport": "registry"
            } },
            "displayState": { "deviceKey": device_key, "displays": [] },
        });
        let mut calls = 0;
        let routed = route_display_apply("display:apply", &args, true,
            |id, key, display, field| {
                calls += 1;
                assert_eq!(id, 4);
                assert_eq!(key, device_key);
                assert_eq!(display, display_key);
                assert_eq!(field.fields(), vec![NativeDisplayApplyField::GlobalVrrMode("fullscreen-windowed")]);
                Ok(Some(response.clone()))
            });
        assert_eq!(calls, 1);
        assert_eq!(routed, Some(Ok(encode_json(&response).unwrap())));
    }

    #[test]
    fn display_apply_bridge_routes_one_arc_sync_profile() {
        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        let args = encode_json(&json!([4, {
            "deviceKey": device_key,
            "displayKey": display_key,
            "patch": { "vrrMode": "excellent" }
        }])).unwrap();
        let response = json!({
            "ok": true,
            "perControl": { "vrrMode": {
                "ok": true, "readBackEqual": true, "silentNoop": false
            } },
            "displayState": { "deviceKey": device_key, "displays": [] },
        });
        let mut calls = 0;
        let routed = route_display_apply("display:apply", &args, true,
            |id, key, display, field| {
                calls += 1;
                assert_eq!(id, 4);
                assert_eq!(key, device_key);
                assert_eq!(display, display_key);
                assert_eq!(field.fields(), vec![NativeDisplayApplyField::ArcSyncProfile(
                    super::super::display_arc_sync_apply::ArcSyncProfile::Excellent,
                )]);
                Ok(Some(response.clone()))
            });
        assert_eq!(calls, 1);
        assert_eq!(routed, Some(Ok(encode_json(&response).unwrap())));
    }

    #[test]
    fn display_apply_bridge_routes_one_variable_refresh_rate_boolean() {
        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        let args = encode_json(&json!([4, {
            "deviceKey": device_key,
            "displayKey": display_key,
            "patch": { "variableRefreshRate": false }
        }])).unwrap();
        let response = json!({
            "ok": false,
            "perControl": { "variableRefreshRate": {
                "ok": false, "errorCode": "io-failed", "readBackEqual": false,
                "silentNoop": true
            } },
            "displayState": { "deviceKey": device_key, "displays": [] },
        });
        let mut calls = 0;
        let routed = route_display_apply("display:apply", &args, true,
            |id, key, display, field| {
                calls += 1;
                assert_eq!(id, 4);
                assert_eq!(key, device_key);
                assert_eq!(display, display_key);
                assert_eq!(field.fields(), vec![NativeDisplayApplyField::VariableRefreshRate(false)]);
                Ok(Some(response.clone()))
            });
        assert_eq!(calls, 1);
        assert_eq!(routed, Some(Ok(encode_json(&response).unwrap())));
    }

    #[test]
    fn variable_refresh_rate_outcome_matches_electron_setter_boundary_and_boolean_profile() {
        use super::super::display_arc_sync_apply::{ArcSyncApplyResult, ArcSyncProfile};

        let failed_set = ArcSyncApplyResult {
            ok: false,
            error_code: Some("io-failed"),
            message: Some("IGCL ERROR_DEVICE_LOST (0x40000003)".into()),
            read_back: None,
            read_back_equal: false,
            readback_reported: false,
            setter_succeeded: Some(false),
            state_may_have_changed: true,
        };
        let failed = variable_refresh_rate_apply_outcome(&failed_set, true);
        assert_eq!(failed["ok"], json!(false));
        assert_eq!(failed["errorCode"], json!("io-failed"));
        assert!(failed.get("readBackEqual").is_none());
        assert!(failed.get("silentNoop").is_none());

        let mismatch = ArcSyncApplyResult {
            ok: false,
            error_code: Some("io-failed"),
            message: Some("read-back profile off != requested recommended".into()),
            read_back: Some(ArcSyncProfile::Off),
            read_back_equal: false,
            readback_reported: true,
            setter_succeeded: Some(true),
            state_may_have_changed: true,
        };
        let no_op = variable_refresh_rate_apply_outcome(&mismatch, true);
        assert_eq!(no_op["readBackEqual"], json!(false));
        assert_eq!(no_op["silentNoop"], json!(true));
        assert_eq!(no_op["message"], json!("read-back profile 5 != requested 1"));

        let success = ArcSyncApplyResult {
            ok: true,
            error_code: None,
            message: None,
            read_back: Some(ArcSyncProfile::Off),
            read_back_equal: true,
            readback_reported: true,
            setter_succeeded: Some(true),
            state_may_have_changed: true,
        };
        let disabled = variable_refresh_rate_apply_outcome(&success, false);
        assert_eq!(disabled["readBackEqual"], json!(true));
        assert_eq!(disabled["silentNoop"], json!(false));
    }

    #[test]
    fn arc_sync_per_control_matches_electron_setter_and_readback_fields() {
        use super::super::display_arc_sync_apply::ArcSyncApplyResult;

        let failed_set = ArcSyncApplyResult {
            ok: false,
            error_code: Some("io-failed"),
            message: Some("IGCL ERROR_DEVICE_LOST (0x40000003)".into()),
            read_back: None,
            read_back_equal: false,
            readback_reported: false,
            setter_succeeded: Some(false),
            state_may_have_changed: true,
        };
        let failed = arc_sync_apply_outcome(&failed_set);
        assert_eq!(failed["ok"], json!(false));
        assert_eq!(failed["errorCode"], json!("io-failed"));
        assert!(failed.get("readBackEqual").is_none());
        assert!(failed.get("silentNoop").is_none());

        let readback_unavailable = ArcSyncApplyResult {
            ok: false,
            error_code: Some("io-failed"),
            message: Some("set succeeded but profile read-back failed".into()),
            read_back: None,
            read_back_equal: false,
            readback_reported: true,
            setter_succeeded: Some(true),
            state_may_have_changed: true,
        };
        let failed_read = arc_sync_apply_outcome(&readback_unavailable);
        assert_eq!(failed_read["readBackEqual"], json!(false));
        assert_eq!(failed_read["silentNoop"], json!(true));

        let same_profile = ArcSyncApplyResult {
            ok: true,
            error_code: None,
            message: None,
            read_back: Some(super::super::display_arc_sync_apply::ArcSyncProfile::Excellent),
            read_back_equal: true,
            readback_reported: true,
            setter_succeeded: Some(true),
            state_may_have_changed: false,
        };
        let success = arc_sync_apply_outcome(&same_profile);
        assert_eq!(success["readBackEqual"], json!(true));
        assert_eq!(success["silentNoop"], json!(false));
    }

    #[test]
    fn wire_format_outcome_keeps_successful_set_silent_noop_distinct() {
        use super::super::display_wire_format_apply::WireFormatApplyResult;

        let set_mismatch = WireFormatApplyResult {
            ok: false,
            error_code: Some("io-failed"),
            message: Some("set succeeded but depth was unavailable".into()),
            read_back: None,
            read_back_equal: false,
            setter_succeeded: Some(true),
            rollback_attempted: false,
            rollback_verified: false,
            state_may_have_changed: true,
        };
        let outcome = wire_format_apply_outcome(&set_mismatch);
        assert_eq!(outcome["ok"], json!(false));
        assert_eq!(outcome["readBackEqual"], json!(false));
        assert_eq!(outcome["silentNoop"], json!(true));

        let setter_failure = WireFormatApplyResult {
            setter_succeeded: Some(false),
            ..set_mismatch
        };
        let outcome = wire_format_apply_outcome(&setter_failure);
        assert!(outcome.get("silentNoop").is_none());
        assert!(outcome.get("readBackEqual").is_none());
    }

    #[test]
    fn display_apply_unsupported_requests_decline_before_native_io() {
        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        let requests = [
            json!({ "deviceKey": device_key, "displayKey": display_key, "patch": {
                "scalingMethod": { "enabled": true, "method": "integer" }, "scalingMode": "centered"
            }}),
            json!({ "deviceKey": device_key, "displayKey": display_key, "patch": {
                "scalingMethod": { "enabled": true, "method": "unknown" }
            }}),
            json!({ "deviceKey": "pnp:adapter-alias", "displayKey": display_key, "patch": {
                "scalingMethod": { "enabled": true, "method": "integer" }
            }}),
            json!({ "deviceKey": device_key, "displayKey": "pci:other|display|encoder-a|edid|abcd1234", "patch": {
                "scalingMethod": { "enabled": true, "method": "integer" }
            }}),
            json!({ "deviceKey": device_key, "displayKey": display_key, "patch": {
                "quantizationRange": "unknown"
            }}),
            json!({ "deviceKey": device_key, "displayKey": display_key, "patch": {
                "wireFormat": { "model": "RGB", "depth": 8.5 }
            }}),
            json!({ "deviceKey": device_key, "displayKey": display_key, "patch": {
                "wireFormat": { "model": "RGB", "depth": 8, "extra": true }
            }}),
            json!({ "deviceKey": device_key, "displayKey": display_key, "patch": {
                "globalVrrMode": "unknown"
            }}),
            json!({ "deviceKey": device_key, "displayKey": display_key, "patch": {
                "vrrMode": "unknown"
            }}),
            json!({ "deviceKey": device_key, "displayKey": display_key, "patch": {
                "variableRefreshRate": "disabled"
            }}),
            // A pairless Custom request stays broker-owned. The Custom pair
            // moved to display_apply_bridge_routes_custom_scaling_pairs_natively
            // when P4 began serving it; the ordinary raw/alias shapes moved when
            // P2 began serving them.
            json!({ "deviceKey": device_key, "displayKey": display_key, "patch": {
                "scalingMode": "custom"
            }}),
            json!({ "deviceKey": device_key, "displayKey": display_key, "patch": {
                "scalingMode": "centered", "scalingMethod": { "enabled": true, "method": "integer" }
            }}),
        ];
        for request in requests {
            let args = encode_json(&json!([4, request])).unwrap();
            let mut called = false;
            assert!(route_display_apply("display:apply", &args, true,
                |_, _, _, _| {
                    called = true;
                    Ok(Some(json!({"unexpected": true})))
                }).is_none());
            assert!(!called, "unsupported patches must delegate before native IO");
        }
    }

    #[test]
    fn display_apply_pre_mutation_decline_delegates_but_native_errors_stay_closed() {
        let key = "pci:0x00008086:0x0000e20b@3:0.0";
        let args = encode_json(&json!([4, {
            "deviceKey": key,
            "displayKey": format!("{key}|display|encoder-a|edid|abcd1234"),
            "patch": { "scalingMethod": { "enabled": false, "method": "integer" } }
        }])).unwrap();
        assert!(route_display_apply("display:apply", &args, true, |_, _, _, _| Ok(None)).is_none());
        assert_eq!(route_display_apply("display:apply", &args, true, |_, _, _, _| {
            Err("post-set full Display read failed".into())
        }), Some(Err("post-set full Display read failed".into())));
    }

    #[test]
    fn display_apply_bridge_composes_multi_control_requests_in_electron_order() {
        use super::super::display_color_apply::DisplayColorPatch;
        use super::super::display_scaling_apply::DisplayScalingPatch;
        use super::super::display_wire_format_apply::WireFormatPair;

        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        // The floating "Apply all" merge (graphics.ts:2343-2347) folds every
        // dirty control into ONE patch, in key order rather than execution
        // order. P4C's single-key gate declines this shape outright.
        let args = encode_json(&json!([4, {
            "deviceKey": device_key,
            "displayKey": display_key,
            "patch": {
                "quantizationRange": "full",
                "hue": 12,
                "scalingMode": "centered",
                "wireFormat": { "model": "RGB", "depth": 8 },
            },
        }])).unwrap();
        let response = json!({
            "ok": true,
            "perControl": { "quantizationRange": { "ok": true } },
            "displayState": { "deviceKey": device_key, "displays": [] },
        });
        let mut calls = 0;
        let routed = route_display_apply("display:apply", &args, true, |id, key, display, plan| {
            calls += 1;
            assert_eq!((id, key, display), (4, device_key, display_key.as_str()));
            assert_eq!(plan.fields(), vec![
                NativeDisplayApplyField::QuantizationRange(2),
                NativeDisplayApplyField::WireFormat(WireFormatPair {
                    color_model: 0,
                    color_depth: 2,
                }),
                NativeDisplayApplyField::ScalingMode(DisplayScalingPatch {
                    scaling_type: 2,
                    custom: None,
                    has_method_alias: false,
                    retro_disable: None,
                }),
                NativeDisplayApplyField::Color(DisplayColorPatch {
                    hue: Some(12.0),
                    ..DisplayColorPatch::default()
                }),
            ], "one keyed step per control, in Electron's execution order");
            assert_eq!(
                plan.control_keys(),
                vec!["quantizationRange", "wireFormat", "scalingMode", "hue"],
            );
            Ok(Some(response.clone()))
        });
        assert_eq!(calls, 1, "one Apply-all reaches the guarded transaction once");
        assert_eq!(routed, Some(Ok(encode_json(&response).unwrap())));
    }

    #[test]
    fn display_apply_plan_answers_every_requested_key_from_one_final_read() {
        let patch = json!({
            "quantizationRange": "full",
            "wireFormat": { "model": "YCbCr444", "depth": 10 },
            "scalingMode": "stretched",
            "displayScalingMethod": "stretched",
            "hue": 12,
            "saturation": 1.2,
            "brightness": -8,
            "contrast": 0.9,
            "variableRefreshRate": true,
            "globalVrrMode": "fullscreen",
            "replaceExistingColorSettings": true,
        });
        let plan = display_apply_plan(patch.as_object().unwrap()).expect("every key is owned");
        let mut invoked = Vec::new();
        let run = run_display_plan(&plan, |field| {
            invoked.push(field.control_keys());
            DisplayStepOutcome::Applied {
                ok: true,
                per_control: field.control_keys().into_iter()
                    .map(|key| (key.to_owned(), json!({ "ok": true })))
                    .collect(),
            }
        }).expect("no control declined before writing");
        assert_eq!(
            invoked.concat(),
            vec![
                "quantizationRange", "wireFormat", "scalingMode", "displayScalingMethod",
                "hue", "saturation", "brightness", "contrast",
                "variableRefreshRate", "globalVrrMode",
            ],
            "Electron's execution order, one keyed step per control",
        );
        // Exactly one fresh read answers the whole plan.
        let mut reads = 0;
        let envelope = display_apply_envelope(run, || {
            reads += 1;
            Ok(Some(json!({ "deviceKey": "pci:x", "displays": [] })))
        }).expect("a fresh state exists");
        assert_eq!(reads, 1, "one final Display read for the whole plan");
        assert_eq!(envelope["ok"], json!(true));
        assert_eq!(envelope["displayState"], json!({ "deviceKey": "pci:x", "displays": [] }));
        let per_control = envelope["perControl"].as_object().unwrap();
        assert_eq!(
            per_control.keys().map(String::as_str).collect::<Vec<_>>(),
            vec![
                "quantizationRange", "wireFormat", "scalingMode", "displayScalingMethod",
                "hue", "saturation", "brightness", "contrast",
                "variableRefreshRate", "globalVrrMode",
            ],
            "one perControl entry per requested control key",
        );
        assert!(!per_control.contains_key(DISPLAY_COLOR_FLAG),
            "the acknowledgement flag is not a control");
        assert!(per_control.values().all(|value| !value.is_null()), "no null placeholders");
    }

    #[test]
    fn display_apply_plan_records_a_control_failure_and_never_rolls_a_sibling_back() {
        let plan = display_apply_plan(
            json!({ "quantizationRange": "full", "hue": 12, "globalVrrMode": "fullscreen" })
                .as_object().unwrap()
        ).expect("every control is owned");
        let mut invoked = Vec::new();
        let run = run_display_plan(&plan, |field| {
            let key = field.control_keys()[0];
            invoked.push(key);
            match field {
                NativeDisplayApplyField::Color(_) => DisplayStepOutcome::Applied {
                    ok: false,
                    per_control: per_control_single("hue", json!({
                        "ok": false,
                        "errorCode": "io-failed",
                        "message": "The driver rejected the display color settings.",
                    })),
                },
                _ => DisplayStepOutcome::Applied {
                    ok: true,
                    per_control: per_control_single(key, json!({ "ok": true, "readBackEqual": true })),
                },
            }
        }).expect("every control was attempted");
        assert_eq!(invoked, vec!["quantizationRange", "hue", "globalVrrMode"],
            "a failed control neither aborts the remaining controls nor re-runs a sibling");
        assert!(!run.ok, "one failed control fails the whole apply");
        assert_eq!(run.per_control["quantizationRange"]["ok"], json!(true),
            "an accepted sibling keeps its own verdict");
        assert_eq!(run.per_control["hue"]["ok"], json!(false));
        assert_eq!(run.per_control["globalVrrMode"]["ok"], json!(true),
            "the control after the failed one still runs");
        assert_eq!(run.per_control.len(), 3, "exactly one entry per requested key");
    }

    #[test]
    fn display_apply_bridge_declines_any_unowned_control_before_any_write() {
        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        let declined = [
            // An unknown control beside an owned one.
            json!({ "quantizationRange": "full", "superResolution": true }),
            // `scalingCustom` without `scalingMode: 'custom'`.
            json!({ "scalingMode": "centered", "scalingCustom": { "x": 80, "y": 70 } }),
            // A pairless Custom request beside another control.
            json!({ "scalingMode": "custom", "quantizationRange": "full" }),
            // A standalone enable without the raw identity entry cannot be
            // composed with another control.
            json!({ "scalingMethod": { "enabled": true, "method": "integer" }, "quantizationRange": "full" }),
            // The acknowledgement flag is not a control of its own.
            json!({ "replaceExistingColorSettings": true, "quantizationRange": "full" }),
            // A mistyped owned value is Electron's own validation path.
            json!({ "quantizationRange": "full", "brightness": "8" }),
            // The legacy Arc Sync profile is not part of the composed order.
            json!({ "vrrMode": "off", "quantizationRange": "full" }),
        ];
        for patch in declined {
            let args = encode_json(&json!([4, {
                "deviceKey": device_key,
                "displayKey": display_key,
                "patch": patch,
            }])).unwrap();
            let mut calls = 0;
            assert!(route_display_apply("display:apply", &args, true, |_, _, _, _| {
                calls += 1;
                Ok(Some(json!({ "unexpected": true })))
            }).is_none(), "the whole request must decline, never a partial apply: {patch}");
            assert_eq!(calls, 0, "no native write for an unowned control: {patch}");
        }
        // Control row: the same owned controls without the unowned key route.
        let args = encode_json(&json!([4, {
            "deviceKey": device_key,
            "displayKey": display_key,
            "patch": { "quantizationRange": "full", "brightness": -8 },
        }])).unwrap();
        let mut calls = 0;
        let routed = route_display_apply("display:apply", &args, true, |_, _, _, plan| {
            calls += 1;
            assert_eq!(plan.control_keys(), vec!["quantizationRange", "brightness"]);
            Ok(Some(json!({ "ok": true })))
        });
        assert_eq!(calls, 1, "the owned pair must route natively");
        assert!(routed.is_some());
    }

    const COMPOSED_DEVICE_KEY: &str = "pci:0x00008086:0x0000e20b@3:0.0";
    const COMPOSED_DISPLAY_KEY: &str =
        "pci:0x00008086:0x0000e20b@3:0.0|display|encoder-a|edid|abcd1234";

    /// Shared driver model for the composed Retro tests: the adapter-level
    /// tuple plus every Retro SET the request actually attempted, in order.
    struct RetroDriver {
        enabled: bool,
        method: Option<super::super::display_retro_scaling_apply::RetroScalingMethod>,
        writes: Vec<super::super::display_retro_scaling_apply::RetroScalingWrite>,
        /// The Scaling Mode transaction's SECOND coupled Retro call (the
        /// restore) reports failure after moving the driver, so the tuple is
        /// left unknown - exactly the state a blind write must not touch.
        fail_restore_after_mutation: bool,
        coupled_calls: usize,
    }

    impl RetroDriver {
        fn enabled(method: super::super::display_retro_scaling_apply::RetroScalingMethod) -> Self {
            Self {
                enabled: true,
                method: Some(method),
                writes: Vec::new(),
                fail_restore_after_mutation: false,
                coupled_calls: 0,
            }
        }

        /// What the driver reports: a disabled surface normalizes the method.
        fn observation(&self) -> super::super::display_retro_scaling_apply::RetroScalingObservation {
            super::super::display_retro_scaling_apply::RetroScalingObservation {
                enabled: self.enabled,
                method: if self.enabled { self.method } else { None },
            }
        }

        fn disable_sets(&self) -> usize { self.writes.iter().filter(|write| !write.enabled).count() }
    }

    /// The Scaling Mode transaction's backend, bound to the shared Retro model
    /// so the coupled disable and its restore are visible in one write log.
    struct ComposedScalingBackend {
        retro: std::rc::Rc<std::cell::RefCell<RetroDriver>>,
        current: super::super::display_scaling_apply::DisplayScalingObservation,
        /// The ordinary scaling SET fails and leaves the prior tuple in place,
        /// so the transaction reports the failure without a scaling rollback.
        fail_scaling_set: bool,
    }

    impl super::super::display_scaling_apply::DisplayScalingApplyBackend for ComposedScalingBackend {
        fn active_outputs(
            &mut self, device_key: &str,
        ) -> Result<Vec<super::super::display_scaling_apply::DisplayScalingOutputIdentity>, String> {
            Ok(vec![super::super::display_scaling_apply::DisplayScalingOutputIdentity {
                device_key: device_key.to_owned(),
                display_key: COMPOSED_DISPLAY_KEY.to_owned(),
                active: true,
                identity_verified: true,
            }])
        }

        fn read_scaling(
            &mut self, _: &str, _: &str,
        ) -> Result<super::super::display_scaling_apply::DisplayScalingObservation, String> {
            Ok(self.current.clone())
        }

        fn set_scaling_if_current(
            &mut self, _: &str, _: &str,
            _: &super::super::display_scaling_apply::DisplayScalingObservation,
            requested: &super::super::display_scaling_apply::DisplayScalingWrite,
        ) -> super::super::display_scaling_apply::DisplayScalingWriteOutcome {
            use super::super::display_scaling_apply::DisplayScalingWriteOutcome;
            if self.fail_scaling_set {
                return DisplayScalingWriteOutcome::Attempted {
                    setter_succeeded: false,
                    result: Err("simulated ordinary scaling setter failure".into()),
                    error_code: Some("io-failed"),
                };
            }
            let (custom_x, custom_y) = requested.custom
                .map(|(x, y)| (x, y))
                .unwrap_or((self.current.custom_x, self.current.custom_y));
            self.current = super::super::display_scaling_apply::DisplayScalingObservation {
                version: self.current.version,
                enabled: requested.enabled,
                scaling_type: requested.scaling_type,
                custom_x,
                custom_y,
                preferred_scaling_type: self.current.preferred_scaling_type,
            };
            DisplayScalingWriteOutcome::Attempted {
                setter_succeeded: true, result: Ok(()), error_code: None,
            }
        }

        fn read_retro_scaling(
            &mut self, _: &str, _: &str,
        ) -> Result<Option<super::super::display_retro_scaling_apply::RetroScalingObservation>, String> {
            Ok(Some(self.retro.borrow().observation()))
        }

        fn set_retro_scaling_if_current(
            &mut self, _: &str, _: &str,
            expected_current: super::super::display_retro_scaling_apply::RetroScalingObservation,
            requested: super::super::display_retro_scaling_apply::RetroScalingWrite,
        ) -> super::super::display_scaling_apply::DisplayScalingWriteOutcome {
            use super::super::display_scaling_apply::DisplayScalingWriteOutcome;
            let mut driver = self.retro.borrow_mut();
            if !driver.observation().same_effective_state(expected_current) {
                return DisplayScalingWriteOutcome::NotAttempted(
                    "fixture conditional write refused".into());
            }
            driver.coupled_calls += 1;
            let restoring = driver.coupled_calls == 2;
            driver.writes.push(requested);
            driver.enabled = requested.enabled;
            driver.method = if requested.enabled { Some(requested.method) } else { None };
            if restoring && driver.fail_restore_after_mutation {
                // The restore SET moved the driver but reported failure: the
                // caller must treat the tuple as unverified.
                return DisplayScalingWriteOutcome::Attempted {
                    setter_succeeded: false,
                    result: Err("simulated Retro restore failure after mutation".into()),
                    error_code: Some("io-failed"),
                };
            }
            DisplayScalingWriteOutcome::Attempted {
                setter_succeeded: true, result: Ok(()), error_code: None,
            }
        }
    }

    struct ComposedSelectionStore;

    impl super::super::display_scaling_apply::DisplayScalingSelectionStore for ComposedSelectionStore {
        fn read_selection(
            &mut self, _: &str,
        ) -> Result<Option<super::super::display_scaling_state::ScalingSelection>, String> {
            Ok(None)
        }
        fn save_selection(
            &mut self, _: &str,
            _: &super::super::display_scaling_state::SelectionUpdate,
        ) -> Result<(), String> {
            Ok(())
        }
    }

    /// The standalone Retro transaction, bound to the same shared model, so a
    /// plan that (wrongly) executes the later step is visible as a write.
    struct ComposedRetroBackend {
        retro: std::rc::Rc<std::cell::RefCell<RetroDriver>>,
    }

    impl super::super::display_retro_scaling_apply::RetroScalingApplyBackend for ComposedRetroBackend {
        fn assert_device_target(
            &mut self, device_id: u64, expected_device_key: &str, physical_target: &Value,
        ) -> Result<(), String> {
            if device_id != 4 || expected_device_key != COMPOSED_DEVICE_KEY || !physical_target.is_object() {
                return Err("fixture identity mismatch".into());
            }
            Ok(())
        }

        fn active_outputs(
            &mut self, expected_device_key: &str,
        ) -> Result<Vec<super::super::display_apply::DisplayOutputIdentity>, String> {
            if expected_device_key != COMPOSED_DEVICE_KEY { return Ok(Vec::new()); }
            Ok(vec![super::super::display_apply::DisplayOutputIdentity {
                display_key: COMPOSED_DISPLAY_KEY.to_owned(),
                active: true,
                identity_verified: true,
            }])
        }

        fn supported_methods(&mut self, _: &str, _: &str) -> Result<Option<u32>, String> {
            Ok(Some(0b11))
        }

        fn read_mode(
            &mut self, _: &str, _: &str,
        ) -> Result<super::super::display_retro_scaling_apply::RetroScalingObservation, String> {
            Ok(self.retro.borrow().observation())
        }

        fn set_if_current(
            &mut self, _: &str, _: &str,
            expected_current: super::super::display_retro_scaling_apply::RetroScalingObservation,
            requested: super::super::display_retro_scaling_apply::RetroScalingWrite,
        ) -> Result<(), String> {
            let mut driver = self.retro.borrow_mut();
            if !driver.observation().same_effective_state(expected_current) {
                return Err("fixture conditional write refused".into());
            }
            driver.writes.push(requested);
            driver.enabled = requested.enabled;
            driver.method = if requested.enabled { Some(requested.method) } else { None };
            Ok(())
        }
    }

    /// Drive the real Scaling Mode transaction for a composed "leave Retro and
    /// change scaling" request whose ordinary scaling write fails, and return
    /// the applied result.
    fn composed_failing_scaling(
        guard: &super::super::display_lock::DisplayLockGuard,
        backend: &mut ComposedScalingBackend,
    ) -> super::super::display_scaling_apply::DisplayScalingModeApplyResult {
        let target = super::super::display_scaling_apply::DisplayScalingTarget {
            device_key: COMPOSED_DEVICE_KEY.to_owned(),
            display_key: COMPOSED_DISPLAY_KEY.to_owned(),
        };
        let write = super::super::display_scaling_apply::DisplayScalingWrite {
            enabled: true,
            scaling_type: 2,
            custom: None,
            hardware_mode_set: false,
        };
        let mut store = ComposedSelectionStore;
        match super::super::display_scaling_apply::apply_display_scaling_mode_with_store(
            guard, backend, &mut store, "p5b-state", &target, &write,
            Some(super::super::display_retro_scaling_apply::RetroScalingMethod::Integer),
        ) {
            super::super::display_scaling_apply::DisplayScalingModeApplyOutcome::Applied(applied) => applied,
            super::super::display_scaling_apply::DisplayScalingModeApplyOutcome::Declined =>
                panic!("the coupled transaction must not decline on a verified Retro surface"),
        }
    }

    /// The composed "Apply all" patch used by the Retro-restore tests: a
    /// quantization change, an ordinary scaling selection with its alias, and
    /// the Retro disable companion.
    fn composed_leave_retro_plan() -> NativeDisplayApplyPlan {
        display_apply_plan(json!({
            "quantizationRange": "full",
            "scalingMode": "centered",
            "displayScalingMethod": "centered",
            "scalingMethod": { "enabled": false, "method": "integer" },
        }).as_object().unwrap()).expect("the composed patch is owned")
    }

    #[test]
    fn composed_scaling_failure_keeps_its_own_retro_restoration() {
        use super::super::display_retro_scaling_apply::{
            RetroScalingMethod, RetroScalingWrite,
        };
        use super::super::display_scaling_apply::DisplayScalingPatch;

        let guard = super::super::display_lock::acquire().expect("the Display lock is available to tests");
        let driver = std::rc::Rc::new(std::cell::RefCell::new(RetroDriver::enabled(RetroScalingMethod::Integer)));
        let mut backend = ComposedScalingBackend {
            retro: std::rc::Rc::clone(&driver),
            current: super::super::display_scaling_apply::DisplayScalingObservation {
                version: 1, enabled: true, scaling_type: 2, custom_x: 0, custom_y: 0,
                preferred_scaling_type: Some(2),
            },
            fail_scaling_set: true,
        };
        // The real transaction: coupled disable, ordinary scaling failure, then
        // the verified restore of the previously enabled Retro state.
        let applied = composed_failing_scaling(&guard, &mut backend);
        assert_eq!(applied.retro_restore_ok, Some(true),
            "the coupled restore must verify before this test means anything");
        assert!(driver.borrow().enabled, "the restore put the prior state back");

        let plan = composed_leave_retro_plan();
        let patch = DisplayScalingPatch {
            scaling_type: 2, custom: None, has_method_alias: true,
            retro_disable: Some(RetroScalingMethod::Integer),
        };
        let mut retro_backend = ComposedRetroBackend { retro: std::rc::Rc::clone(&driver) };
        let mut invoked = Vec::new();
        let run = run_display_plan(&plan, |field| match field {
            NativeDisplayApplyField::QuantizationRange(_) => DisplayStepOutcome::Applied {
                ok: true,
                per_control: per_control_single("quantizationRange", json!({ "ok": true })),
            },
            NativeDisplayApplyField::ScalingMode(_) => DisplayStepOutcome::AppliedWithRetroRestore {
                ok: applied.scaling.ok,
                per_control: display_scaling_step_per_control(&applied, &patch),
                restored: true,
            },
            NativeDisplayApplyField::RetroScaling(requested) => {
                // If the plan executes the standalone step it is the REAL
                // transaction, and it would disable the enabled surface.
                invoked.push("scalingMethod");
                let proof = json!({ "bdf": "0000:03:00.0" });
                let target = super::super::display_apply::DisplayApplyTarget {
                    device_id: 4,
                    device_key: COMPOSED_DEVICE_KEY,
                    physical_target: &proof,
                    display_key: COMPOSED_DISPLAY_KEY,
                };
                let retro = super::super::display_retro_scaling_apply::apply_retro_scaling(
                    &guard, &mut retro_backend, &target, *requested,
                );
                DisplayStepOutcome::Applied {
                    ok: retro.ok,
                    per_control: per_control_single(
                        "scalingMethod", retro_scaling_apply_outcome(&retro)),
                }
            }
            other => panic!("unexpected plan step: {other:?}"),
        }).expect("a request that already wrote must stay native-owned");

        let writes = driver.borrow().writes.clone();
        assert_eq!(driver.borrow().disable_sets(), 1,
            "exactly ONE Retro disable SET in the whole request: {writes:?}");
        assert_eq!(writes, vec![
            RetroScalingWrite { enabled: false, method: RetroScalingMethod::Integer },
            RetroScalingWrite { enabled: true, method: RetroScalingMethod::Integer },
        ], "the only Retro writes are the coupled disable and its restore");
        assert!(driver.borrow().enabled,
            "a failed Apply-all leaves Retro enabled, exactly as it was before the request");
        assert!(invoked.is_empty(),
            "a verified coupled restore owns scalingMethod: the standalone Retro step must be suppressed");
        assert!(!run.ok, "the failed scaling control still fails the apply");
        assert_eq!(run.per_control["quantizationRange"]["ok"], json!(true));
        // The ordinary entry is nested under its control key and the IGS alias
        // mirrors it; the coupled Retro record is the fourth and last entry.
        assert_eq!(run.per_control.len(), 4, "one entry per requested control key");
        assert_eq!(run.per_control["scalingMode"]["ok"], json!(false));
        assert_eq!(run.per_control["displayScalingMethod"]["ok"], json!(false));
        assert_eq!(run.per_control["displayScalingMethod"]["internal"], json!(true));
        assert_eq!(run.per_control["scalingMethod"], json!({
            "ok": false,
            "errorCode": "io-failed",
            "message": RETRO_SCALING_RESTORED_MESSAGE,
            "readBackEqual": false,
            "internal": true,
        }), "the coupled record states what actually happened: disabled, then restored");
    }

    #[test]
    fn composed_unverified_retro_restore_never_writes_a_blind_disable() {
        use super::super::display_retro_scaling_apply::{RetroScalingMethod, RetroScalingWrite};
        use super::super::display_scaling_apply::DisplayScalingPatch;

        let guard = super::super::display_lock::acquire().expect("the Display lock is available to tests");
        let driver = std::rc::Rc::new(std::cell::RefCell::new(RetroDriver::enabled(RetroScalingMethod::Integer)));
        driver.borrow_mut().fail_restore_after_mutation = true;
        let mut backend = ComposedScalingBackend {
            retro: std::rc::Rc::clone(&driver),
            current: super::super::display_scaling_apply::DisplayScalingObservation {
                version: 1, enabled: true, scaling_type: 2, custom_x: 0, custom_y: 0,
                preferred_scaling_type: Some(2),
            },
            fail_scaling_set: true,
        };
        let applied = composed_failing_scaling(&guard, &mut backend);
        assert_eq!(applied.retro_restore_ok, Some(false),
            "an unverified restore is reported as such, never as success");

        let plan = composed_leave_retro_plan();
        let patch = DisplayScalingPatch {
            scaling_type: 2, custom: None, has_method_alias: true,
            retro_disable: Some(RetroScalingMethod::Integer),
        };
        let mut retro_backend = ComposedRetroBackend { retro: std::rc::Rc::clone(&driver) };
        let mut invoked = Vec::new();
        let run = run_display_plan(&plan, |field| match field {
            NativeDisplayApplyField::QuantizationRange(_) => DisplayStepOutcome::Applied {
                ok: true,
                per_control: per_control_single("quantizationRange", json!({ "ok": true })),
            },
            NativeDisplayApplyField::ScalingMode(_) => DisplayStepOutcome::AppliedWithRetroRestore {
                ok: applied.scaling.ok,
                per_control: display_scaling_step_per_control(&applied, &patch),
                restored: false,
            },
            NativeDisplayApplyField::RetroScaling(requested) => {
                invoked.push("scalingMethod");
                let proof = json!({ "bdf": "0000:03:00.0" });
                let target = super::super::display_apply::DisplayApplyTarget {
                    device_id: 4,
                    device_key: COMPOSED_DEVICE_KEY,
                    physical_target: &proof,
                    display_key: COMPOSED_DISPLAY_KEY,
                };
                let retro = super::super::display_retro_scaling_apply::apply_retro_scaling(
                    &guard, &mut retro_backend, &target, *requested,
                );
                DisplayStepOutcome::Applied {
                    ok: retro.ok,
                    per_control: per_control_single(
                        "scalingMethod", retro_scaling_apply_outcome(&retro)),
                }
            }
            other => panic!("unexpected plan step: {other:?}"),
        }).expect("a request that already wrote must stay native-owned");

        assert_eq!(driver.borrow().disable_sets(), 1,
            "the coupled disable is the only disable SET the request issued");
        assert_eq!(driver.borrow().writes, vec![
            RetroScalingWrite { enabled: false, method: RetroScalingMethod::Integer },
            RetroScalingWrite { enabled: true, method: RetroScalingMethod::Integer },
        ], "no write follows the failed restore: {:?}", driver.borrow().writes);
        assert!(invoked.is_empty(),
            "an unverified restore means an unknown driver tuple: no blind standalone disable");
        assert!(!run.ok);
        assert_eq!(run.per_control["scalingMethod"]["ok"], json!(false));
        assert_eq!(run.per_control["scalingMethod"]["internal"], json!(true));
        assert_eq!(run.per_control["scalingMethod"]["message"],
            json!(RETRO_SCALING_UNVERIFIED_MESSAGE),
            "the entry reports the unverified Retro state, not a restoration");
        assert!(run.per_control["scalingMethod"]["message"].as_str().unwrap()
            .contains("unverified"));
    }

    /// P5B review finding: the Retro-restore tests above build
    /// `AppliedWithRetroRestore` themselves, so they would keep passing if the
    /// real Scaling Mode arm stopped emitting it. This drives the production
    /// verdict gate (`scaling_mode_step_outcome`, the only code that chooses the
    /// outcome) with the IGS method alias present, for both session shapes.
    ///
    /// Red-ability: if the gate returned `Applied` for the composed session, the
    /// plan would never mark Retro as owned, the standalone `RetroScaling` step
    /// would run, and `standalone_retro_steps` / `disable_sets()` would report a
    /// second disable. If it returned `AppliedWithRetroRestore` for the
    /// single-control session, the `Applied` match below would fail.
    #[test]
    fn scaling_mode_step_gate_owns_the_coupled_retro_verdict_only_when_composed() {
        use super::super::display_retro_scaling_apply::{RetroScalingMethod, RetroScalingWrite};
        use super::super::display_scaling_apply::{DisplayScalingModeApplyResult, DisplayScalingPatch};

        let guard = super::super::display_lock::acquire().expect("the Display lock is available to tests");
        let plan = composed_leave_retro_plan();
        let patch = DisplayScalingPatch {
            scaling_type: 2, custom: None, has_method_alias: true,
            retro_disable: Some(RetroScalingMethod::Integer),
        };
        let proof = json!({ "bdf": "0000:03:00.0" });
        let target = super::super::display_apply::DisplayApplyTarget {
            device_id: 4,
            device_key: COMPOSED_DEVICE_KEY,
            physical_target: &proof,
            display_key: COMPOSED_DISPLAY_KEY,
        };

        // 1. Composed session, verified restore: the gate must hand the plan the
        // coupled verdict so the standalone Retro step is suppressed.
        let driver = std::rc::Rc::new(std::cell::RefCell::new(RetroDriver::enabled(RetroScalingMethod::Integer)));
        let mut backend = ComposedScalingBackend {
            retro: std::rc::Rc::clone(&driver),
            current: super::super::display_scaling_apply::DisplayScalingObservation {
                version: 1, enabled: true, scaling_type: 2, custom_x: 0, custom_y: 0,
                preferred_scaling_type: Some(2),
            },
            fail_scaling_set: true,
        };
        let applied = composed_failing_scaling(&guard, &mut backend);
        assert_eq!(applied.retro_restore_ok, Some(true),
            "the fixture must produce a verified coupled restore before this test means anything");

        let mut retro_backend = ComposedRetroBackend { retro: std::rc::Rc::clone(&driver) };
        let mut standalone_retro_steps = 0;
        let run = run_display_plan(&plan, |field| match field {
            NativeDisplayApplyField::QuantizationRange(_) => DisplayStepOutcome::Applied {
                ok: true,
                per_control: per_control_single("quantizationRange", json!({ "ok": true })),
            },
            NativeDisplayApplyField::ScalingMode(_) => {
                let outcome = scaling_mode_step_outcome(
                    &applied, display_scaling_step_per_control(&applied, &patch), false);
                match &outcome {
                    DisplayStepOutcome::AppliedWithRetroRestore { restored: true, .. } => {}
                    other => panic!(
                        "a composed Scaling Mode step with a verified restore must hand the plan \
                         the coupled verdict: {other:?}"),
                }
                outcome
            }
            NativeDisplayApplyField::RetroScaling(requested) => {
                standalone_retro_steps += 1;
                let retro = super::super::display_retro_scaling_apply::apply_retro_scaling(
                    &guard, &mut retro_backend, &target, *requested,
                );
                DisplayStepOutcome::Applied {
                    ok: retro.ok,
                    per_control: per_control_single(
                        "scalingMethod", retro_scaling_apply_outcome(&retro)),
                }
            }
            other => panic!("unexpected plan step: {other:?}"),
        }).expect("a request that already wrote must stay native-owned");

        assert_eq!(standalone_retro_steps, 0,
            "the gate's coupled verdict must suppress the standalone Retro step");
        assert_eq!(driver.borrow().disable_sets(), 1,
            "exactly ONE Retro disable: the coupled exit, never a second standalone one");
        assert_eq!(driver.borrow().writes, vec![
            RetroScalingWrite { enabled: false, method: RetroScalingMethod::Integer },
            RetroScalingWrite { enabled: true, method: RetroScalingMethod::Integer },
        ]);
        assert!(!run.ok, "the failed scaling control still fails the apply");
        assert_eq!(run.per_control.len(), 4, "one entry per requested control key");
        assert_eq!(run.per_control["displayScalingMethod"]["internal"], json!(true),
            "the method alias mirrors the same transaction");
        assert_eq!(run.per_control["scalingMethod"]["message"],
            json!(RETRO_SCALING_RESTORED_MESSAGE));

        // 2. Composed session, unverified restore: the gate must still hand over
        // the verdict (with `restored: false`) so the plan reports an unknown
        // Retro tuple instead of inheriting the coupled "was restored" record.
        let driver = std::rc::Rc::new(std::cell::RefCell::new(RetroDriver::enabled(RetroScalingMethod::Integer)));
        driver.borrow_mut().fail_restore_after_mutation = true;
        let mut backend = ComposedScalingBackend {
            retro: std::rc::Rc::clone(&driver),
            current: super::super::display_scaling_apply::DisplayScalingObservation {
                version: 1, enabled: true, scaling_type: 2, custom_x: 0, custom_y: 0,
                preferred_scaling_type: Some(2),
            },
            fail_scaling_set: true,
        };
        let applied = composed_failing_scaling(&guard, &mut backend);
        assert_eq!(applied.retro_restore_ok, Some(false),
            "the fixture must produce an unverified coupled restore");

        let mut retro_backend = ComposedRetroBackend { retro: std::rc::Rc::clone(&driver) };
        let mut standalone_retro_steps = 0;
        let run = run_display_plan(&plan, |field| match field {
            NativeDisplayApplyField::QuantizationRange(_) => DisplayStepOutcome::Applied {
                ok: true,
                per_control: per_control_single("quantizationRange", json!({ "ok": true })),
            },
            NativeDisplayApplyField::ScalingMode(_) => {
                let outcome = scaling_mode_step_outcome(
                    &applied, display_scaling_step_per_control(&applied, &patch), false);
                match &outcome {
                    DisplayStepOutcome::AppliedWithRetroRestore { restored: false, .. } => {}
                    other => panic!(
                        "an unverified restore must still reach the plan as the coupled verdict: {other:?}"),
                }
                outcome
            }
            NativeDisplayApplyField::RetroScaling(requested) => {
                standalone_retro_steps += 1;
                let retro = super::super::display_retro_scaling_apply::apply_retro_scaling(
                    &guard, &mut retro_backend, &target, *requested,
                );
                DisplayStepOutcome::Applied {
                    ok: retro.ok,
                    per_control: per_control_single(
                        "scalingMethod", retro_scaling_apply_outcome(&retro)),
                }
            }
            other => panic!("unexpected plan step: {other:?}"),
        }).expect("a request that already wrote must stay native-owned");

        assert_eq!(standalone_retro_steps, 0,
            "an unknown Retro tuple must never be written blindly by the standalone step");
        assert_eq!(driver.borrow().disable_sets(), 1);
        assert_eq!(run.per_control["scalingMethod"]["message"],
            json!(RETRO_SCALING_UNVERIFIED_MESSAGE),
            "the entry reports the unverified Retro state, not a restoration");

        // 3. Single-control session: no standalone Retro step exists, so the
        // shipped envelope stays verbatim even when the transaction restored -
        // here the raw transaction record, never the plan's unverified rewrite.
        match scaling_mode_step_outcome(
            &applied, display_scaling_step_per_control(&applied, &patch), true,
        ) {
            DisplayStepOutcome::Applied { ok, per_control } => {
                assert!(!ok);
                assert_eq!(per_control.len(), 3,
                    "scalingMode, its alias and the coupled record - nothing else");
                assert_eq!(per_control["displayScalingMethod"]["internal"], json!(true));
                assert_eq!(per_control["scalingMethod"]["message"],
                    json!(RETRO_SCALING_RESTORE_FAILED_MESSAGE),
                    "the shipped single-control envelope keeps Electron's own record");
            }
            other => panic!(
                "a single-control Scaling Mode request must keep the shipped envelope: {other:?}"),
        }

        // 4. No coupled restore means no Retro ownership: the plan must still
        // run the standalone step, so the gate cannot invent the verdict.
        let uncoupled = DisplayScalingModeApplyResult::failed("io-failed", "no coupled restore");
        assert!(matches!(
            scaling_mode_step_outcome(
                &uncoupled, per_control_single("scalingMode", json!({ "ok": false })), false),
            DisplayStepOutcome::Applied { .. }
        ), "without a coupled restore the gate must not claim scalingMethod");
    }

    #[test]
    fn composed_retro_exit_is_coupled_first_and_the_standalone_step_never_rewrites() {
        use super::super::display_retro_scaling_apply::{
            RetroScalingApplyBackend, RetroScalingMethod, RetroScalingObservation, RetroScalingWrite,
        };
        use super::super::display_scaling_apply::DisplayScalingPatch;

        const DEVICE_KEY: &str = "pci:0x00008086:0x0000e20b@3:0.0";
        const DISPLAY_KEY: &str = "pci:0x00008086:0x0000e20b@3:0.0|display|encoder-a|edid|abcd1234";

        // A composed "Apply all" leaves Retro Scaling: the disable pair is the
        // coupled companion of the Scaling Mode step AND a later standalone step.
        let patch = json!({
            "quantizationRange": "full",
            "scalingMode": "identity",
            "displayScalingMethod": "maintain-display-scaling",
            "scalingMethod": { "enabled": false, "method": "integer" },
        });
        let plan = display_apply_plan(patch.as_object().unwrap()).expect("the composed patch is owned");
        let scaling = DisplayScalingPatch {
            scaling_type: 1,
            custom: None,
            has_method_alias: true,
            retro_disable: Some(RetroScalingMethod::Integer),
        };
        assert_eq!(plan.fields(), vec![
            NativeDisplayApplyField::QuantizationRange(2),
            NativeDisplayApplyField::ScalingMode(scaling),
            NativeDisplayApplyField::RetroScaling(RetroScalingWrite {
                enabled: false,
                method: RetroScalingMethod::Integer,
            }),
        ], "the coupled exit lives inside the Scaling Mode step; the standalone Retro step follows it");

        // Electron's leavingRetro gate (`igcl-backend.js:4666-4669`): the
        // coupled write only when an active scaler actually has to be left.
        assert_eq!(coupled_retro_disable(&scaling, true, false), Some(RetroScalingMethod::Integer));
        assert_eq!(coupled_retro_disable(&scaling, false, false), None,
            "no active Retro scaler means the Scaling Mode step must not couple a write");
        // A request made only of the Scaling Mode group keeps the shipped
        // single-control transaction, which decides inside its own driver read.
        assert_eq!(coupled_retro_disable(&scaling, false, true), Some(RetroScalingMethod::Integer));

        // The standalone step runs against the state the coupled exit leaves
        // behind: Retro already disabled, so it must issue NO second SET.
        struct RetroWrites {
            current: RetroScalingObservation,
            writes: Vec<RetroScalingWrite>,
        }
        impl RetroScalingApplyBackend for RetroWrites {
            fn assert_device_target(
                &mut self, device_id: u64, expected_device_key: &str, physical_target: &Value,
            ) -> Result<(), String> {
                if device_id != 4 || expected_device_key != DEVICE_KEY || !physical_target.is_object() {
                    return Err("fixture identity mismatch".into());
                }
                Ok(())
            }
            fn active_outputs(
                &mut self, expected_device_key: &str,
            ) -> Result<Vec<super::super::display_apply::DisplayOutputIdentity>, String> {
                if expected_device_key != DEVICE_KEY { return Ok(Vec::new()); }
                Ok(vec![super::super::display_apply::DisplayOutputIdentity {
                    display_key: DISPLAY_KEY.to_owned(),
                    active: true,
                    identity_verified: true,
                }])
            }
            fn supported_methods(
                &mut self, _: &str, _: &str,
            ) -> Result<Option<u32>, String> { Ok(Some(0b11)) }
            fn read_mode(
                &mut self, _: &str, _: &str,
            ) -> Result<RetroScalingObservation, String> { Ok(self.current) }
            fn set_if_current(
                &mut self, _: &str, _: &str,
                expected_current: RetroScalingObservation,
                requested: RetroScalingWrite,
            ) -> Result<(), String> {
                if !self.current.same_effective_state(expected_current) {
                    return Err("fixture conditional write refused".into());
                }
                self.writes.push(requested);
                self.current = RetroScalingObservation {
                    enabled: requested.enabled,
                    method: requested.enabled.then_some(requested.method),
                };
                Ok(())
            }
        }

        let mut backend = RetroWrites {
            current: RetroScalingObservation { enabled: true, method: Some(RetroScalingMethod::Integer) },
            writes: Vec::new(),
        };
        // The coupled exit the Scaling Mode transaction performs: one disable SET.
        backend.set_if_current(
            DEVICE_KEY, DISPLAY_KEY, backend.current,
            RetroScalingWrite { enabled: false, method: RetroScalingMethod::Integer },
        ).expect("fixture coupled disable");
        assert_eq!(backend.writes.len(), 1, "the coupled exit is the one Retro write");
        assert!(!backend.current.enabled, "the coupled exit proved Retro disabled");

        let guard = super::super::display_lock::acquire().expect("the Display lock is available to tests");
        let proof = json!({ "bdf": "0000:03:00.0" });
        let target = super::super::display_apply::DisplayApplyTarget {
            device_id: 4,
            device_key: DEVICE_KEY,
            physical_target: &proof,
            display_key: DISPLAY_KEY,
        };
        let applied = super::super::display_retro_scaling_apply::apply_retro_scaling(
            &guard, &mut backend, &target,
            RetroScalingWrite { enabled: false, method: RetroScalingMethod::Integer },
        );
        assert!(applied.ok, "an already-disabled Retro surface is a verified no-op: {applied:?}");
        assert_eq!(applied.read_back, Some(RetroScalingObservation { enabled: false, method: None }));
        assert_eq!(applied.silent_noop, None, "no SET was issued, so there is no silent no-op");
        assert_eq!(backend.writes.len(), 1,
            "the coupled exit already disabled Retro: the standalone step must not write again");

        // (c) The composer success path is unchanged: the Scaling Mode step
        // reports success (no coupled restore), so the standalone step still
        // runs, observes the disabled surface and writes nothing.
        let success = scaling_mode_apply_result();
        let scaling_patch = super::super::display_scaling_apply::DisplayScalingPatch {
            scaling_type: 1, custom: None, has_method_alias: true,
            retro_disable: Some(RetroScalingMethod::Integer),
        };
        let mut invoked = Vec::new();
        let run = run_display_plan(&plan, |field| match field {
            NativeDisplayApplyField::QuantizationRange(_) => DisplayStepOutcome::Applied {
                ok: true,
                per_control: per_control_single("quantizationRange", json!({ "ok": true })),
            },
            NativeDisplayApplyField::ScalingMode(_) => DisplayStepOutcome::Applied {
                ok: true,
                per_control: display_scaling_step_per_control(&success, &scaling_patch),
            },
            NativeDisplayApplyField::RetroScaling(requested) => {
                invoked.push("scalingMethod");
                let applied = super::super::display_retro_scaling_apply::apply_retro_scaling(
                    &guard, &mut backend, &target, *requested,
                );
                DisplayStepOutcome::Applied {
                    ok: applied.ok,
                    per_control: per_control_single(
                        "scalingMethod", retro_scaling_apply_outcome(&applied)),
                }
            }
            other => panic!("unexpected plan step: {other:?}"),
        }).expect("the success path stays native-owned");
        assert_eq!(invoked, vec!["scalingMethod"],
            "a successful Scaling Mode step leaves the standalone Retro step in place");
        assert_eq!(backend.writes.len(), 1,
            "that standalone step observed the disabled surface and wrote nothing");
        assert!(run.ok, "the successful request reports success");
        assert_eq!(run.per_control.len(), 4, "one entry per requested control key");
        assert_eq!(run.per_control["scalingMethod"]["ok"], json!(true));
        assert_eq!(run.per_control["scalingMethod"]["readBackEqual"], json!(true));
        assert_eq!(run.per_control["scalingMethod"]["silentNoop"], json!(false),
            "no SET ran for the standalone step, so no silent no-op is claimed");
    }

    #[test]
    fn display_apply_envelope_never_presents_an_unverified_state() {
        let run = || DisplayPlanRun { ok: true, per_control: Map::new() };
        // A read that fails, or that cannot prove a complete state, is an error:
        // never a payload with a fabricated or stale `displayState`.
        assert_eq!(
            display_apply_envelope(run(), || Err("post-set full Display read failed".into())),
            Err("post-set full Display read failed".to_string()),
        );
        assert_eq!(
            display_apply_envelope(run(), || Ok(None)),
            Err(super::super::display::DISPLAY_READ_UNPROVEN_ERROR.to_string()),
        );
        let mut reads = 0;
        let envelope = display_apply_envelope(run(), || {
            reads += 1;
            Ok(Some(json!({ "deviceKey": "pci:x", "displays": [] })))
        }).expect("a verified state produces the envelope");
        assert_eq!(reads, 1, "exactly one read feeds the envelope");
        assert_eq!(envelope["displayState"], json!({ "deviceKey": "pci:x", "displays": [] }));
        assert!(!envelope["displayState"].is_null(), "displayState is never null on success");
    }

    #[test]
    fn display_apply_plan_delegates_only_before_the_first_applied_control() {
        let plan = display_apply_plan(
            json!({ "quantizationRange": "full", "wireFormat": { "model": "RGB", "depth": 8 } })
                .as_object().unwrap()
        ).expect("both controls are owned");
        // Nothing was written yet: a pre-SET decline returns the whole request
        // to the broker, which re-validates under its own lock.
        let mut calls = 0;
        assert!(run_display_plan(&plan, |_| {
            calls += 1;
            DisplayStepOutcome::Declined
        }).is_none());
        assert_eq!(calls, 1, "the first control's decline ends the plan");

        // The first control applied, so a later decline can never become a
        // broker retry: it is recorded and the request stays native-owned.
        let run = run_display_plan(&plan, |field| match field {
            NativeDisplayApplyField::QuantizationRange(_) => DisplayStepOutcome::Applied {
                ok: true,
                per_control: per_control_single("quantizationRange", json!({ "ok": true })),
            },
            _ => DisplayStepOutcome::Declined,
        }).expect("a request that already wrote stays native-owned");
        assert!(!run.ok);
        assert_eq!(run.per_control["quantizationRange"]["ok"], json!(true));
        assert_eq!(run.per_control["wireFormat"], json!({
            "ok": false,
            "errorCode": "io-failed",
            "message": DISPLAY_CONTROL_NOT_ATTEMPTED_MESSAGE,
        }));
    }

    #[test]
    fn every_shipped_single_control_shape_stays_one_step() {
        let shapes = [
            json!({ "quantizationRange": "full" }),
            json!({ "wireFormat": { "model": "RGB", "depth": 8 } }),
            json!({ "scalingMode": "centered" }),
            json!({ "scalingMode": "stretched", "displayScalingMethod": "stretched" }),
            json!({ "scalingMode": "custom", "scalingCustom": { "x": 80, "y": 70 } }),
            json!({
                "scalingMode": "custom",
                "scalingCustom": { "x": 80, "y": 70 },
                "scalingMethod": { "enabled": false, "method": "integer" },
            }),
            json!({
                "scalingMode": "identity",
                "displayScalingMethod": "maintain-display-scaling",
                "scalingMethod": { "enabled": false, "method": "nearest-neighbour" },
            }),
            json!({
                "scalingMode": "identity",
                "scalingMethod": { "enabled": true, "method": "integer" },
            }),
            json!({ "scalingMethod": { "enabled": true, "method": "integer" } }),
            json!({ "scalingMethod": { "enabled": false, "method": "integer" } }),
            json!({ "hue": 12 }),
            json!({ "hue": 12, "saturation": 1.2, "brightness": -8, "contrast": 0.9 }),
            json!({ "contrast": 0.9, "replaceExistingColorSettings": true }),
            json!({ "variableRefreshRate": false }),
            json!({ "globalVrrMode": "fullscreen" }),
            json!({ "vrrMode": "excellent" }),
            json!({ "arcSyncRange": { "minHz": 60.0, "maxHz": 165.0 } }),
            json!({ "arcSyncRange": Value::Null }),
        ];
        for shape in shapes {
            let plan = display_apply_plan(shape.as_object().unwrap())
                .unwrap_or_else(|| panic!("a shipped single-control shape must route: {shape}"));
            assert_eq!(plan.fields().len(), 1,
                "a shipped single-control shape keeps exactly one transaction: {shape}");
        }
    }

    /// The production preflight composition: one staged row, then the control's
    /// own support gate. Kept in the test module because `display:apply` now
    /// preflights a whole plan against that one row.
    fn staged_display_apply_display<'a>(
        staged: &'a super::super::display::StagedDisplayRead,
        device_key: &str,
        display_key: &str,
        field: &NativeDisplayApplyField,
    ) -> Option<&'a Value> {
        super::staged_display_row(staged, device_key, display_key)
            .filter(|display| super::staged_field_supported(display, field))
    }

    #[test]
    fn staged_display_apply_preflight_declines_before_any_setter_for_incomplete_candidates() {
        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        let quantization = NativeDisplayApplyField::QuantizationRange(2);
        let retro = NativeDisplayApplyField::RetroScaling(
            super::super::display_retro_scaling_apply::RetroScalingWrite {
                enabled: true,
                method: super::super::display_retro_scaling_apply::RetroScalingMethod::Integer,
            },
        );
        let wire = NativeDisplayApplyField::WireFormat(
            super::super::display_wire_format_apply::WireFormatPair {
                color_model: 0,
                color_depth: 2,
            },
        );
        let global_vrr = NativeDisplayApplyField::GlobalVrrMode("fullscreen-windowed");
        let arc_sync = NativeDisplayApplyField::ArcSyncProfile(
            super::super::display_arc_sync_apply::ArcSyncProfile::Excellent,
        );
        let variable_refresh_rate = NativeDisplayApplyField::VariableRefreshRate(false);
        let scaling_mode = NativeDisplayApplyField::ScalingMode(
            super::super::display_scaling_apply::DisplayScalingPatch {
                scaling_type: 4,
                custom: None,
                has_method_alias: false,
                retro_disable: None,
            },
        );
        let custom_scaling_mode = NativeDisplayApplyField::ScalingMode(
            super::super::display_scaling_apply::DisplayScalingPatch {
                scaling_type: 16,
                custom: Some((80, 70)),
                has_method_alias: false,
                retro_disable: None,
            },
        );
        let pairless_custom_scaling_mode = NativeDisplayApplyField::ScalingMode(
            super::super::display_scaling_apply::DisplayScalingPatch {
                scaling_type: 16,
                custom: None,
                has_method_alias: false,
                retro_disable: None,
            },
        );
        let display = json!({
            "displayKey": display_key,
            "identityVerified": true,
            "flags": { "active": true },
            "supportedOptions": {
                "scalingModes": ["identity", "centered", "stretched", "aspect-ratio-centered-max", "custom"],
                "quantizationRanges": ["default", "limited", "full"],
                "scalingMethods": ["integer", "nearest-neighbour"],
                "wireFormats": ["RGB", "YCbCr444"],
                "bpcDepths": [6, 8, 10],
                "globalVrrModes": ["fullscreen", "fullscreen-windowed", "disabled"]
                ,"vrrModes": ["recommended", "excellent", "good", "compatible", "off", "vesa", "custom"]
            },
            "scalingMethod": { "controllable": true },
            "scalingMode": "identity",
            "globalVrrMode": { "controllable": true },
            "vrrMode": { "controllable": true },
            "variableRefreshRate": { "controllable": true },
            "arcSync": { "supported": true, "profile": "recommended" }
        });
        let staged = |display_rows: Vec<Value>, eligible: bool| super::super::display::StagedDisplayRead {
            payload: json!({ "deviceKey": device_key, "displays": display_rows }),
            scaling_invalidations: Vec::new(),
            native_ownership_eligible: eligible,
        };
        let valid = staged(vec![display.clone()], true);
        assert!(staged_display_apply_display(&valid, device_key, &display_key, &quantization).is_some());
        assert!(staged_display_apply_display(&valid, device_key, &display_key, &retro).is_some());
        assert!(staged_display_apply_display(&valid, device_key, &display_key, &wire).is_some());
        assert!(staged_display_apply_display(&valid, device_key, &display_key, &global_vrr).is_some());
        assert!(staged_display_apply_display(&valid, device_key, &display_key, &arc_sync).is_some());
        assert!(staged_display_apply_display(&valid, device_key, &display_key, &variable_refresh_rate).is_some());
        assert!(staged_display_apply_display(&valid, device_key, &display_key, &scaling_mode).is_some());
        assert!(
            staged_display_apply_display(&valid, device_key, &display_key, &custom_scaling_mode).is_some(),
            "P4 serves the Custom pair natively, so the staged preflight must accept it"
        );
        assert!(
            staged_display_apply_display(&valid, device_key, &display_key, &pairless_custom_scaling_mode).is_none(),
            "a pairless Custom request has no agreed pair and stays broker-owned"
        );

        let ineligible = staged(vec![display.clone()], false);
        assert!(staged_display_apply_display(&ineligible, device_key, &display_key, &quantization).is_none());

        let mut pending_invalidation = staged(vec![display.clone()], true);
        pending_invalidation.scaling_invalidations.push(super::super::display::ScalingInvalidation {
            display_key: display_key.clone(),
            expected: super::super::display_scaling_state::ScalingSelection {
                identity_scaling: true,
                native_preferred_scaling_type: Some(8),
                custom_x: None,
                custom_y: None,
            },
            observed_enable: 1,
            observed_scaling_type: 1,
            observed_preferred_type: Some(8),
        });
        assert!(staged_display_apply_display(&pending_invalidation, device_key, &display_key, &quantization).is_none());

        assert!(staged_display_apply_display(&valid, "pci:other", &display_key, &quantization).is_none());
        assert!(staged_display_apply_display(&staged(vec![display.clone(), display.clone()], true), device_key, &display_key, &quantization).is_none());
        let mut inactive = display.clone();
        inactive["flags"]["active"] = json!(false);
        assert!(staged_display_apply_display(&staged(vec![inactive], true), device_key, &display_key, &quantization).is_none());
        let mut unverified = display.clone();
        unverified["identityVerified"] = json!(false);
        assert!(staged_display_apply_display(&staged(vec![unverified], true), device_key, &display_key, &quantization).is_none());
        let unsupported = NativeDisplayApplyField::QuantizationRange(3);
        assert!(staged_display_apply_display(&valid, device_key, &display_key, &unsupported).is_none());
        let unsupported_wire_depth = NativeDisplayApplyField::WireFormat(
            super::super::display_wire_format_apply::WireFormatPair {
                color_model: 0,
                color_depth: 8,
            },
        );
        assert!(staged_display_apply_display(&valid, device_key, &display_key, &unsupported_wire_depth).is_none());
        let unsupported_global_vrr = NativeDisplayApplyField::GlobalVrrMode("disabled");
        let mut no_global_vrr_support = display.clone();
        no_global_vrr_support["globalVrrMode"]["controllable"] = json!(false);
        assert!(staged_display_apply_display(
            &staged(vec![no_global_vrr_support], true),
            device_key,
            &display_key,
            &unsupported_global_vrr,
        ).is_none());
        let mut no_arc_sync_support = display.clone();
        no_arc_sync_support["vrrMode"]["controllable"] = json!(false);
        assert!(staged_display_apply_display(
            &staged(vec![no_arc_sync_support], true),
            device_key,
            &display_key,
            &arc_sync,
        ).is_none());
        let mut no_variable_refresh_control = display.clone();
        no_variable_refresh_control["variableRefreshRate"]["controllable"] = json!(false);
        assert!(staged_display_apply_display(
            &staged(vec![no_variable_refresh_control], true),
            device_key,
            &display_key,
            &variable_refresh_rate,
        ).is_none());
        let mut unknown_arc_sync_profile = display.clone();
        unknown_arc_sync_profile["arcSync"]["profile"] = json!("unknown");
        assert!(staged_display_apply_display(
            &staged(vec![unknown_arc_sync_profile], true),
            device_key,
            &display_key,
            &variable_refresh_rate,
        ).is_none());
        let mut no_ordinary_scaling = display.clone();
        no_ordinary_scaling["supportedOptions"]["scalingModes"] = json!(["identity", "custom"]);
        assert!(staged_display_apply_display(
            &staged(vec![no_ordinary_scaling], true),
            device_key,
            &display_key,
            &scaling_mode,
        ).is_none());
    }

    // --- Arc Sync custom refresh window (`arcSyncRange`) --------------------
    //
    // The range transaction, its bounds maths and its frame-time passthrough are
    // fake-backend tested in `backend/display_arc_sync_apply.rs`. These tests pin
    // the wiring `backend/services.rs` owns: the plan slot, the staged admission
    // proof, the seam handoff, and the `perControl.arcSyncRange` verdict.

    type ArcRangeRequest = super::super::display_arc_sync_apply::ArcSyncRangeRequest;

    fn arc_sync_range_custom(min_hz: f32, max_hz: f32) -> ArcRangeRequest {
        ArcRangeRequest::Custom(
            super::super::display_arc_sync_apply::ArcSyncRefreshBounds { min_hz, max_hz },
        )
    }

    /// The transaction shape after a completed SET that read back the exact
    /// window it wrote, i.e. what `arc_sync_range_apply_outcome` receives.
    fn arc_sync_range_matched(
        requested: (f32, f32),
        read_back: (f32, f32),
    ) -> super::super::display_arc_sync_apply::ArcSyncRangeApplyResult {
        use super::super::display_arc_sync_apply as arc;
        arc::ArcSyncRangeApplyResult {
            result: arc::ArcSyncApplyResult {
                ok: true,
                error_code: None,
                message: None,
                read_back: Some(arc::ArcSyncProfile::Custom),
                read_back_equal: true,
                readback_reported: true,
                setter_succeeded: Some(true),
                state_may_have_changed: true,
            },
            evidence: Some(arc::ArcSyncRangeEvidence {
                matched: true,
                requested_min_hz: requested.0,
                requested_max_hz: requested.1,
                read_back_min_hz: read_back.0,
                read_back_max_hz: read_back.1,
            }),
        }
    }

    /// The transaction shape for a driver that accepted the SET but stored a
    /// different window: `ok: false`, `matched: false`, observed values carried.
    fn arc_sync_range_clamped(
        requested: (f32, f32),
        read_back: (f32, f32),
    ) -> super::super::display_arc_sync_apply::ArcSyncRangeApplyResult {
        use super::super::display_arc_sync_apply as arc;
        arc::ArcSyncRangeApplyResult {
            result: arc::ArcSyncApplyResult {
                ok: false,
                error_code: Some("io-failed"),
                message: Some("the driver reported a different refresh window".into()),
                read_back: Some(arc::ArcSyncProfile::Custom),
                read_back_equal: false,
                readback_reported: true,
                setter_succeeded: Some(true),
                state_may_have_changed: true,
            },
            evidence: Some(arc::ArcSyncRangeEvidence {
                matched: false,
                requested_min_hz: requested.0,
                requested_max_hz: requested.1,
                read_back_min_hz: read_back.0,
                read_back_max_hz: read_back.1,
            }),
        }
    }

    /// The transaction's pre-SET refusal shape: `setter_succeeded == None` is the
    /// only signal that stays open to the broker, and no evidence exists because
    /// nothing was read or written.
    fn arc_sync_range_refused(
        code: &'static str,
        message: &str,
    ) -> super::super::display_arc_sync_apply::ArcSyncRangeApplyResult {
        use super::super::display_arc_sync_apply as arc;
        arc::ArcSyncRangeApplyResult {
            result: arc::ArcSyncApplyResult {
                ok: false,
                error_code: Some(code),
                message: Some(message.to_owned()),
                read_back: None,
                read_back_equal: false,
                readback_reported: false,
                setter_succeeded: None,
                state_may_have_changed: false,
            },
            evidence: None,
        }
    }

    /// Requirement: the window is its own plan step, ordered after the boolean
    /// Variable Refresh Rate control, and a composed "Apply all" carrying it is
    /// admitted rather than declined wholesale.
    #[test]
    fn arc_sync_range_plan_step_follows_variable_refresh_rate_and_composes() {
        let single = display_apply_plan(
            json!({ "arcSyncRange": { "minHz": 60.0, "maxHz": 165.0 } })
                .as_object().unwrap(),
        ).expect("a complete Arc Sync window is an owned control");
        assert_eq!(
            single.fields(),
            vec![NativeDisplayApplyField::ArcSyncRange(
                arc_sync_range_custom(60.0, 165.0),
            )],
            "the window is one transaction of its own",
        );
        assert_eq!(
            single.control_keys(),
            vec!["arcSyncRange"],
            "the window answers for itself only, never for the legacy vrrMode profile",
        );

        let composed = display_apply_plan(json!({
            "arcSyncRange": { "minHz": 60.0, "maxHz": 165.0 },
            "globalVrrMode": "fullscreen",
            "quantizationRange": "full",
            "variableRefreshRate": true,
        }).as_object().unwrap()).expect(
            "a floating Apply-all that carries the window beside other controls is admitted",
        );
        assert_eq!(composed.fields(), vec![
            NativeDisplayApplyField::QuantizationRange(2),
            NativeDisplayApplyField::VariableRefreshRate(true),
            NativeDisplayApplyField::ArcSyncRange(arc_sync_range_custom(60.0, 165.0)),
            NativeDisplayApplyField::GlobalVrrMode("fullscreen"),
        ], "the window runs after Variable Refresh Rate, in Electron's execution order");
        assert_eq!(
            composed.control_keys(),
            vec!["quantizationRange", "variableRefreshRate", "arcSyncRange", "globalVrrMode"],
        );

        // `null` is the defined restore and takes the same order slot.
        let restore = display_apply_plan(json!({
            "variableRefreshRate": true,
            "arcSyncRange": null,
        }).as_object().unwrap()).expect("the restore composes with the boolean control");
        assert_eq!(restore.fields(), vec![
            NativeDisplayApplyField::VariableRefreshRate(true),
            NativeDisplayApplyField::ArcSyncRange(ArcRangeRequest::Restore),
        ]);
        assert_eq!(restore.len(), 2);
    }

    /// Requirement: non-finite, `min <= 0` and `max <= min` windows never reach a
    /// writer. JSON numbers are finite, so the range gate is the only place a
    /// degenerate window could become a plan step - and it refuses first.
    #[test]
    fn arc_sync_range_shape_gate_refuses_windows_the_control_cannot_express() {
        use super::super::display_arc_sync_apply::{arc_sync_range_request, ArcSyncRefreshBounds};

        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        let refused = [
            json!({ "minHz": 0.0, "maxHz": 120.0 }),
            json!({ "minHz": -0.5, "maxHz": 120.0 }),
            json!({ "minHz": 120.0, "maxHz": 60.0 }),
            json!({ "minHz": 60.0, "maxHz": 60.0 }),
            json!({ "minHz": 60.0 }),
            json!({ "minHz": "60", "maxHz": 120.0 }),
            json!({ "minHz": 60.0, "maxHz": 120.0, "frameTime": 0 }),
            json!([]),
        ];
        for value in refused {
            let patch = json!({ "arcSyncRange": value.clone() });
            assert_eq!(arc_sync_range_request(&value), None, "no admissible window: {value}");
            assert!(
                display_apply_plan(patch.as_object().unwrap()).is_none(),
                "a half-valid window declines the whole request, never a clamped guess: {value}",
            );
            let args = encode_json(&json!([4, {
                "deviceKey": device_key,
                "displayKey": display_key,
                "patch": patch,
            }])).unwrap();
            let mut calls = 0;
            assert!(route_display_apply("display:apply", &args, true, |_, _, _, _| {
                calls += 1;
                Ok(Some(json!({ "unexpected": true })))
            }).is_none(), "the malformed window stays broker-owned: {value}");
            assert_eq!(calls, 0, "zero native writers for a degenerate window: {value}");
        }

        // Non-finite bounds cannot come from JSON but are still refused at the
        // one constructor the plan gate uses, so a NaN/Inf window is unrepresentable.
        assert_eq!(ArcSyncRefreshBounds::new(f32::NAN, 120.0), None);
        assert_eq!(ArcSyncRefreshBounds::new(60.0, f32::INFINITY), None);
        assert_eq!(ArcSyncRefreshBounds::new(f32::NEG_INFINITY, 120.0), None);
        assert_eq!(ArcSyncRefreshBounds::new(0.0, 120.0), None);
        assert_eq!(ArcSyncRefreshBounds::new(120.0, 120.0), None);
        assert_eq!(
            ArcSyncRefreshBounds::new(60.0, 120.0).map(|bounds| (bounds.min_hz, bounds.max_hz)),
            Some((60.0, 120.0)),
            "a real window still parses",
        );
    }

    /// Requirement: the custom write hands the transaction exactly the requested
    /// window, once, and the shaped verdict carries the evidence.
    #[test]
    fn arc_sync_range_step_hands_the_exact_window_to_one_transaction() {
        let plan = display_apply_plan(json!({
            "variableRefreshRate": true,
            "arcSyncRange": { "minHz": 60.0, "maxHz": 165.0 },
        }).as_object().unwrap()).expect("the pair composes in order");

        let mut handed: Option<ArcRangeRequest> = None;
        let mut writer_calls = 0;
        let run = run_display_plan(&plan, |field| match field {
            NativeDisplayApplyField::VariableRefreshRate(enabled) => {
                assert!(*enabled, "the boolean control ran first");
                DisplayStepOutcome::Applied {
                    ok: true,
                    per_control: per_control_single(
                        "variableRefreshRate", json!({ "ok": true })),
                }
            }
            NativeDisplayApplyField::ArcSyncRange(requested) => {
                apply_arc_sync_range_step(*requested, |seen| {
                    writer_calls += 1;
                    handed = Some(seen);
                    arc_sync_range_matched((60.0, 165.0), (60.0, 165.0))
                })
            }
            other => panic!("unexpected plan step: {other:?}"),
        }).expect("the range transaction ran");

        assert_eq!(writer_calls, 1, "one transaction for the whole window");
        // The request carries the profile and its two Hz bounds only: the
        // frame-time bounds are never part of it, so the pre-write GET's own
        // values (0 stays 0) ride the transaction untouched
        // (`display_arc_sync_apply::custom_range_writes_the_custom_profile_...`).
        assert_eq!(handed, Some(arc_sync_range_custom(60.0, 165.0)));

        assert!(run.ok);
        assert_eq!(run.per_control.len(), 2, "one entry per requested control");
        let entry = &run.per_control["arcSyncRange"];
        assert_eq!(entry["ok"], json!(true));
        assert_eq!(entry["matched"], json!(true));
        assert_eq!(entry["requestedMinHz"], json!(60.0));
        assert_eq!(entry["requestedMaxHz"], json!(165.0));
        assert_eq!(entry["readBackMinHz"], json!(60.0));
        assert_eq!(entry["readBackMaxHz"], json!(165.0));
        assert_eq!(entry["readBackEqual"], json!(true));
        assert_eq!(entry["silentNoop"], json!(false));
    }

    /// Requirement: a driver clamp is a visible mismatch, never `ok: true`.
    #[test]
    fn arc_sync_range_outcome_reports_a_driver_clamp_as_a_failed_mismatch() {
        let plan = display_apply_plan(
            json!({ "arcSyncRange": { "minHz": 60.0, "maxHz": 165.0 } })
                .as_object().unwrap(),
        ).expect("the window is owned");
        let run = run_display_plan(&plan, |field| match field {
            NativeDisplayApplyField::ArcSyncRange(requested) => {
                apply_arc_sync_range_step(*requested, |_| {
                    // The setter succeeded; the driver stored a higher floor.
                    arc_sync_range_clamped((60.0, 165.0), (61.0, 165.0))
                })
            }
            other => panic!("unexpected plan step: {other:?}"),
        }).expect("a post-SET mismatch is a native verdict, never a broker retry");

        assert!(!run.ok, "a clamped window never reports success");
        let entry = &run.per_control["arcSyncRange"];
        assert_eq!(entry["ok"], json!(false), "a clamp is never `ok: true`");
        assert_eq!(entry["matched"], json!(false));
        assert_eq!(entry["requestedMinHz"], json!(60.0));
        assert_eq!(entry["requestedMaxHz"], json!(165.0));
        assert_eq!(entry["readBackMinHz"], json!(61.0), "the observed floor is reported");
        assert_eq!(entry["readBackMaxHz"], json!(165.0), "the observed ceiling is reported");
        assert_eq!(entry["readBackEqual"], json!(false));
        assert_eq!(entry["silentNoop"], json!(true));
        assert!(entry["message"].as_str().is_some_and(|message| !message.is_empty()),
            "the mismatch stays readable");
    }

    /// Requirement: a pre-SET refusal (an out-of-window request) never calls a
    /// setter, and the plan returns the request to the broker exactly as every
    /// other control's pre-SET decline does. The refusal's own wording (the
    /// requested window beside the display's real one) is pinned by
    /// `display_arc_sync_apply::out_of_bounds_requests_are_refused_with_the_real_display_window`.
    #[test]
    fn arc_sync_range_pre_set_refusal_keeps_the_request_broker_owned() {
        let plan = display_apply_plan(
            json!({ "arcSyncRange": { "minHz": 30.0, "maxHz": 60.0 } })
                .as_object().unwrap(),
        ).expect("a well-formed window is the plan's to route");

        let out_of_window = "the requested 30 Hz - 60 Hz refresh range is outside this display's 48 Hz - 180 Hz window";
        let refusal = arc_sync_range_refused("out-of-range", out_of_window);
        assert_eq!(refusal.error_code(), Some("out-of-range"));
        assert_eq!(
            refusal.setter_succeeded(),
            None,
            "a bounds refusal stops before the setter",
        );
        assert!(refusal.evidence.is_none(), "nothing was read or written");

        let mut writer_calls = 0;
        assert!(run_display_plan(&plan, |field| match field {
            NativeDisplayApplyField::ArcSyncRange(requested) => {
                apply_arc_sync_range_step(*requested, |_| {
                    writer_calls += 1;
                    arc_sync_range_refused("out-of-range", out_of_window)
                })
            }
            other => panic!("unexpected plan step: {other:?}"),
        }).is_none(), "a pre-SET refusal stays open to the broker");
        assert_eq!(writer_calls, 1, "the transaction was consulted once");
        assert_eq!(
            arc_sync_range_refused("unsupported", "no setter").setter_succeeded(),
            None,
            "an unavailable setter is the same pre-SET decline shape",
        );
    }

    /// Requirement: `null` is the restore, admitted without bounds of its own and
    /// written as the recommended profile with the monitor window.
    #[test]
    fn arc_sync_range_restore_writes_the_recommended_profile_with_the_monitor_window() {
        let plan = display_apply_plan(json!({ "arcSyncRange": null }).as_object().unwrap())
            .expect("the restore request is admitted on its own");
        assert_eq!(
            plan.fields(),
            vec![NativeDisplayApplyField::ArcSyncRange(ArcRangeRequest::Restore)],
        );

        let mut handed: Option<ArcRangeRequest> = None;
        let mut writer_calls = 0;
        let run = run_display_plan(&plan, |field| match field {
            NativeDisplayApplyField::ArcSyncRange(requested) => {
                apply_arc_sync_range_step(*requested, |seen| {
                    writer_calls += 1;
                    handed = Some(seen);
                    // RECOMMENDED with the monitor's own window, not the
                    // intersected custom window.
                    let mut restored = arc_sync_range_matched((48.0, 180.0), (48.0, 180.0));
                    restored.result.read_back =
                        Some(super::super::display_arc_sync_apply::ArcSyncProfile::Recommended);
                    restored
                })
            }
            other => panic!("unexpected plan step: {other:?}"),
        }).expect("the restore transaction ran");

        assert_eq!(writer_calls, 1);
        assert_eq!(handed, Some(ArcRangeRequest::Restore), "the seam passes the restore unchanged");
        assert!(run.ok);
        let entry = &run.per_control["arcSyncRange"];
        assert_eq!(entry["ok"], json!(true));
        assert_eq!(entry["matched"], json!(true));
        assert_eq!(entry["requestedMinHz"], json!(48.0), "the monitor window is the written floor");
        assert_eq!(entry["requestedMaxHz"], json!(180.0), "the monitor window is the written ceiling");
    }

    /// Requirement: `perControl.arcSyncRange` is answered on both paths - a
    /// completed apply and the composed case where the plan already wrote and
    /// the range step can no longer be delegated.
    #[test]
    fn arc_sync_range_acknowledgement_is_present_on_success_and_decline() {
        let success_plan = display_apply_plan(
            json!({ "arcSyncRange": { "minHz": 60.0, "maxHz": 165.0 } })
                .as_object().unwrap(),
        ).expect("the window is owned");
        let applied = run_display_plan(&success_plan, |field| match field {
            NativeDisplayApplyField::ArcSyncRange(requested) => {
                apply_arc_sync_range_step(*requested, |_| {
                    arc_sync_range_matched((60.0, 165.0), (60.0, 165.0))
                })
            }
            other => panic!("unexpected plan step: {other:?}"),
        }).expect("the transaction ran");
        let envelope = display_apply_envelope(applied, || {
            Ok(Some(json!({ "displays": [] })))
        }).expect("a fresh state feeds the envelope");
        assert_eq!(
            envelope["perControl"]["arcSyncRange"]["ok"],
            json!(true),
            "a successful window apply answers under its own key",
        );

        // A sibling wrote first, so the range refusal is recorded here instead of
        // being delegated; the control is acknowledged, never silently dropped.
        let composed = display_apply_plan(json!({
            "quantizationRange": "full",
            "arcSyncRange": { "minHz": 60.0, "maxHz": 165.0 },
        }).as_object().unwrap()).expect("both controls are owned");
        let declined = run_display_plan(&composed, |field| match field {
            NativeDisplayApplyField::QuantizationRange(_) => DisplayStepOutcome::Applied {
                ok: true,
                per_control: per_control_single("quantizationRange", json!({ "ok": true })),
            },
            NativeDisplayApplyField::ArcSyncRange(requested) => {
                apply_arc_sync_range_step(*requested, |_| {
                    arc_sync_range_refused("out-of-range", "outside the admitted window")
                })
            }
            other => panic!("unexpected plan step: {other:?}"),
        }).expect("a request that already wrote stays native-owned");

        assert!(!declined.ok);
        assert_eq!(declined.per_control["arcSyncRange"], json!({
            "ok": false,
            "errorCode": "io-failed",
            "message": DISPLAY_CONTROL_NOT_ATTEMPTED_MESSAGE,
        }), "the declined range keeps its own acknowledgement entry");
        assert_eq!(declined.per_control["quantizationRange"]["ok"], json!(true),
            "the sibling keeps its verdict");
    }

    /// Requirement: staged admission needs the complete write contract
    /// (`arcSync.writable`) and an admitted `rangeBounds` window. Either half
    /// missing leaves the row to the renderer's visible reason and stops before
    /// the first SET (this predicate is the only gate before `run_display_plan`).
    #[test]
    fn arc_sync_range_staged_preflight_needs_the_write_contract_and_a_usable_window() {
        let device_key = "pci:0x00008086:0x0000e20b@3:0.0";
        let display_key = format!("{device_key}|display|encoder-a|edid|abcd1234");
        let display = json!({
            "displayKey": display_key,
            "identityVerified": true,
            "flags": { "active": true },
            "supportedOptions": {},
            "arcSync": {
                "supported": true,
                "writable": true,
                "rangeBounds": { "minHz": 48.0, "maxHz": 180.0 },
            },
        });
        let staged = |row: Value| super::super::display::StagedDisplayRead {
            payload: json!({ "deviceKey": device_key, "displays": [row] }),
            scaling_invalidations: Vec::new(),
            native_ownership_eligible: true,
        };
        let custom = NativeDisplayApplyField::ArcSyncRange(arc_sync_range_custom(60.0, 165.0));
        let restore = NativeDisplayApplyField::ArcSyncRange(ArcRangeRequest::Restore);

        let admitted = staged(display.clone());
        assert!(
            staged_display_apply_display(&admitted, device_key, &display_key, &custom).is_some(),
            "a writable row with an admitted window serves the custom range",
        );
        assert!(
            staged_display_apply_display(&admitted, device_key, &display_key, &restore).is_some(),
            "the restore carries no bounds of its own and rides the same row proof",
        );

        let mut no_write_contract = display.clone();
        no_write_contract["arcSync"]["writable"] = json!(false);
        let mut unprojected_contract = display.clone();
        unprojected_contract["arcSync"].as_object_mut().unwrap().remove("writable");
        let mut no_window = display.clone();
        no_window["arcSync"]["rangeBounds"] = Value::Null;
        let mut unprojected_window = display.clone();
        unprojected_window["arcSync"].as_object_mut().unwrap().remove("rangeBounds");
        let mut window_not_an_object = display.clone();
        window_not_an_object["arcSync"]["rangeBounds"] = json!(48.0);
        let mut window_without_ceiling = display.clone();
        window_without_ceiling["arcSync"]["rangeBounds"] = json!({ "minHz": 48.0 });
        let mut degenerate_window = display.clone();
        degenerate_window["arcSync"]["rangeBounds"] = json!({ "minHz": 120.0, "maxHz": 120.0 });
        let mut inverted_window = display.clone();
        inverted_window["arcSync"]["rangeBounds"] = json!({ "minHz": 180.0, "maxHz": 48.0 });
        let mut unreadable_window = display.clone();
        unreadable_window["arcSync"]["rangeBounds"] = json!({ "minHz": "48", "maxHz": 180.0 });

        for (row, why) in [
            (no_write_contract, "Arc Sync is not writable"),
            (unprojected_contract, "the host does not project a write contract"),
            (no_window, "the admitted window is null"),
            (unprojected_window, "the admitted window is absent"),
            (window_not_an_object, "the admitted window is not an object"),
            (window_without_ceiling, "the admitted window has no ceiling"),
            (degenerate_window, "the admitted window is degenerate"),
            (inverted_window, "the admitted window is inverted"),
            (unreadable_window, "the admitted window is unreadable"),
        ] {
            let row = staged(row);
            assert!(
                staged_display_apply_display(&row, device_key, &display_key, &custom).is_none(),
                "{why}: the custom window must be declined before any SET",
            );
            assert!(
                staged_display_apply_display(&row, device_key, &display_key, &restore).is_none(),
                "{why}: the restore rides the same write contract",
            );
        }
    }

    #[test]
    fn graphics_channels_delegate_in_mock_and_unelevated_hosts() {
        // The guard is what keeps a mock or unelevated host from ever reaching
        // the native driver/registry path.
        assert!(!graphics_native_available(true, true));
        assert!(!graphics_native_available(true, false));
        assert!(!graphics_native_available(false, false));
        assert!(graphics_native_available(false, true));

        let (root, store) = fixture();
        let mock = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        let get = encode_json(&json!([0])).unwrap();
        let apply = encode_json(&json!([0, {"flipMode": "vsync-on"}])).unwrap();
        assert!(invoke("graphics:get", &get, mock).expect("mock owns graphics reads").is_ok());
        assert!(invoke("graphics:apply", &apply, mock).expect("mock mode claims the channel").is_err());
        // The native mock serves a coherent Base Cap state on the mock
        // graphics fixture; unelevated/real runs get an explicit unavailable
        // shape instead of a failed-closed channel.
        let base_cap = invoke("arc-sleep-base-cap-get", &get, mock).expect("mock mode claims the channel").unwrap();
        let base_cap = crate::backend::wire::decode(&base_cap).unwrap().into_json().unwrap();
        assert_eq!(base_cap["supported"]["frameLimit"], json!(true));
        assert_eq!(base_cap["values"]["frameLimit"], json!({"enabled": false, "value": 60}));
        if !process_is_elevated() {
            let real = ServiceContext { build_kind: BuildKind::Dev, mock_mode: false, store: &store };
            let error = invoke("arc-sleep-base-cap-get", &get, real)
                .expect("unelevated host claims the Base Cap channel")
                .expect_err("unelevated Base Cap returns an actionable error");
            assert_eq!(error, crate::backend::arc_sleep_controller::ELEVATION_REQUIRED_MESSAGE);
        }
        // Delegation must not create or touch any durable state.
        assert!(!root.join("settings.json").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn arc_sleep_mock_idle_and_nonmock_without_controller() {
        let (root, store) = fixture();
        let empty = encode_json(&json!([])).unwrap();
        // The isolated native mock explicitly reports a coherent disabled
        // snapshot (including diagnostics and additive policy/pause fields).
        let mock = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        let reply = invoke("arc-sleep-state-get", &empty, mock).expect("mock mode claims the channel").unwrap();
        let snapshot = crate::backend::wire::decode(&reply).unwrap().into_json().unwrap();
        assert_eq!(snapshot["status"], "disabled");
        assert_eq!(snapshot["activeLimiter"], Value::Null);
        assert_eq!(snapshot["limiterPaused"], json!(false));
        assert_eq!(snapshot["diagnostics"]["fpsStatus"], "disabled");
        let status = invoke("stability-run-status", &empty, mock).expect("mock mode claims the channel").unwrap();
        assert_eq!(crate::backend::wire::decode(&status).unwrap().into_json().unwrap(), Value::Null);
        let invalid = encode_json(&json!([42])).unwrap();
        assert!(invoke("stability-run-status", &invalid, mock).expect("mock mode claims the channel").is_err());
        // Lib tests never install the process-wide controller. An unelevated
        // native host serves the explicit elevation-required snapshot; an
        // elevated host without a controller still stays absent rather than
        // fabricating a live snapshot.
        let real = ServiceContext { build_kind: BuildKind::Dev, mock_mode: false, store: &store };
        if !process_is_elevated() {
            let reply = invoke("arc-sleep-state-get", &empty, real).expect("unelevated host serves the snapshot").unwrap();
            let snapshot = crate::backend::wire::decode(&reply).unwrap().into_json().unwrap();
            assert_eq!(snapshot["status"], json!("elevation-required"));
            assert_eq!(snapshot["message"], json!(crate::backend::arc_sleep_controller::ELEVATION_REQUIRED_MESSAGE));
            assert_eq!(snapshot["idleEnabled"], json!(false));
        } else {
            assert!(invoke("arc-sleep-state-get", &empty, real).is_none());
        }
        // The documented fallback shape still exists for the defensive path.
        assert_eq!(
            crate::backend::arc_sleep_controller::unavailable_snapshot()["status"],
            json!("limiter-unavailable")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn graphics_argument_validation_matches_the_electron_messages() {
        let (root, _store) = fixture();
        let error = |payload: Value| match graphics_args("graphics:get", &encode_json(&payload).unwrap()) {
            Ok(_) => String::new(),
            Err(error) => error,
        };
        assert_eq!(error(json!([null])), "invalid device id: null");
        assert_eq!(error(json!(["x"])), "invalid device id: \"x\"");
        assert_eq!(error(json!([-1])), "invalid device id: -1");
        assert_eq!(error(json!([])), "invalid device id: undefined");
        assert_eq!(error(json!([0, null])), "invalid GPU target: expected device key must be a nonempty string");
        assert_eq!(error(json!([0, "  "])), "invalid GPU target: expected device key must be a nonempty string");
        assert_eq!(error(json!([0, "a", "b"])), "graphics:get takes at most a device id and an expected device key");

        let (device_id, key) = graphics_args("graphics:get", &encode_json(&json!([2, "pci:gpu"])).unwrap()).unwrap();
        assert_eq!((device_id, key.as_deref()), (2, Some("pci:gpu")));
        let (device_id, key) = graphics_args("graphics:get", &encode_json(&json!([2])).unwrap()).unwrap();
        assert_eq!((device_id, key), (2, None));

        let (device_id, payload, key) =
            graphics_apply_args("graphics:apply", &encode_json(&json!([1, {"flipMode": "vsync-on"}, "pci:gpu"])).unwrap()).unwrap();
        assert_eq!((device_id, payload, key.as_deref()), (1, json!({"flipMode": "vsync-on"}), Some("pci:gpu")));
        assert_eq!(
            graphics_apply_args("graphics:apply", &encode_json(&json!([1])).unwrap()).unwrap_err(),
            "graphics:apply expects a device id, a settings payload and an optional expected device key"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn changelog_payload_normalizes_and_validates_release() {
        let payload = changelog_payload_from_release(&json!({
            "tag_name": "v1.4.1",
            "name": "Arc Power 1.4.1",
            "body": "notes",
            "html_url": "https://github.com/YamsSE/Arc-Power/releases/tag/v1.4.1",
            "published_at": "2026-01-01T00:00:00Z",
        })).unwrap();
        assert_eq!(payload["version"], "1.4.1");
        assert_eq!(payload["name"], "Arc Power 1.4.1");
        assert_eq!(payload["htmlUrl"], "https://github.com/YamsSE/Arc-Power/releases/tag/v1.4.1");
        // Invalid tag fails the whole payload.
        assert!(changelog_payload_from_release(&json!({"tag_name": "release-1"})).is_none());
        // Foreign html_url nulls only that field.
        let foreign = changelog_payload_from_release(&json!({
            "tag_name": "1.4.1", "html_url": "https://example.com/x",
        })).unwrap();
        assert_eq!(foreign["htmlUrl"], Value::Null);
        assert_eq!(foreign["version"], "1.4.1");
        // Non-string optional fields become null without failing.
        let sparse = changelog_payload_from_release(&json!({"tag_name": "v2.0.0", "body": 7})).unwrap();
        assert_eq!(sparse["body"], Value::Null);
        assert_eq!(sparse["name"], Value::Null);
    }

    #[test]
    fn changelog_channel_defaults_to_null_in_mock_mode_without_network() {
        // Default mock (opt-in env absent in the test runner) must answer
        // wire null from the native seam and never delegate to the broker.
        let (_root, store) = fixture();
        let context = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        let result = invoke("changelog:latest", &encode_json(&json!([])).unwrap(), context)
            .expect("changelog channel is native-owned");
        let value = result.unwrap();
        let decoded = decode(&value).unwrap().into_json().unwrap();
        if std::env::var("RID_MOCK_CHANGELOG").ok().as_deref() != Some("1") {
            assert_eq!(decoded, Value::Null);
        }
    }

    #[test]
    fn changelog_by_tag_url_normalizes_and_rejects() {
        assert_eq!(
            changelog_by_tag_url("1.4.1").as_deref(),
            Some("https://api.github.com/repos/YamsSE/Arc-Power/releases/tags/v1.4.1")
        );
        assert_eq!(changelog_by_tag_url("v1.4.1"), changelog_by_tag_url("1.4.1"));
        assert!(changelog_by_tag_url("release-1").is_none());
        assert!(changelog_by_tag_url("").is_none());
        assert!(changelog_by_tag_url("1.2").is_none());
        assert!(changelog_by_tag_url("../latest").is_none());
    }

    #[test]
    fn changelog_requested_version_parses_optional_payload() {
        let none = changelog_requested_version(&encode_json(&json!([])).unwrap()).unwrap();
        assert_eq!(none, None);
        let by_string = changelog_requested_version(&encode_json(&json!(["1.4.1"])).unwrap()).unwrap();
        assert_eq!(by_string.as_deref(), Some("1.4.1"));
        let by_tag = changelog_requested_version(&encode_json(&json!(["v1.4.1"])).unwrap()).unwrap();
        assert_eq!(by_tag.as_deref(), Some("1.4.1"));
        let by_object = changelog_requested_version(&encode_json(&json!([{"version": "v2.0.0"}])).unwrap()).unwrap();
        assert_eq!(by_object.as_deref(), Some("2.0.0"));
        assert!(changelog_requested_version(&encode_json(&json!(["bogus"])).unwrap()).is_err());
        assert!(changelog_requested_version(&encode_json(&json!([7])).unwrap()).is_err());
        assert!(changelog_requested_version(&encode_json(&json!(["1.4.1", "1.4.2"])).unwrap()).is_err());
        assert!(changelog_requested_version(&encode_json(&json!([{}])).unwrap()).is_err());
    }

    #[test]
    fn changelog_channel_by_tag_in_mock_never_networks() {
        // Default/by-tag mock must answer wire null (or the fixture under the
        // opt-in, only for its own version) without touching the network.
        let (_root, store) = fixture();
        let context = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store };
        let result = invoke("changelog:latest", &encode_json(&json!(["1.4.1"])).unwrap(), context)
            .expect("changelog channel is native-owned");
        let decoded = decode(&result.unwrap()).unwrap().into_json().unwrap();
        if std::env::var("RID_MOCK_CHANGELOG").ok().as_deref() != Some("1") {
            assert_eq!(decoded, Value::Null);
        } else if decoded != Value::Null {
            assert_eq!(decoded["version"], mock_changelog_fixture()["version"]);
        }
        // Invalid requested versions are contract errors, never fetches.
        let (_root2, store2) = fixture();
        let context2 = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store: &store2 };
        assert!(invoke("changelog:latest", &encode_json(&json!(["bogus"])).unwrap(), context2).unwrap().is_err());
    }

    fn the_elevation_predicates_stay_identical() {
        // The boot-apply owner (arc_sleep_system::host_elevated) decides what
        // startup-get may claim, and the service gate (process_is_elevated)
        // decides whether the native seam writes at all. Both must stay
        // IsUserAnAdmin, or the Profiles card claims an apply the seam refuses.
        assert_eq!(process_is_elevated(), crate::backend::arc_sleep_system::host_elevated());
    }
}
