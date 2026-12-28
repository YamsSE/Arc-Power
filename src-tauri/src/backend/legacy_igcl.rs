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

/// One-shot A380 exception writer. The caller has already proved the exact
/// PCI target, persisted Advanced/waiver policy, and raw min/max/step witness,
/// then revalidated those proofs under the apply gate. This function captures
/// the before-image, sends one exact V1 setter value, and performs one fresh
/// same-index getter; it never clamps, sleeps, retries or rolls back.
pub(crate) fn apply_a380_exception_power(
    backend: &mut dyn LegacyBackend,
    index: usize,
    watts: f64,
) -> Value {
    const POLICY_MAX_W: f64 = 75.0;
    if !watts.is_finite() || !(0.0..=POLICY_MAX_W).contains(&watts) {
        return json!({
            "ok": false, "errorCode": "out-of-range", "stage": "preflight",
            "readBackEqual": false,
            "message": format!("A380 V1 power request must be finite and at most {POLICY_MAX_W} W; no settings were written."),
        });
    }
    let before_image = match backend.get_power_limit_w(index) {
        Ok(value) if value.is_finite() => value,
        Ok(_) => return json!({
            "ok": false, "errorCode": "readback-unverified", "stage": "before-image",
            "readBackEqual": false, "message": "The A380 power before-image was not finite; no settings were written.",
        }),
        Err(result) => return json!({
            "ok": false, "errorCode": igcl_error_code(result).unwrap_or("io-failed"),
            "stage": "before-image", "readBackEqual": false,
            "message": format!("The A380 power before-image could not be read (IGCL result 0x{result:08x}); no settings were written."),
        }),
    };
    if let Err(result) = backend.set_power_limit_mw(index, watts * 1000.0) {
        return json!({
            "ok": false, "errorCode": igcl_error_code(result).unwrap_or("io-failed"),
            "stage": "write", "readBackEqual": false, "stateMayHaveChanged": true,
            "message": format!("The A380 V1 power setter failed after a {before_image} W before-image (IGCL result 0x{result:08x}); driver state may have changed. Refresh before another apply."),
        });
    }
    match backend.get_power_limit_w(index) {
        Ok(read_back) if read_back.is_finite() && nearly_equal(read_back, watts, 1e-9) => json!({
            "ok": true, "readBackEqual": true, "readBackValue": read_back,
        }),
        Ok(read_back) => json!({
            "ok": false, "errorCode": "readback-unverified", "stage": "readback",
            "readBackEqual": false, "readBackValue": read_back, "stateMayHaveChanged": true,
            "message": format!("The A380 V1 power setter accepted {watts} W, but the same-target read-back returned {read_back} W; driver state may have changed. Refresh before another apply."),
        }),
        Err(result) => json!({
            "ok": false, "errorCode": igcl_error_code(result).unwrap_or("io-failed"),
            "stage": "readback", "readBackEqual": false, "stateMayHaveChanged": true,
            "message": format!("The A380 V1 power setter accepted {watts} W, but same-target read-back failed (IGCL result 0x{result:08x}); driver state may have changed. Refresh before another apply."),
        }),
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
    /// Refresh the complete V1 enumeration and bind the selected setter handle
    /// to the full PCI address observed from the selected V2 handle. Every V1
    /// row must answer ctlPciGetProperties; PCI-only or ordinal fallbacks are
    /// deliberately not representable here.
    pub(crate) fn refresh_unique_full_identity(
        &mut self,
        identity: &super::gpu_apply_identity::ApplyIdentity,
        expected_full: super::igcl_read_only::FullPciAddress,
    ) -> Result<usize, String> {
        let observations = self.complete_observations()?;
        select_legacy_full_identity(&observations, true, identity, expected_full)
    }

    /// Complete legacy enumeration plus one ctlPciGetProperties query per
    /// enumerated handle. Any incomplete enumeration or failed query is an
    /// error; a row is never synthesized from a zeroed v0 BDF.
    pub(crate) fn complete_observations(&mut self) -> Result<Vec<LegacyPciObservation>, String> {
        let adapters = self.session.enumerate_adapters_complete().map_err(|error| error.to_string())?;
        self.adapters = adapters;
        self.adapters.iter().map(|adapter| {
            let address = self.session.pci_address(adapter.index).map_err(|error| error.to_string())?;
            Ok(LegacyPciObservation {
                pci_vendor_id: adapter.pci_vendor_id,
                pci_device_id: adapter.pci_device_id,
                address: Some(address),
                luid: adapter.luid.clone(),
            })
        }).collect()
    }
    pub fn supports_power(&self) -> bool { self.session.legacy_supports_power() }
    pub fn supports_temp(&self) -> bool { self.session.legacy_supports_temp() }
    pub fn apply_waiver(&self, index: usize) -> Result<(), String> {
        self.session.apply_waiver(index).map_err(|error| error.to_string())
    }
}

/// One row from a complete legacy enumeration plus its same-handle full PCI query.
/// None represents an absent export, malformed layout, or failed query; none
/// of those states is eligible for the A380 exception.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LegacyPciObservation {
    pub(crate) pci_vendor_id: u32,
    pub(crate) pci_device_id: u32,
    pub(crate) address: Option<super::igcl_read_only::FullPciAddress>,
    pub(crate) luid: Option<String>,
}

