//! Bundled 2023 IGCL runtime core (V1 extended power/temperature).
//! Setters are isolated behind a trait so unit tests never touch hardware.
use super::gpu_apply::igcl_error_code;
use super::gpu_devices;
use super::gpu_units::{clamp_and_snap, nearly_equal, Range};
use super::igcl_read_only::{AdapterInfo, ReadOnlyIgcl};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub const EXTENDED_PL_MIN_W: f64 = 105.0;
pub const EXTENDED_PL_MAX_W: f64 = 315.0;
pub const EXTENDED_TL_MIN_C: f64 = 60.0;
pub const EXTENDED_TL_MAX_C: f64 = 115.0;
pub const DRIVER_TEMP_LIMIT_MAX_C: f64 = 90.0;
pub const DELAYED_VERIFY_MS: u64 = 400;

fn fail_power(code: &str, message: impl Into<String>) -> Value {
    json!({"ok": false, "errorCode": code, "readBackEqual": false, "message": message.into()})
}
fn fail_temp(code: &str, message: impl Into<String>) -> Value {
    json!({"ok": false, "errorCode": code, "readBackEqual": false, "message": message.into()})
}

pub trait LegacyBackend {
    fn set_power_limit_mw(&mut self, index: usize, milliwatts: f64) -> Result<(), u32>;
    fn get_power_limit_w(&mut self, index: usize) -> Result<f64, u32>;
    fn set_temp_limit_c(&mut self, index: usize, celsius: f64) -> Result<(), u32>;
    fn get_temp_limit_c(&mut self, index: usize) -> Result<f64, u32>;
}

pub fn apply_extended_power(
    backend: &mut dyn LegacyBackend,
    index: usize,
    watts: f64,
    delayed_verify_ms: u64,
) -> Value {
    let target = clamp_and_snap(watts, Range { min: EXTENDED_PL_MIN_W, max: EXTENDED_PL_MAX_W, step: 1.0 });
    if let Err(result) = backend.set_power_limit_mw(index, target * 1000.0) {
        return fail_power(igcl_error_code(result).unwrap_or("io-failed"), format!("IGCL result 0x{result:08x}"));
    }
    let _ = backend.get_power_limit_w(index);
    std::thread::sleep(Duration::from_millis(delayed_verify_ms));
    match backend.get_power_limit_w(index) {
        Ok(read_back) if nearly_equal(read_back, target, 1e-9) => json!({
            "ok": true, "readBackEqual": true, "readBackValue": read_back,
        }),
        Ok(read_back) => json!({
            "ok": false, "errorCode": "io-failed", "readBackEqual": false, "readBackValue": read_back,
            "message": format!("extended power limit: read-back {read_back} != requested {target}"),
        }),
        Err(result) => json!({
            "ok": false, "errorCode": igcl_error_code(result).unwrap_or("io-failed"), "readBackEqual": false,
            "message": "extended power limit: set succeeded but read-back failed",
        }),
    }
}

fn a380_grid_member(value: f64, min: f64, step: f64) -> bool {
    if !(value.is_finite() && min.is_finite() && step.is_finite()) || step <= 0.0 { return false; }
    let steps = (value - min) / step;
    steps.is_finite() && (steps - steps.round()).abs() <= 1e-9 * steps.abs().max(1.0)
}

fn a380_exact_milliwatts(watts: f64) -> Option<f64> {
    if !watts.is_finite() || watts <= 0.0 { return None; }
    let milliwatts = watts * 1000.0;
    if !milliwatts.is_finite() { return None; }
    let rounded = milliwatts.round();
    ((milliwatts - rounded).abs() <= 1e-9 * rounded.abs().max(1.0)).then_some(rounded)
}

fn a380_readback_matches(read_back_w: f64, requested_mw: f64) -> bool {
    let Some(read_back_mw) = a380_exact_milliwatts(read_back_w) else { return false; };
    (read_back_mw - requested_mw).abs() <= 1e-9 * requested_mw.abs().max(1.0)
}

fn a380_power_failure(code: &str, message: impl Into<String>, before_w: Option<f64>,
    set_result: Option<u32>, read_back_w: Option<f64>, state_may_have_changed: bool) -> Value {
    let mut result = json!({ "ok": false, "errorCode": code, "readBackEqual": false,
        "message": message.into(), "sustainedOnly": true, "pl2Verified": false,
        "stateMayHaveChanged": state_may_have_changed,
        // A failed exact attempt is never "momentary-lie" upgraded into a
        // success, and no compensating write is attempted.
        "rollback": { "attempted": false, "ok": false,
            "message": "the A380 exact V1 attempt never writes a second time" } });
    if let Some(before) = before_w { result["beforeW"] = json!(before); }
    if let Some(set_result) = set_result { result["setResult"] = json!(set_result); }
    if let Some(read_back) = read_back_w { result["readBackValue"] = json!(read_back); }
    result
}

/// One exact, sustained-only V1 attempt for a stored-Advanced A380. The target
/// is never clamped or snapped. The shared 105 W floor is deliberately not
/// applied. There is one setter call and no retry, second writer, or fallback.
pub(crate) fn apply_a380_exact_power(
    backend: &mut dyn LegacyBackend,
    index: usize,
    target_w: f64,
    min_w: f64,
    step_w: f64,
    delayed_verify_ms: u64,
) -> Value {
    if !target_w.is_finite() || target_w <= 0.0 { return a380_power_failure("invalid-argument", "A380 power target must be finite and positive (zero disables V1)", None, None, None, false); }
    if !min_w.is_finite() || min_w <= 0.0 || min_w > 75.0
        || !step_w.is_finite() || step_w <= 0.0 {
        return a380_power_failure("unsupported", "A380 V1 minimum or step is invalid", None, None, None, false);
    }
    if target_w < min_w || target_w > 75.0 || !a380_grid_member(target_w, min_w, step_w) {
        return a380_power_failure("out-of-range", format!("A380 power {target_w} W is outside the exact V1 grid [{min_w}, 75] W"), None, None, None, false);
    }
    let Some(target_mw) = a380_exact_milliwatts(target_w) else {
        return a380_power_failure("invalid-argument", format!("A380 power {target_w} W is not exactly representable in mW"), None, None, None, false);
    };
    let before_w = match backend.get_power_limit_w(index) {
        Ok(value) if value.is_finite() && value >= 0.0 => value,
        Ok(_) => return a380_power_failure("stale-state", "A380 power before-image is invalid; no write was attempted", None, None, None, false),
        Err(result) => return a380_power_failure("stale-state", format!("A380 power before-image could not be read (0x{result:08x}); no write was attempted"), None, None, None, false),
    };
    if let Err(result) = backend.set_power_limit_mw(index, target_mw) {
        return a380_power_failure(igcl_error_code(result).unwrap_or("io-failed"),
            format!("A380 V1 setter refused {target_w} W (IGCL result 0x{result:08x})"),
            Some(before_w), Some(result), None, false);
    }
    std::thread::sleep(Duration::from_millis(delayed_verify_ms));
    match backend.get_power_limit_w(index) {
        Ok(read_back) if a380_readback_matches(read_back, target_mw) => json!({
            "ok": true, "readBackEqual": true, "readBackValue": read_back,
            "requestedW": target_w, "beforeW": before_w,
            "sustainedOnly": true, "pl2Verified": false,
        }),
        Ok(read_back) => a380_power_failure("io-failed",
            format!("A380 V1 read-back {read_back} W != requested {target_w} W; no second write was attempted"),
            Some(before_w), None, Some(read_back), true),
        Err(result) => a380_power_failure("cleanup-pending",
            format!("A380 V1 set succeeded but read-back failed (0x{result:08x}); no second write was attempted"),
            Some(before_w), None, None, true),
    }
}

pub fn apply_extended_temp(
    backend: &mut dyn LegacyBackend,
    index: usize,
    celsius: f64,
    delayed_verify_ms: u64,
) -> Value {
    let target = clamp_and_snap(celsius, Range { min: EXTENDED_TL_MIN_C, max: EXTENDED_TL_MAX_C, step: 1.0 });
    if let Err(result) = backend.set_temp_limit_c(index, target) {
        let temperature_range_refusal = target > DRIVER_TEMP_LIMIT_MAX_C && result == 0x4000_000b;
        return fail_temp(
            if temperature_range_refusal { "out-of-range" } else { igcl_error_code(result).unwrap_or("io-failed") },
            if temperature_range_refusal {
                format!("Intel graphics driver/runtime rejected {target} °C; this active runtime supports temperature limits up to {DRIVER_TEMP_LIMIT_MAX_C} °C (native IGCL ERROR_INVALID_ARGUMENT). Nothing was changed.")
            } else { format!("IGCL result 0x{result:08x}") },
        );
    }
    let _ = backend.get_temp_limit_c(index);
    std::thread::sleep(Duration::from_millis(delayed_verify_ms));
    match backend.get_temp_limit_c(index) {
        Ok(read_back) if nearly_equal(read_back, target, 1e-9) => json!({
            "ok": true, "readBackEqual": true, "readBackValue": read_back,
        }),
        // The bundled Alchemist getter is not authoritative for the extended
        // Celsius range: a successful write can read back its stock 90 C (or 0)
        // sentinel. That is not a verified apply. Report the sentinel and mark
        // the write unverified; never claim ok:true and never echo the
        // requested setpoint as if the driver had returned it.
        Ok(read_back) => {
            let mut result = json!({
                "ok": false, "errorCode": "readback-unverified", "readBackEqual": false,
                "readBackUnavailable": true, "verification": "unverified",
                "readBackSource": "driver-sentinel", "readBackSentinel": read_back,
                "stateMayHaveChanged": true,
                "message": format!(
                    "extended temperature limit {} °C was accepted by the setter, but the bundled driver read-back reports {read_back} °C (its stock sentinel), so the limit could not be verified. It may or may not be applied; refresh after the driver settles.",
                    target),
            });
            // A zero/negative sentinel is "unavailable", not a current limit.
            if read_back.is_finite() && read_back > 0.0 {
                result["readBackValue"] = json!(read_back);
            }
            result
        }
        Err(result) => json!({
            "ok": false, "errorCode": "readback-unverified", "readBackEqual": false,
            "readBackUnavailable": true, "verification": "unverified",
            "readBackSource": "driver-read-failed", "stateMayHaveChanged": true,
            "message": format!(
                "extended temperature limit {} °C was accepted by the setter, but the driver read-back failed (0x{result:08x}), so the limit could not be verified. It may or may not be applied; refresh after the driver settles.",
                target),
        }),
    }
}