/// Resolve one setter index only from a complete, fully queried enumeration
/// and an exact unique vendor/device/domain/bus/device/function match. LUID is
/// checked only after that BDF match and can never select among duplicates.
pub(crate) fn select_legacy_full_identity(
    rows: &[LegacyPciObservation],
    enumeration_complete: bool,
    expected: &super::gpu_apply_identity::ApplyIdentity,
    expected_full: super::igcl_read_only::FullPciAddress,
) -> Result<usize, String> {
    if !enumeration_complete || rows.is_empty() {
        return Err("legacy IGCL adapter enumeration is incomplete".into());
    }
    if !expected_full.matches_apply_identity(expected) {
        return Err("expected full PCI address does not match the selected ApplyIdentity".into());
    }
    if rows.iter().any(|row| row.address.is_none()) {
        return Err("ctlPciGetProperties was unavailable or failed for a legacy adapter".into());
    }
    // The selected ApplyIdentity carries no PCI domain, so a vendor/device/BDF
    // tuple that appears in more than one domain is ambiguous even when the
    // driver's full-address query would name one of them.
    let same_bdf = rows.iter().filter(|row| {
        row.pci_vendor_id == expected.vendor
            && row.pci_device_id == expected.device
            && row.address.is_some_and(|address| address.matches_apply_identity(expected))
    }).count();
    if same_bdf > 1 {
        return Err("legacy IGCL PCI identity is ambiguous across domains".into());
    }
    let matching: Vec<_> = rows.iter().enumerate().filter(|(_, row)| {
        row.pci_vendor_id == expected.vendor
            && row.pci_device_id == expected.device
            && row.address == Some(expected_full)
    }).collect();
    if matching.len() != 1 {
        return Err(if matching.is_empty() {
            "legacy IGCL has no exact full PCI identity match".into()
        } else {
            "legacy IGCL full PCI identity is ambiguous".into()
        });
    }
    let (index, row) = matching[0];
    if expected.luid.as_ref().is_some_and(|expected_luid| {
        row.luid.as_ref().is_some_and(|current_luid| current_luid != expected_luid)
    }) {
        return Err("legacy IGCL LUID corroboration changed for the exact PCI identity".into());
    }
    Ok(index)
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
            candidates.push(root.join("resources/app.asar.unpacked/src/main/backend/igcl2023/IntelControlLib.dll"));
        }
    }
    candidates.push(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
        .join("src-tauri/resources/igcl2023/IntelControlLib.dll"));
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
    fn a380_bus9_exact_legacy_bdf_is_accepted_but_missing_ambiguous_or_mismatched_identity_is_not() {
        let identity = super::super::gpu_apply_identity::ApplyIdentity {
            device_key: "pci:0x00008086:0x000056a5@9:0.0".into(),
            vendor: 0x8086, device: 0x56a5, bus: 9, slot: 0, function: 0, luid: None,
        };
        let exact = [(0x8086, 0x56a5, 9, 0, 0)];
        assert_eq!(select_legacy_identity(&exact, 0x8086, 0x56a5, 9, 0, 0), Ok((0, false)),
            "the reported unique exact PCI/BDF witness is valid without relying on ordinal 0");
        assert!(select_legacy_identity(&[(0x8086, 0x56a5, 8, 0, 0)], 0x8086, 0x56a5, 9, 0, 0).is_err(),
            "same PCI ids at a different BDF must not be used");
        assert!(select_legacy_identity(&[exact[0], exact[0]], 0x8086, 0x56a5, 9, 0, 0).is_err(),
            "duplicate exact rows are ambiguous");
        let (index, pci_fallback) = select_legacy_identity(&[(0x8086, 0x56a5, 0, 0, 0)],
            0x8086, 0x56a5, 9, 0, 0).unwrap();
        assert_eq!(index, 0);
        assert!(pci_fallback, "missing BDF is only a fallback witness and the A380 exception rejects it");
        assert_eq!(identity.device, 0x56a5);
    }

    #[test]
    fn a380_full_domain_resolver_never_uses_ordinal_luid_or_pci_only_to_select() {
        use super::super::igcl_read_only::FullPciAddress;
        let identity = super::super::gpu_apply_identity::ApplyIdentity {
            device_key: "pci:0x00008086:0x000056a5@9:0.0".into(),
            vendor: 0x8086, device: 0x56a5, bus: 9, slot: 0, function: 0,
            luid: Some("luid-target".into()),
        };
        let full = FullPciAddress::from_fields(0x1234, 9, 0, 0).unwrap();
        let observation = |domain, luid: Option<&str>| LegacyPciObservation {
            pci_vendor_id:0x8086, pci_device_id:0x56a5,
            address:Some(FullPciAddress::from_fields(domain, 9, 0, 0).unwrap()),
            luid:luid.map(str::to_owned),
        };
        let across_domains = vec![observation(0, Some("luid-other")), observation(0x1234, Some("luid-target"))];
        assert!(select_legacy_full_identity(&across_domains, true, &identity, full).is_err(),
            "a duplicate PCI/BDF tuple across domains is ambiguous for the domain-less ApplyIdentity");
        assert_eq!(select_legacy_full_identity(&[observation(0x1234, Some("luid-target"))], true, &identity, full).unwrap(), 0);
        assert!(select_legacy_full_identity(&across_domains, false, &identity, full).is_err(),
            "an incomplete enumeration is never a uniqueness proof");
        assert!(select_legacy_full_identity(&[LegacyPciObservation {
            pci_vendor_id:0x8086, pci_device_id:0x56a5, address:None, luid:None,
        }], true, &identity, full).is_err(), "missing API/query evidence fails closed");
        assert!(select_legacy_full_identity(&[observation(0, Some("luid-target"))], true, &identity, full).is_err(),
            "matching LUID cannot replace the expected domain");
        assert!(select_legacy_full_identity(&[observation(0x1234, Some("changed-luid"))], true, &identity, full).is_err(),
            "a conflicting LUID corroboration fails after exact BDF match");
        let duplicate = [observation(0x1234, Some("luid-target")), observation(0x1234, Some("luid-other"))];
        assert!(select_legacy_full_identity(&duplicate, true, &identity, full).is_err(),
            "LUID never disambiguates duplicate exact PCI addresses");
        let wrong_device = [LegacyPciObservation { pci_vendor_id:0x8086, pci_device_id:0x56a1,
            address:Some(full), luid:Some("luid-target".into()) }];
        assert!(select_legacy_full_identity(&wrong_device, true, &identity, full).is_err());
        let wrong_expected = FullPciAddress::from_fields(0x1234, 8, 0, 0).unwrap();
        assert!(select_legacy_full_identity(&[observation(0x1234, Some("luid-target"))], true, &identity, wrong_expected).is_err(),
            "the full proof must agree with the selected ApplyIdentity BDF");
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

    #[derive(Default)]
    struct ExactPowerMock {
        power: f64,
        reads: Vec<Result<f64, u32>>,
        set_result: Option<u32>,
        set_values: Vec<f64>,
        calls: Vec<&'static str>,
    }
    impl LegacyBackend for ExactPowerMock {
        fn set_power_limit_mw(&mut self, _index: usize, milliwatts: f64) -> Result<(), u32> {
            self.calls.push("set");
            self.set_values.push(milliwatts);
            if let Some(result) = self.set_result { return Err(result); }
            self.power = milliwatts / 1000.0;
            Ok(())
        }
        fn get_power_limit_w(&mut self, _index: usize) -> Result<f64, u32> {
            self.calls.push("get");
            if self.reads.is_empty() { return Ok(self.power); }
            self.reads.remove(0)
        }
        fn set_temp_limit_c(&mut self, _index: usize, _celsius: f64) -> Result<(), u32> { unreachable!() }
        fn get_temp_limit_c(&mut self, _index: usize) -> Result<f64, u32> { unreachable!() }
    }

    #[test]
    fn a380_exception_power_captures_before_image_sets_exactly_once_and_reads_back() {
        let mut fake = ExactPowerMock { power: 43.0, reads: vec![Ok(43.0), Ok(75.0)], ..ExactPowerMock::default() };
        let result = apply_a380_exception_power(&mut fake, 4, 75.0);
        assert_eq!(result["ok"], true);
        assert_eq!(result["readBackEqual"], true);
        assert_eq!(result["readBackValue"], 75.0);
        assert_eq!(fake.calls, ["get", "set", "get"], "capture before-image, one setter, independent same-target readback");
        assert_eq!(fake.set_values, [75_000.0], "the exact W request is converted once to mW");
    }

    #[test]
    fn a380_exception_power_reports_uncertain_setter_and_readback_failures_without_retry_or_rollback() {
        let mut setter_error = ExactPowerMock {
            power: 43.0, reads: vec![Ok(43.0)], set_result: Some(0x4000_0006), ..ExactPowerMock::default()
        };
        let result = apply_a380_exception_power(&mut setter_error, 4, 75.0);
        assert_eq!(result["ok"], false);
        assert_eq!(result["stateMayHaveChanged"], true);
        assert_eq!(setter_error.calls, ["get", "set"]);
        assert_eq!(setter_error.set_values, [75_000.0]);

        let mut readback_error = ExactPowerMock { power: 43.0, reads: vec![Ok(43.0), Err(0x4000_0006)], ..ExactPowerMock::default() };
        let result = apply_a380_exception_power(&mut readback_error, 4, 75.0);
        assert_eq!(result["ok"], false);
        assert_eq!(result["stateMayHaveChanged"], true);
        assert_eq!(readback_error.calls, ["get", "set", "get"]);
        assert_eq!(readback_error.set_values, [75_000.0], "there is no retry or rollback setter");

        let mut mismatch = ExactPowerMock { power: 43.0, reads: vec![Ok(43.0), Ok(74.0)], ..ExactPowerMock::default() };
        let result = apply_a380_exception_power(&mut mismatch, 4, 75.0);
        assert_eq!(result["ok"], false);
        assert_eq!(result["stateMayHaveChanged"], true);
        assert_eq!(mismatch.set_values, [75_000.0]);

        let mut before_error = ExactPowerMock { power: 43.0, reads: vec![Err(0x4000_0006)], ..ExactPowerMock::default() };
        let result = apply_a380_exception_power(&mut before_error, 4, 75.0);
        assert_eq!(result["ok"], false);
        assert_eq!(result["stage"], "before-image");
        assert_eq!(before_error.calls, ["get"], "no setter after a failed before-image");
        assert!(before_error.set_values.is_empty());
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