pub struct LegacyIgcl {
    session: ReadOnlyIgcl,
    adapters: Vec<AdapterInfo>,
}

impl LegacyIgcl {
    pub fn load(dll_path: &Path) -> Result<Self, String> {
        let mut session = ReadOnlyIgcl::load_legacy(dll_path).map_err(|error| error.to_string())?;
        let adapters = session.enumerate_adapters().map_err(|error| error.to_string())?;
        if adapters.is_empty() { return Err("legacy IGCL enumerated no adapters".into()); }
        Ok(Self { session, adapters })
    }
    pub fn index_for_bdf(&self, bus: u32, device: u32, function: u32) -> Option<usize> {
        self.adapters.iter().position(|adapter| {
            adapter.bdf.bus as u32 == bus && adapter.bdf.device as u32 == device
                && adapter.bdf.function as u32 == function
        })
    }
    pub fn unique_index_for_bdf(&self, bus: u32, device: u32, function: u32) -> Result<usize, String> {
        let mut matches = self.adapters.iter().enumerate().filter(|(_, adapter)| {
            adapter.bdf.bus as u32 == bus && adapter.bdf.device as u32 == device
                && adapter.bdf.function as u32 == function
        });
        let (index, _) = matches.next().ok_or("legacy IGCL target no longer resolves")?;
        if matches.next().is_some() { return Err("legacy IGCL target identity is ambiguous".into()); }
        Ok(index)
    }
    pub(crate) fn unique_index_for_identity(&self, identity: &super::gpu_apply_identity::ApplyIdentity) -> Result<(usize, bool), String> {
        let rows = self.adapters.iter().map(|adapter| if adapter.name.trim().is_empty() { (0, 0, 0, 0, 0) } else {
            (adapter.pci_vendor_id, adapter.pci_device_id, u32::from(adapter.bdf.bus),
                u32::from(adapter.bdf.device), u32::from(adapter.bdf.function)) }).collect::<Vec<_>>();
        select_legacy_identity(&rows, identity.vendor, identity.device, identity.bus, identity.slot, identity.function)
    }
    pub fn supports_power(&self) -> bool { self.session.legacy_supports_power() }
    pub fn supports_temp(&self) -> bool { self.session.legacy_supports_temp() }
    pub fn apply_waiver(&self, index: usize) -> Result<(), String> {
        self.session.apply_waiver(index).map_err(|error| error.to_string())
    }
}

fn select_legacy_identity(rows: &[(u32, u32, u32, u32, u32)], vendor: u32, device: u32,
    bus: u32, slot: u32, function: u32) -> Result<(usize, bool), String> {
    let exact: Vec<_> = rows.iter().enumerate().filter(|(_, row)| **row == (vendor, device, bus, slot, function)).map(|(i, _)| i).collect();
    if exact.len() == 1 { return Ok((exact[0], false)); }
    if !rows.is_empty() && rows.iter().all(|row| (row.2, row.3, row.4) == (0, 0, 0)) {
        let pci: Vec<_> = rows.iter().enumerate().filter(|(_, row)| row.0 == vendor && row.1 == device).map(|(i, _)| i).collect();
        if pci.len() == 1 { return Ok((pci[0], true)); }
    }
    Err("legacy IGCL target identity is missing or ambiguous".into())
}

pub(crate) fn current_identity_is_unique(adapters: &[AdapterInfo], identity: &super::gpu_apply_identity::ApplyIdentity, index: usize) -> bool {
    let rows = adapters.iter().map(|adapter| (adapter.pci_vendor_id, adapter.pci_device_id,
        u32::from(adapter.bdf.bus), u32::from(adapter.bdf.device), u32::from(adapter.bdf.function))).collect::<Vec<_>>();
    current_rows_unique(&rows, (identity.vendor, identity.device, identity.bus, identity.slot, identity.function), index)
}

fn current_rows_unique(rows: &[(u32, u32, u32, u32, u32)], expected: (u32, u32, u32, u32, u32), index: usize) -> bool {
    let matching: Vec<_> = rows.iter().enumerate().filter(|(_, row)| row.0 == expected.0 && row.1 == expected.1).collect();
    matching.len() == 1 && matching[0].0 == index && *matching[0].1 == expected
}

/// Private identity-only adapter for the old runtime. It has no product call
/// site and exposes no power/range operation.
impl super::legacy_identity::LegacyIdentityProvider for LegacyIgcl {
    fn handles(&mut self) -> Result<Vec<usize>, super::legacy_identity::LegacyQueryError> {
        Ok((0..self.session.legacy_handle_count()).collect())
    }
    fn device_properties(&mut self, handle: usize)
        -> Result<super::legacy_identity::LegacyDeviceObservation, super::legacy_identity::LegacyQueryError> {
        self.session.legacy_device_observation(handle)
    }
    fn pci_properties(&mut self, handle: usize)
        -> Result<super::legacy_identity::LegacyPciObservation, super::legacy_identity::LegacyQueryError> {
        self.session.legacy_pci_observation(handle)
    }
}

impl LegacyBackend for LegacyIgcl {
    fn set_power_limit_mw(&mut self, index: usize, milliwatts: f64) -> Result<(), u32> {
        self.session.legacy_set_power_limit_mw(index, milliwatts)
    }
    fn get_power_limit_w(&mut self, index: usize) -> Result<f64, u32> {
        self.session.legacy_get_power_limit_w(index)
    }
    fn set_temp_limit_c(&mut self, index: usize, celsius: f64) -> Result<(), u32> {
        self.session.legacy_set_temp_limit_c(index, celsius)
    }
    fn get_temp_limit_c(&mut self, index: usize) -> Result<f64, u32> {
        self.session.legacy_get_temp_limit_c(index)
    }
}

/// The process-wide vendor gate shared with the native IGCL read arms.
///
/// A display inventory that is non-empty and proves there is no Intel adapter
/// can never initialize the bundled 2023 runtime, so the legacy module must not
/// locate, load or `ctlInit` anything there. `Allowed` and `PerAdapter` keep
/// the historical behaviour byte for byte.
fn proven_non_intel(vendors: Option<&[u16]>) -> bool {
    gpu_devices::read_gate(vendors) == gpu_devices::IgclReadGate::NoIntelAdapter
}

pub fn capability() -> (bool, bool) {
    static CACHE: OnceLock<Mutex<Option<(bool, bool)>>> = OnceLock::new();
    let vendors = gpu_devices::os_display_vendors();
    // Checked before the cache: a proven non-Intel machine never reaches the
    // loader and never depends on a previously cached answer.
    if proven_non_intel(vendors.as_deref()) { return (false, false); }
    if let Some(value) = CACHE.get().and_then(|cache| cache.lock().ok().and_then(|cache| *cache)) {
        return value;
    }
    let value = capability_with(vendors.as_deref(), locate_dll, |path| {
        LegacyIgcl::load(path).ok().map(|legacy| {
            // Capability reporting must stay read-only. Applying a waiver here
            // mutates ordinal zero, which may be a different GPU from the target
            // and can run before apply preflight. The selected-target apply path
            // performs its own consent-gated waiver call after identity checks.
            (legacy.supports_power(), legacy.supports_temp())
        })
    });
    if let Ok(mut cache) = CACHE.get_or_init(|| Mutex::new(None)).lock() { *cache = Some(value); }
    value
}

/// Injectable form of [`capability`] so the vendor gate is pinned without
/// SetupAPI, a bundled DLL or a driver: the tests count `locate` and `load`.
///
/// `load` yields the capability pair instead of a `LegacyIgcl` because a
/// `LegacyIgcl` can only exist after `ctlInit` has already run.
pub(crate) fn capability_with(
    vendors: Option<&[u16]>,
    locate: impl FnOnce() -> Option<PathBuf>,
    load: impl FnOnce(&Path) -> Option<(bool, bool)>,
) -> (bool, bool) {
    if proven_non_intel(vendors) { return (false, false); }
    locate().and_then(|path| load(&path)).unwrap_or((false, false))
}

pub fn locate_dll() -> Option<PathBuf> {
    locate_dll_with(gpu_devices::os_display_vendors().as_deref(), dll_candidates)
}

/// Injectable form of [`locate_dll`]: `candidates` is only invoked when the
/// inventory does not prove the machine is non-Intel.
pub(crate) fn locate_dll_with(
    vendors: Option<&[u16]>,
    candidates: impl FnOnce() -> Vec<PathBuf>,
) -> Option<PathBuf> {
    if proven_non_intel(vendors) { return None; }
    candidates().into_iter().find(|path| path.is_file())
}

/// Every candidate path the bundled runtime can live at, in priority order.
fn dll_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(path) = std::env::var_os("ARC_POWER_OLD_IGCL_DLL") { candidates.push(PathBuf::from(path)); }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(root) = exe.parent() {
            candidates.push(root.join("compatibility-backend/resources/app.asar.unpacked/src/main/backend/igcl2023/IntelControlLib.dll"));
            candidates.push(root.join("resources/app.asar.unpacked/src/main/backend/igcl2023/IntelControlLib.dll"));
            candidates.push(root.join("compatibility-backend/src/main/backend/igcl2023/IntelControlLib.dll"));
        }
    }
    candidates.push(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
        .join("src/main/backend/igcl2023/IntelControlLib.dll"));
    candidates
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// The AMD/IGCL review finding: `host_profile_apply` called
    /// `legacy_igcl::capability()` unconditionally, so the bundled 2023
    /// ControlLib reached `ctlInit` on a machine whose display inventory proves
    /// there is no Intel adapter. The loader closure stands in for `ctlInit`.
    #[test]
    fn a_proven_non_intel_inventory_never_initialises_the_bundled_igcl() {
        for vendor in [0x1002u16, 0x10de] {
            let locates = Cell::new(0);
            let loads = Cell::new(0);
            let capabilities = capability_with(
                Some(&[vendor]),
                || { locates.set(locates.get() + 1); Some(PathBuf::from("fixture-igcl.dll")) },
                |_| { loads.set(loads.get() + 1); Some((true, true)) },
            );
            assert_eq!(capabilities, (false, false), "vendor 0x{vendor:04x} has no legacy IGCL capability");
            assert_eq!(loads.get(), 0, "ctlInit must never run on vendor 0x{vendor:04x}");
            assert_eq!(locates.get(), 0, "the bundled DLL must not even be located on vendor 0x{vendor:04x}");
        }
    }

    /// `Allowed` and `PerAdapter` keep the historical behaviour: locate once,
    /// load at most once, and report the runtime's own capability probe.
    #[test]
    fn an_intel_or_unproven_inventory_still_reaches_the_loader_exactly_once() {
        for vendors in [Some(&[0x8086u16][..]), Some(&[0x8086u16, 0x1002][..]), None] {
            let locates = Cell::new(0);
            let loads = Cell::new(0);
            let capabilities = capability_with(
                vendors,
                || { locates.set(locates.get() + 1); Some(PathBuf::from("fixture-igcl.dll")) },
                |path| {
                    loads.set(loads.get() + 1);
                    assert_eq!(path.to_string_lossy(), "fixture-igcl.dll");
                    Some((true, false))
                },
            );
            assert_eq!(capabilities, (true, false));
            assert_eq!(locates.get(), 1);
            assert_eq!(loads.get(), 1);
        }
        // A runtime that fails to load stays an honest "no capability".
        assert_eq!(
            capability_with(Some(&[0x8086]), || Some(PathBuf::from("fixture-igcl.dll")), |_| None),
            (false, false),
        );
    }

    /// Every caller of the public `locate_dll` (the legacy apply path in
    /// `services.rs` included) inherits the same gate.
    #[test]
    fn locating_the_bundled_dll_is_skipped_on_a_proven_non_intel_inventory() {
        let enumerations = Cell::new(0);
        let probe = |vendors: Option<&[u16]>| locate_dll_with(vendors, || {
            enumerations.set(enumerations.get() + 1);
            Vec::new()
        });
        assert_eq!(probe(Some(&[0x1002])), None);
        assert_eq!(probe(Some(&[0x10de])), None);
        assert_eq!(enumerations.get(), 0, "no candidate list is built without an Intel adapter");
        assert_eq!(probe(Some(&[0x8086])), None);
        assert_eq!(enumerations.get(), 1);
        assert_eq!(probe(None), None);
        assert_eq!(enumerations.get(), 2, "an unproven inventory keeps the historical probe");
    }

    #[test]
    fn identity_selection_requires_exact_or_unique_pci_when_all_bdfs_missing() {
        let target = (0x8086, 0xe20b, 3, 0, 0);
        assert_eq!(select_legacy_identity(&[target], target.0, target.1, target.2, target.3, target.4).unwrap(), (0, false));
        assert_eq!(select_legacy_identity(&[(0x8086, 0x1234, 0, 0, 0), (0x8086, 0xe20b, 0, 0, 0)], target.0, target.1, 3, 0, 0).unwrap(), (1, true));
        assert!(select_legacy_identity(&[(0x8086, 0xe20b, 0, 0, 0); 2], target.0, target.1, 3, 0, 0).is_err());
        assert!(select_legacy_identity(&[(0x8086, 0xe20b, 0, 0, 0), (0x8086, 0x1234, 4, 0, 0)], target.0, target.1, 3, 0, 0).is_err());
        assert!(select_legacy_identity(&[(0x8086, 0x1234, 3, 0, 0)], target.0, target.1, 3, 0, 0).is_err());
        assert!(current_rows_unique(&[target], target, 0));
        assert!(!current_rows_unique(&[target, (0x8086, 0xe20b, 4, 0, 0)], target, 0));
        assert!(!current_rows_unique(&[target], target, 1));
    }

    #[test]
    fn a380_current_identity_witness_rejects_missing_duplicate_or_stale_rows() {
        let target = (0x8086, 0x56a5, 3, 0, 0);
        assert!(current_rows_unique(&[target], target, 0));
        assert!(!current_rows_unique(&[], target, 0));
        assert!(!current_rows_unique(&[(0x8086, 0x56a5, 0, 0, 0)], target, 0));
        assert!(!current_rows_unique(&[target, target], target, 0));
        assert!(!current_rows_unique(&[(0x8086, 0x56a5, 4, 0, 0)], target, 0));
        assert!(!current_rows_unique(&[target], target, 1));
    }

    struct Mock {
        power: f64, temp: f64,
        power_set: u32, temp_set: u32,
        power_read: Option<u32>, temp_read: Option<u32>,
        power_read_value: Option<f64>, temp_read_value: Option<f64>,
    }
    impl Default for Mock { fn default() -> Self { Self {
        power: 0.0, temp: 0.0, power_set: 0, temp_set: 0,
        power_read: None, temp_read: None, power_read_value: None, temp_read_value: None,
    } } }
    impl LegacyBackend for Mock {
        fn set_power_limit_mw(&mut self, _index: usize, milliwatts: f64) -> Result<(), u32> { if self.power_set != 0 { Err(self.power_set) } else { self.power = milliwatts / 1000.0; Ok(()) } }
        fn get_power_limit_w(&mut self, _index: usize) -> Result<f64, u32> {
            if let Some(result) = self.power_read { Err(result) } else { Ok(self.power_read_value.unwrap_or(self.power)) }
        }
        fn set_temp_limit_c(&mut self, _index: usize, celsius: f64) -> Result<(), u32> { if self.temp_set != 0 { Err(self.temp_set) } else { self.temp = celsius; Ok(()) } }
        fn get_temp_limit_c(&mut self, _index: usize) -> Result<f64, u32> {
            if let Some(result) = self.temp_read { Err(result) } else { Ok(self.temp_read_value.unwrap_or(self.temp)) }
        }
    }

    #[derive(Default)]
    struct RecordingPower {
        writes: Vec<(usize, f64)>, temp_writes: usize,
        read_back: f64, reject: bool,
    }
    impl LegacyBackend for RecordingPower {
        fn set_power_limit_mw(&mut self, index: usize, mw: f64) -> Result<(), u32> {
            self.writes.push((index, mw));
            if self.reject { Err(0x4400_0004) } else { Ok(()) }
        }
        fn get_power_limit_w(&mut self, _: usize) -> Result<f64, u32> { Ok(self.read_back) }
        fn set_temp_limit_c(&mut self, _: usize, _: f64) -> Result<(), u32> { self.temp_writes += 1; Ok(()) }
        fn get_temp_limit_c(&mut self, _: usize) -> Result<f64, u32> { Ok(90.0) }
    }
    #[test]
    fn legacy_power_fake_sends_one_exact_mw_write_and_reports_failure() {
        let mut good = RecordingPower { read_back: 250.0, ..Default::default() };
        assert_eq!(apply_extended_power(&mut good, 2, 250.0, 0)["ok"], true);
        assert_eq!(good.writes, [(2, 250_000.0)]);
        assert_eq!(good.temp_writes, 0);
        let mut refused = RecordingPower { reject: true, ..Default::default() };
        assert_eq!(apply_extended_power(&mut refused, 2, 250.0, 0)["ok"], false);
        assert_eq!(refused.writes, [(2, 250_000.0)]);
        assert_eq!(refused.temp_writes, 0);
        let mut mismatch = RecordingPower { read_back: 249.0, ..Default::default() };
        assert_eq!(apply_extended_power(&mut mismatch, 2, 250.0, 0)["ok"], false);
        assert_eq!(mismatch.writes, [(2, 250_000.0)]);
        assert_eq!(mismatch.temp_writes, 0);
    }

    #[test]
    fn existing_generic_legacy_path_keeps_its_non_a380_floor() {
        // This legacy function has no device argument. A later A380 path must
        // not relax the shared floor for existing non-A380 users.
        let mut legacy = RecordingPower { read_back: 105.0, ..Default::default() };
        assert_eq!(apply_extended_power(&mut legacy, 0, 66.0, 0)["ok"], true);
        assert_eq!(legacy.writes, [(0, 105_000.0)]);
        assert_eq!(legacy.temp_writes, 0);
    }

    #[derive(Default)]
    struct A380PowerFake {
        writes: Vec<(usize, f64)>,
        reads: std::collections::VecDeque<Result<f64, u32>>,
        set_result: u32,
        temp_writes: usize,
    }
    impl LegacyBackend for A380PowerFake {
        fn set_power_limit_mw(&mut self, index: usize, milliwatts: f64) -> Result<(), u32> {
            self.writes.push((index, milliwatts));
            if self.set_result == 0 { Ok(()) } else { Err(self.set_result) }
        }
        fn get_power_limit_w(&mut self, _: usize) -> Result<f64, u32> {
            self.reads.pop_front().unwrap_or(Err(0x4000_0006))
        }
        fn set_temp_limit_c(&mut self, _: usize, _: f64) -> Result<(), u32> {
            self.temp_writes += 1; Ok(())
        }
        fn get_temp_limit_c(&mut self, _: usize) -> Result<f64, u32> {
            self.temp_writes += 1; Ok(90.0)
        }
    }
    fn a380_fake(before: Result<f64, u32>, after: Option<Result<f64, u32>>, set_result: u32) -> A380PowerFake {
        let mut reads = std::collections::VecDeque::from(vec![before]);
        if let Some(after) = after { reads.push_back(after); }
        A380PowerFake { reads, set_result, ..Default::default() }
    }

    #[test]
    fn a380_exact_v1_writes_once_in_mw_without_the_shared_floor() {
        for watts in [44.0, 66.0, 67.0, 75.0] {
            let mut fake = a380_fake(Ok(21.0), Some(Ok(watts)), 0);
            let result = apply_a380_exact_power(&mut fake, 2, watts, 21.0, 1.0, 0);
            assert_eq!(result["ok"], true, "{watts}: {result}");
            assert_eq!(result["readBackEqual"], true);
            assert_eq!(result["sustainedOnly"], true);
            assert_eq!(result["pl2Verified"], false);
            assert_eq!(fake.writes, [(2, watts * 1000.0)], "one exact V1 write in mW");
            assert_eq!(fake.temp_writes, 0, "no temperature/PL2 companion");
        }
        // A two-watt grid anchored at 21 W is valid.
        let mut anchored = a380_fake(Ok(21.0), Some(Ok(45.0)), 0);
        let result = apply_a380_exact_power(&mut anchored, 0, 45.0, 21.0, 2.0, 0);
        assert_eq!(result["ok"], true);
        assert_eq!(anchored.writes, [(0, 45_000.0)]);
    }

    #[test]
    fn a380_exact_v1_refuses_invalid_targets_before_any_backend_call() {
        let cases = [(0.0, 21.0, 1.0), (-1.0, 21.0, 1.0), (f64::NAN, 21.0, 1.0),
            (f64::INFINITY, 21.0, 1.0), (76.0, 21.0, 1.0), (20.0, 21.0, 1.0),
            (44.5, 21.0, 1.0), (44.0, 0.0, 1.0), (44.0, 21.0, 0.0)];
        for (target, min, step) in cases {
            let mut fake = a380_fake(Ok(21.0), Some(Ok(target)), 0);
            let result = apply_a380_exact_power(&mut fake, 0, target, min, step, 0);
            assert_eq!(result["ok"], false, "{target}/{min}/{step}");
            assert!(fake.writes.is_empty(), "no setter for {target}/{min}/{step}");
            assert_eq!(fake.reads.len(), 2, "no before-image read for a rejected target");
        }
        let mut unrepresentable = a380_fake(Ok(21.0), Some(Ok(21.0002)), 0);
        let result = apply_a380_exact_power(&mut unrepresentable, 0, 21.0002, 21.0001, 0.0001, 0);
        assert_eq!(result["errorCode"], "invalid-argument");
        assert!(unrepresentable.writes.is_empty());
    }

    #[test]
    fn a380_exact_v1_keeps_before_image_and_never_writes_twice_on_failure() {
        let mut refusal = a380_fake(Ok(21.0), None, 0x4400_0004);
        let result = apply_a380_exact_power(&mut refusal, 0, 44.0, 21.0, 1.0, 0);
        assert_eq!(result["ok"], false);
        assert_eq!(result["beforeW"], 21.0);
        assert_eq!(refusal.writes, [(0, 44_000.0)]);

        for read_back in [105.0, 43.0, 44.5] {
            let mut mismatch = a380_fake(Ok(21.0), Some(Ok(read_back)), 0);
            let result = apply_a380_exact_power(&mut mismatch, 0, 44.0, 21.0, 1.0, 0);
            assert_eq!(result["ok"], false, "read-back {read_back}");
            assert_eq!(result["readBackEqual"], false);
            assert_eq!(result["readBackValue"], read_back);
            assert_eq!(result["stateMayHaveChanged"], true);
            assert_eq!(result["rollback"]["attempted"], false);
            assert_eq!(mismatch.writes, [(0, 44_000.0)], "no second write after mismatch");
        }

        let mut stale = a380_fake(Err(0x4000_0006), None, 0);
        let result = apply_a380_exact_power(&mut stale, 0, 44.0, 21.0, 1.0, 0);
        assert_eq!(result["errorCode"], "stale-state");
        assert!(stale.writes.is_empty());

        let mut unreadable = a380_fake(Ok(21.0), Some(Err(0x4000_0006)), 0);
        let result = apply_a380_exact_power(&mut unreadable, 0, 44.0, 21.0, 1.0, 0);
        assert_eq!(result["errorCode"], "cleanup-pending");
        assert_eq!(result["stateMayHaveChanged"], true);
        assert_eq!(unreadable.writes, [(0, 44_000.0)], "no cleanup write");
    }

    #[test]
    fn extended_power_clamps_and_verifies() {
        let mut mock = Mock::default();
        assert_eq!(apply_extended_power(&mut mock, 0, 400.0, 0)["ok"], true);
        assert_eq!(mock.power, 315.0);
        let mut refused = Mock { power_set: 0x4400_0004, ..Mock::default() };
        assert_eq!(apply_extended_power(&mut refused, 0, 250.0, 0)["errorCode"], "out-of-range");
        let mut mismatch = Mock::default();
        mismatch.power_read = Some(0x4000_0006);
        assert_eq!(apply_extended_power(&mut mismatch, 0, 250.0, 0)["ok"], false);
    }

    #[test]
    fn extended_temp_verifies_an_authoritative_read_back() {
        let mut mock = Mock::default();
        assert_eq!(apply_extended_temp(&mut mock, 0, 115.0, 0)["ok"], true);
        assert_eq!(mock.temp, 115.0);
        let mut refused = Mock { temp_set: 0x4000_000b, ..Mock::default() };
        assert_eq!(apply_extended_temp(&mut refused, 0, 110.0, 0)["errorCode"], "out-of-range");
    }

    #[test]
    fn extended_temp_sentinel_readback_is_unverified_not_accepted() {
        // The bundled Alchemist getter reports the stock 90 C sentinel after an
        // accepted extended write. That is not a verified apply: never report
        // ok:true and never echo the requested degree value back as a read-back.
        let mut sentinel = Mock { temp_read_value: Some(90.0), ..Mock::default() };
        let result = apply_extended_temp(&mut sentinel, 0, 110.0, 0);
        assert_eq!(result["ok"], false);
        assert_eq!(result["errorCode"], "readback-unverified");
        assert_eq!(result["readBackEqual"], false);
        assert_eq!(result["readBackUnavailable"], true);
        assert_eq!(result["verification"], "unverified");
        assert_eq!(result["readBackSentinel"], 90.0);
        assert_eq!(result["readBackValue"], 90.0);
        assert_eq!(result["readBackSource"], "driver-sentinel");
        assert_eq!(result["stateMayHaveChanged"], true);
        assert!(result["message"].as_str().is_some_and(|message| message.contains("could not be verified")));
    }

    #[test]
    fn extended_temp_zero_sentinel_does_not_surface_a_read_back_value() {
        let mut zero = Mock { temp_read_value: Some(0.0), ..Mock::default() };
        let result = apply_extended_temp(&mut zero, 0, 110.0, 0);
        assert_eq!(result["ok"], false);
        assert_eq!(result["readBackSentinel"], 0.0);
        assert!(result.get("readBackValue").is_none(), "a zero sentinel must not become the current limit");
    }

    #[test]
    fn extended_temp_failed_getter_is_unverified() {
        let mut failure = Mock { temp_read: Some(0x4000_0006), ..Mock::default() };
        let result = apply_extended_temp(&mut failure, 0, 100.0, 0);
        assert_eq!(result["ok"], false);
        assert_eq!(result["errorCode"], "readback-unverified");
        assert_eq!(result["verification"], "unverified");
        assert_eq!(result["readBackUnavailable"], true);
        assert!(result.get("readBackValue").is_none());
        assert!(result["message"].as_str().is_some_and(|message| message.contains("0x40000006")));
    }
}
