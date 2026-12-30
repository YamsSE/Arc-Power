//! Bundled 2023 IGCL runtime core (V1 extended power/temperature).
//! Setters are isolated behind a trait so unit tests never touch hardware.
use super::gpu_apply::igcl_error_code;
use super::gpu_devices;
use super::gpu_units::{clamp_and_snap, nearly_equal, Range};
use super::igcl_read_only::{AdapterBdf, AdapterInfo, PciAddressObservation, ReadOnlyIgcl};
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
            "message": format!("A380 V1 power request must be finite and at most {POLICY_MAX_W} W. No settings were written."),
        });
    }
    let before_image = match backend.get_power_limit_w(index) {
        Ok(value) if value.is_finite() => value,
        Ok(_) => return json!({
            "ok": false, "errorCode": "readback-unverified", "stage": "before-image",
            "readBackEqual": false, "message": "The A380 power before-image was not finite. No settings were written.",
        }),
        Err(result) => return json!({
            "ok": false, "errorCode": igcl_error_code(result).unwrap_or("io-failed"),
            "stage": "before-image", "readBackEqual": false,
            "message": format!("The A380 power before-image could not be read (IGCL result 0x{result:08x}). No settings were written."),
        }),
    };
    if let Err(result) = backend.set_power_limit_mw(index, watts * 1000.0) {
        return json!({
            "ok": false, "errorCode": igcl_error_code(result).unwrap_or("io-failed"),
            "stage": "write", "readBackEqual": false, "stateMayHaveChanged": true,
            "message": format!("The A380 V1 power setter failed after a {before_image} W before-image (IGCL result 0x{result:08x}). Driver state may have changed. Refresh before another apply."),
        });
    }
    match backend.get_power_limit_w(index) {
        Ok(read_back) if read_back.is_finite() && nearly_equal(read_back, watts, 1e-9) => json!({
            "ok": true, "readBackEqual": true, "readBackValue": read_back,
        }),
        Ok(read_back) => json!({
            "ok": false, "errorCode": "readback-unverified", "stage": "readback",
            "readBackEqual": false, "readBackValue": read_back, "stateMayHaveChanged": true,
            "message": format!("The A380 V1 power setter accepted {watts} W, but the same-target read-back returned {read_back} W. Driver state may have changed. Refresh before another apply."),
        }),
        Err(result) => json!({
            "ok": false, "errorCode": igcl_error_code(result).unwrap_or("io-failed"),
            "stage": "readback", "readBackEqual": false, "stateMayHaveChanged": true,
            "message": format!("The A380 V1 power setter accepted {watts} W, but same-target read-back failed (IGCL result 0x{result:08x}). Driver state may have changed. Refresh before another apply."),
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
                    "extended temperature limit {} °C was accepted by the setter, but the bundled driver read-back reports {read_back} °C (its stock sentinel), so the limit could not be verified. It may or may not be applied. Refresh after the driver settles, then re-check this setting.",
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
                "extended temperature limit {} °C was accepted by the setter, but the driver read-back failed (0x{result:08x}), so the limit could not be verified. It may or may not be applied. Refresh after the driver settles, then re-check this setting.",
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
    /// error; a row is never synthesized from a zeroed v0 BDF. The legacy
    /// LUID probe stays off here.
    pub(crate) fn complete_observations(&mut self) -> Result<Vec<LegacyPciObservation>, String> {
        self.complete_observations_with_policy(LuidPolicy::NotRequested)
    }

    /// Complete legacy enumeration with the requested LUID policy. Production
    /// always passes `NotRequested` (the default-off probe); only the
    /// read-only diagnostic requests the probe. Other native/query failures
    /// still abort, while `ERROR_UNSUPPORTED_FEATURE` is preserved as a
    /// categorical row answer.
    pub(crate) fn complete_observations_with_policy(
        &mut self,
        luid_policy: LuidPolicy,
    ) -> Result<Vec<LegacyPciObservation>, String> {
        let adapters = match luid_policy {
            LuidPolicy::NotRequested => self.session.enumerate_adapters_complete(),
            LuidPolicy::DiagnosticProbe => self.session.enumerate_adapters_complete_probing_luid(),
        }.map_err(|error| error.to_string())?;
        self.adapters = adapters;
        self.adapters.iter().map(|adapter| {
            let address = self.session.pci_address_probe(adapter.index)
                .map_err(|error| error.to_string())?;
            let luid = super::gpu_devices::canonical_luid(adapter.luid.as_deref());
            Ok(LegacyPciObservation {
                pci_vendor_id: adapter.pci_vendor_id,
                pci_device_id: adapter.pci_device_id,
                address,
                luid,
            })
        }).collect()
    }

    /// Diagnostic scan: one complete legacy enumeration plus one
    /// same-handle PCI probe. Every handle is reported with a categorical
    /// PCI status class (including a local/other failure as `Error`) instead
    /// of aborting the whole scan. No waiver or setter runs.
    pub(crate) fn diagnostic_scan(&mut self, luid_policy: LuidPolicy) -> LegacyDiagnosticScan {
        let adapters = match luid_policy {
            LuidPolicy::NotRequested => self.session.enumerate_adapters_complete(),
            LuidPolicy::DiagnosticProbe => self.session.enumerate_adapters_complete_probing_luid(),
        };
        let adapters = match adapters {
            Ok(adapters) => adapters,
            Err(_) => return LegacyDiagnosticScan {
                observations: Vec::new(), statuses: Vec::new(), complete: false,
            },
        };
        self.adapters = adapters;
        let mut observations = Vec::with_capacity(self.adapters.len());
        let mut statuses = Vec::with_capacity(self.adapters.len());
        for adapter in &self.adapters {
            let (address, status) = match self.session.pci_address_probe(adapter.index) {
                Ok(PciAddressObservation::Known(address)) => {
                    (PciAddressObservation::Known(address), PciStatusClass::Known)
                }
                Ok(PciAddressObservation::Unsupported) => {
                    (PciAddressObservation::Unsupported, PciStatusClass::Unsupported)
                }
                Err(_) => (PciAddressObservation::Unsupported, PciStatusClass::Error),
            };
            observations.push(LegacyPciObservation {
                pci_vendor_id: adapter.pci_vendor_id,
                pci_device_id: adapter.pci_device_id,
                address,
                luid: super::gpu_devices::canonical_luid(adapter.luid.as_deref()),
            });
            statuses.push(status);
        }
        LegacyDiagnosticScan { observations, statuses, complete: true }
    }
    pub fn supports_power(&self) -> bool { self.session.legacy_supports_power() }
    pub fn supports_temp(&self) -> bool { self.session.legacy_supports_temp() }
    pub fn apply_waiver(&self, index: usize) -> Result<(), String> {
        self.session.apply_waiver(index).map_err(|error| error.to_string())
    }
}

/// Production requests no V1 LUID probe; the read-only diagnostic may request
/// it. In either case LUID evidence only corroborates and never selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum LuidPolicy {
    #[default]
    NotRequested,
    DiagnosticProbe,
}

/// Categorical PCI query status for the diagnostic report. Raw native status
/// values, vendor/device ids, BDFs and LUIDs never appear in the report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PciStatusClass { Known, Unsupported, Error }

impl PciStatusClass {
    pub(crate) fn as_str(self) -> &'static str {
        match self { Self::Known => "known", Self::Unsupported => "unsupported", Self::Error => "error" }
    }
}

/// Result of one diagnostic legacy scan. `statuses` runs parallel to
/// `observations` and classifies each handle without exposing raw values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LegacyDiagnosticScan {
    pub(crate) observations: Vec<LegacyPciObservation>,
    pub(crate) statuses: Vec<PciStatusClass>,
    pub(crate) complete: bool,
}

/// One row from a complete legacy enumeration plus its same-handle full PCI
/// observation. `Unsupported` is the categorical answer when the driver
/// returns ERROR_UNSUPPORTED_FEATURE; an absent export, malformed layout or
/// any other failed query aborts enumeration and is never represented here.
/// The legacy BDF is deliberately ignored as identity evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LegacyPciObservation {
    pub(crate) pci_vendor_id: u32,
    pub(crate) pci_device_id: u32,
    pub(crate) address: PciAddressObservation,
    pub(crate) luid: Option<String>,
}

/// One V2 inventory row: vendor/device, optional BDF (a zeroed adapter_bdf is
/// unavailable) and optional canonical LUID for diagnostics only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct V2PciObservation {
    pub(crate) pci_vendor_id: u32,
    pub(crate) pci_device_id: u32,
    pub(crate) bdf: Option<AdapterBdf>,
    pub(crate) luid: Option<String>,
}

/// V2 target probe outcome plus the complete V2 inventory rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct V2PciEvidence {
    pub(crate) target: PciAddressObservation,
    pub(crate) rows: Vec<V2PciObservation>,
}

/// Optional SetupAPI evidence. `Unavailable` is allowed; a complete snapshot
/// must prove exactly one devnode at the target BDF, or it disagrees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PnpEvidence {
    Unavailable,
    Complete { target_bdf_matches: usize },
}

/// The accepted A380 V1 identity proof. `Full` comes from the preserved V2
/// full-domain witness and the complete all-known V1 full-domain proof;
/// `Count` is the approved fallback for a unique target V1 handle whose PCI
/// query answers ERROR_UNSUPPORTED_FEATURE.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum A380IdentityProof {
    Full { index: usize, full: super::igcl_read_only::FullPciAddress },
    Count { index: usize, full: super::igcl_read_only::FullPciAddress },
}

impl A380IdentityProof {
    pub(crate) fn index(self) -> usize {
        match self { Self::Full { index, .. } | Self::Count { index, .. } => index }
    }

    pub(crate) fn full(self) -> super::igcl_read_only::FullPciAddress {
        match self { Self::Full { full, .. } | Self::Count { full, .. } => full }
    }

    pub(crate) fn basis(self) -> &'static str {
        match self { Self::Full { .. } => "full", Self::Count { .. } => "count" }
    }

    /// Two resolutions match when they use the same proof basis and the same
    /// V2 full-domain address. The enumerated V1 index may move (rebound) and
    /// is compared separately by the caller.
    pub(crate) fn same_proof(self, other: Self) -> bool {
        self.basis() == other.basis() && self.full() == other.full()
    }
}

/// Categorical refusal stage. The strings are the diagnostic vocabulary and
/// never use raw ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum A380RefusalStage { V2Pci, V1Pci, V1Fallback }

impl A380RefusalStage {
    pub(crate) fn as_str(self) -> &'static str {
        match self { Self::V2Pci => "v2-pci", Self::V1Pci => "v1-pci", Self::V1Fallback => "v1-fallback" }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct A380IdentityRefusal {
    pub(crate) stage: A380RefusalStage,
    pub(crate) message: String,
}

fn refusal(stage: A380RefusalStage, message: impl Into<String>) -> Result<A380IdentityProof, A380IdentityRefusal> {
    Err(A380IdentityRefusal { stage, message: message.into() })
}

fn bdf_matches_apply_identity(address: super::igcl_read_only::FullPciAddress,
    expected: &super::gpu_apply_identity::ApplyIdentity) -> bool {
    address.matches_apply_identity(expected)
}

fn validate_v1_luid_evidence(
    expected: &super::gpu_apply_identity::ApplyIdentity,
    rows: &[LegacyPciObservation],
    target_rows: &[usize],
    selected: usize,
) -> Result<(), String> {
    if !rows.iter().any(|row| row.luid.is_some()) { return Ok(()); }
    let Some(expected_luid) = expected.luid.as_deref() else {
        return Err("V1 LUID evidence is present without a unique match".into());
    };
    if target_rows.iter().any(|index| rows[*index].luid.is_none()) {
        return Err("V1 LUID evidence is incomplete".into());
    }
    let matching = rows.iter().enumerate()
        .filter(|(_, row)| row.luid.as_deref() == Some(expected_luid))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    if matching != [selected] {
        return Err("V1 LUID evidence is not a unique match".into());
    }
    if target_rows.iter().any(|index| rows[*index].luid.as_deref() != Some(expected_luid)) {
        return Err("V1 LUID evidence conflicts with the target".into());
    }
    Ok(())
}

/// Pure A380 identity resolver. It returns the accepted Full or Count proof,
/// or a categorical refusal with its stage, and never selects by LUID, BDF
/// alone, ordinal, name or subsystem. Production passes no LUID probe
/// (`LuidPolicy::NotRequested`); the diagnostic may pass `DiagnosticProbe`.
///
/// Rules, in order:
/// - the V2 target full-domain probe must be Known and match ApplyIdentity;
/// - any known V2 row whose BDF matches the target BDF (any vendor/device)
///   is a conflict unless it is the single target vendor/device row;
/// - when every target vendor/device V1 row answers, the all-known strong
///   sub-resolver runs first (different-vendor unknown rows never block it);
/// - any other known V1 address matching the target BDF (any vendor/device
///   and any domain) is a conflict;
/// - fallback requires a unique target vendor/device V1 handle answering
///   Unsupported, no V1 LUID observed, V2 target uniqueness at the expected
///   BDF with no unknown-BDF target row, and agreeing SetupAPI uniqueness.
pub(crate) fn resolve_a380_identity(
    expected: &super::gpu_apply_identity::ApplyIdentity,
    v2: &V2PciEvidence,
    v1_rows: &[LegacyPciObservation],
    enumeration_complete: bool,
    pnp: Option<PnpEvidence>,
    luid_policy: LuidPolicy,
) -> Result<A380IdentityProof, A380IdentityRefusal> {
    let _ = luid_policy;
    let full = match v2.target {
        PciAddressObservation::Known(full) => full,
        PciAddressObservation::Unsupported => {
            return refusal(A380RefusalStage::V2Pci,
                "ctlPciGetProperties does not support the V2 target");
        }
    };
    if !full.matches_apply_identity(expected) {
        return refusal(A380RefusalStage::V2Pci,
            "ctlPciGetProperties did not match the selected A380 ApplyIdentity");
    }
    let target_bdf = (expected.bus, expected.slot, expected.function);
    let row_bdf = |bdf: AdapterBdf| (u32::from(bdf.bus), u32::from(bdf.device), u32::from(bdf.function));
    let mut v2_at_target_bdf = 0usize;
    for row in &v2.rows {
        if let Some(bdf) = row.bdf {
            if row_bdf(bdf) == target_bdf {
                v2_at_target_bdf += 1;
                if row.pci_vendor_id != expected.vendor || row.pci_device_id != expected.device {
                    return refusal(A380RefusalStage::V2Pci,
                        "V2 PCI address conflicts with the target BDF");
                }
            }
        }
    }
    if v2_at_target_bdf > 1 {
        return refusal(A380RefusalStage::V2Pci,
            "V2 PCI address conflicts with the target BDF");
    }

    let target_rows = v1_rows.iter().enumerate()
        .filter(|(_, row)| row.pci_vendor_id == expected.vendor && row.pci_device_id == expected.device)
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let target_all_known = !target_rows.is_empty() && target_rows.iter().all(|index| {
        matches!(v1_rows[*index].address, PciAddressObservation::Known(_))
    });

    if target_all_known {
        // Drop only unknown rows that are not target vendor/device rows; they
        // never block the all-known strong sub-resolver. Keep a map back to
        // the original enumeration indices so the setter handle never shifts.
        let mut kept_rows = Vec::with_capacity(v1_rows.len());
        let mut original_indices = Vec::with_capacity(v1_rows.len());
        for (index, row) in v1_rows.iter().enumerate() {
            if matches!(row.address, PciAddressObservation::Known(_)) {
                kept_rows.push(row.clone());
                original_indices.push(index);
            }
        }
        let kept_index = match select_legacy_full_identity(
            &kept_rows, enumeration_complete, expected, full,
        ) {
            Ok(index) => index,
            Err(message) => return refusal(A380RefusalStage::V1Pci, message),
        };
        let index = *original_indices.get(kept_index).unwrap_or(&kept_index);
        for (other, row) in v1_rows.iter().enumerate() {
            if other == index { continue; }
            if let PciAddressObservation::Known(address) = row.address {
                if bdf_matches_apply_identity(address, expected) {
                    return refusal(A380RefusalStage::V1Pci,
                        "legacy IGCL PCI address conflicts with another known adapter");
                }
            }
        }
        if let Err(message) = validate_v1_luid_evidence(expected, v1_rows, &target_rows, index) {
            return refusal(A380RefusalStage::V1Pci, message);
        }
        return Ok(A380IdentityProof::Full { index, full });
    }

    // A known target V1 address that mismatches the V2 full address or the
    // ApplyIdentity BDF refuses with no fallback.
    for index in &target_rows {
        if let PciAddressObservation::Known(address) = v1_rows[*index].address {
            if address != full || !address.matches_apply_identity(expected) {
                return refusal(A380RefusalStage::V1Pci,
                    "legacy IGCL has no exact full PCI identity match");
            }
        }
    }
    // Any other known V1 address matching the target BDF (any vendor/device
    // and any domain) is a conflict before any count fallback is considered.
    for row in v1_rows {
        if let PciAddressObservation::Known(address) = row.address {
            if address.matches_apply_identity(expected) {
                return refusal(A380RefusalStage::V1Pci,
                    "legacy IGCL PCI address conflicts with another known adapter");
            }
        }
    }
    if target_rows.len() != 1 {
        return refusal(A380RefusalStage::V1Fallback,
            "legacy IGCL target vendor/device handle is missing or ambiguous for the count fallback");
    }
    let index = target_rows[0];
    if v1_rows[index].address != PciAddressObservation::Unsupported {
        return refusal(A380RefusalStage::V1Pci,
            "legacy IGCL target address is not the unsupported answer required by the count fallback");
    }
    if !enumeration_complete {
        return refusal(A380RefusalStage::V1Fallback,
            "legacy IGCL adapter enumeration is incomplete");
    }
    if v1_rows.iter().any(|row| row.luid.is_some()) {
        return refusal(A380RefusalStage::V1Fallback,
            "V1 LUID evidence is present; the count fallback is not authorized");
    }
    let v2_target_rows = v2.rows.iter()
        .filter(|row| row.pci_vendor_id == expected.vendor && row.pci_device_id == expected.device)
        .collect::<Vec<_>>();
    let v2_at_expected = v2_target_rows.iter()
        .filter(|row| row.bdf.is_some_and(|bdf| row_bdf(bdf) == target_bdf))
        .count();
    if v2_at_expected != 1 {
        return refusal(A380RefusalStage::V1Fallback,
            "V2 target vendor/device is not unique at the expected BDF");
    }
    if v2_target_rows.iter().any(|row| row.bdf.is_none()) {
        return refusal(A380RefusalStage::V1Fallback,
            "another V2 target vendor/device adapter has an unknown BDF");
    }
    if let Some(PnpEvidence::Complete { target_bdf_matches }) = pnp {
        if target_bdf_matches != 1 {
            return refusal(A380RefusalStage::V1Fallback,
                "SetupAPI BDF uniqueness disagrees with the target");
        }
    }
    Ok(A380IdentityProof::Count { index, full })
}

/// Resolve one setter index only from a complete, fully queried enumeration
/// and an exact unique vendor/device/domain/bus/device/function match. LUID is
/// checked only after that BDF match and can never select among duplicates.
/// This stays the all-known strong sub-resolver: every row it receives must
/// answer `ctlPciGetProperties`.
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
    if rows.iter().any(|row| !matches!(row.address, PciAddressObservation::Known(_))) {
        return Err("ctlPciGetProperties was unavailable or failed for a legacy adapter".into());
    }
    // The selected ApplyIdentity carries no PCI domain, so a vendor/device/BDF
    // tuple that appears in more than one domain is ambiguous even when the
    // driver's full-address query would name one of them.
    let same_bdf = rows.iter().filter(|row| {
        row.pci_vendor_id == expected.vendor
            && row.pci_device_id == expected.device
            && matches!(row.address, PciAddressObservation::Known(address)
                if address.matches_apply_identity(expected))
    }).count();
    if same_bdf > 1 {
        return Err("legacy IGCL PCI identity is ambiguous across domains".into());
    }
    let matching: Vec<_> = rows.iter().enumerate().filter(|(_, row)| {
        row.pci_vendor_id == expected.vendor
            && row.pci_device_id == expected.device
            && row.address == PciAddressObservation::Known(expected_full)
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
            address:super::super::igcl_read_only::PciAddressObservation::Known(
                FullPciAddress::from_fields(domain, 9, 0, 0).unwrap()),
            luid:luid.map(str::to_owned),
        };
        let across_domains = vec![observation(0, Some("luid-other")), observation(0x1234, Some("luid-target"))];
        assert!(select_legacy_full_identity(&across_domains, true, &identity, full).is_err(),
            "a duplicate PCI/BDF tuple across domains is ambiguous for the domain-less ApplyIdentity");
        assert_eq!(select_legacy_full_identity(&[observation(0x1234, Some("luid-target"))], true, &identity, full).unwrap(), 0);
        assert!(select_legacy_full_identity(&across_domains, false, &identity, full).is_err(),
            "an incomplete enumeration is never a uniqueness proof");
        assert!(select_legacy_full_identity(&[LegacyPciObservation {
            pci_vendor_id:0x8086, pci_device_id:0x56a5,
            address:super::super::igcl_read_only::PciAddressObservation::Unsupported,
            luid:None,
        }], true, &identity, full).is_err(), "missing API/query evidence fails closed");
        assert!(select_legacy_full_identity(&[observation(0, Some("luid-target"))], true, &identity, full).is_err(),
            "matching LUID cannot replace the expected domain");
        assert!(select_legacy_full_identity(&[observation(0x1234, Some("changed-luid"))], true, &identity, full).is_err(),
            "a conflicting LUID corroboration fails after exact BDF match");
        let duplicate = [observation(0x1234, Some("luid-target")), observation(0x1234, Some("luid-other"))];
        assert!(select_legacy_full_identity(&duplicate, true, &identity, full).is_err(),
            "LUID never disambiguates duplicate exact PCI addresses");
        let wrong_device = [LegacyPciObservation { pci_vendor_id:0x8086, pci_device_id:0x56a1,
            address:super::super::igcl_read_only::PciAddressObservation::Known(full),
            luid:Some("luid-target".into()) }];
        assert!(select_legacy_full_identity(&wrong_device, true, &identity, full).is_err());
        let wrong_expected = FullPciAddress::from_fields(0x1234, 8, 0, 0).unwrap();
        assert!(select_legacy_full_identity(&[observation(0x1234, Some("luid-target"))], true, &identity, wrong_expected).is_err(),
            "the full proof must agree with the selected ApplyIdentity BDF");
    }

    fn resolver_identity(luid: Option<&str>) -> super::super::gpu_apply_identity::ApplyIdentity {
        super::super::gpu_apply_identity::ApplyIdentity {
            device_key: "pci:0x00008086:0x000056a5@9:0.0".into(),
            vendor: 0x8086, device: 0x56a5, bus: 9, slot: 0, function: 0,
            luid: luid.map(str::to_owned),
        }
    }

    fn resolver_full(domain: u32) -> super::super::igcl_read_only::FullPciAddress {
        super::super::igcl_read_only::FullPciAddress::from_fields(domain, 9, 0, 0).unwrap()
    }

    fn resolver_v1(vendor: u32, device: u32,
        address: super::super::igcl_read_only::PciAddressObservation, luid: Option<&str>,
    ) -> LegacyPciObservation {
        LegacyPciObservation { pci_vendor_id: vendor, pci_device_id: device, address,
            luid: luid.map(str::to_owned) }
    }

    fn resolver_v2_row(vendor: u32, device: u32, bdf: Option<AdapterBdf>, luid: Option<&str>) -> V2PciObservation {
        V2PciObservation { pci_vendor_id: vendor, pci_device_id: device, bdf,
            luid: luid.map(str::to_owned) }
    }

    fn resolver_bdf() -> AdapterBdf { AdapterBdf { bus: 9, device: 0, function: 0 } }

    fn resolver_v2(domain: u32) -> V2PciEvidence {
        V2PciEvidence {
            target: PciAddressObservation::Known(resolver_full(domain)),
            rows: vec![resolver_v2_row(0x8086, 0x56a5, Some(resolver_bdf()), None)],
        }
    }

    #[test]
    fn a380_resolver_strong_path_ignores_different_vendor_unknown_rows_and_keeps_messages() {
        use super::super::igcl_read_only::PciAddressObservation;
        let expected = resolver_identity(None);
        let v2 = resolver_v2(0x1234);
        let rows = vec![
            resolver_v1(0x1002, 0x7550, PciAddressObservation::Unsupported, None),
            resolver_v1(0x8086, 0x56a5, PciAddressObservation::Known(resolver_full(0x1234)), None),
        ];
        let proof = resolve_a380_identity(&expected, &v2, &rows, true, None, LuidPolicy::NotRequested).unwrap();
        assert_eq!(proof, A380IdentityProof::Full { index: 1, full: resolver_full(0x1234) });
        assert_eq!(proof.basis(), "full");

        // Ambiguity across domains keeps the existing strong sub-resolver
        // message and never falls back to Count.
        let across = vec![
            resolver_v1(0x8086, 0x56a5, PciAddressObservation::Known(resolver_full(0x1234)), None),
            resolver_v1(0x8086, 0x56a5, PciAddressObservation::Known(resolver_full(0x4321)), None),
        ];
        let refusal = resolve_a380_identity(&expected, &v2, &across, true, None, LuidPolicy::NotRequested).unwrap_err();
        assert_eq!(refusal.stage, A380RefusalStage::V1Pci);
        assert_eq!(refusal.message, "legacy IGCL PCI identity is ambiguous across domains");

        let mismatch = vec![resolver_v1(0x8086, 0x56a5,
            PciAddressObservation::Known(resolver_full(0x4321)), None)];
        let refusal = resolve_a380_identity(&expected, &v2, &mismatch, true, None, LuidPolicy::NotRequested).unwrap_err();
        assert_eq!(refusal.stage, A380RefusalStage::V1Pci);
        assert_eq!(refusal.message, "legacy IGCL has no exact full PCI identity match");
    }

    #[test]
    fn a380_resolver_v2_target_unsupported_or_mismatched_refuses_at_v2_pci() {
        use super::super::igcl_read_only::PciAddressObservation;
        let expected = resolver_identity(None);
        let rows = vec![resolver_v1(0x8086, 0x56a5, PciAddressObservation::Unsupported, None)];
        let unsupported = V2PciEvidence {
            target: PciAddressObservation::Unsupported,
            rows: vec![resolver_v2_row(0x8086, 0x56a5, Some(resolver_bdf()), None)],
        };
        let refusal = resolve_a380_identity(&expected, &unsupported, &rows, true, None, LuidPolicy::NotRequested).unwrap_err();
        assert_eq!(refusal.stage, A380RefusalStage::V2Pci);
        let mismatched = V2PciEvidence {
            target: PciAddressObservation::Known(
                super::super::igcl_read_only::FullPciAddress::from_fields(0x1234, 8, 0, 0).unwrap()),
            rows: vec![resolver_v2_row(0x8086, 0x56a5, Some(resolver_bdf()), None)],
        };
        let refusal = resolve_a380_identity(&expected, &mismatched, &rows, true, None, LuidPolicy::NotRequested).unwrap_err();
        assert_eq!(refusal.stage, A380RefusalStage::V2Pci);
    }

    #[test]
    fn a380_resolver_any_known_bdf_match_is_a_conflict_any_vendor_or_domain() {
        use super::super::igcl_read_only::PciAddressObservation;
        let expected = resolver_identity(None);
        let v2 = resolver_v2(0x1234);
        let strong_rows = vec![
            resolver_v1(0x8086, 0x56a5, PciAddressObservation::Known(resolver_full(0x1234)), None),
            resolver_v1(0x1002, 0x7550, PciAddressObservation::Known(resolver_full(0x9999)), None),
        ];
        let refusal = resolve_a380_identity(&expected, &v2, &strong_rows, true, None, LuidPolicy::NotRequested).unwrap_err();
        assert_eq!(refusal.stage, A380RefusalStage::V1Pci);
        assert!(refusal.message.contains("conflict"));

        // A known V2 BDF at the target BDF from another vendor/device or a
        // second target row refuses at the V2 stage.
        for rows in [
            vec![
                resolver_v2_row(0x1002, 0x7550, Some(resolver_bdf()), None),
                resolver_v2_row(0x8086, 0x56a5, Some(resolver_bdf()), None),
            ],
            vec![
                resolver_v2_row(0x8086, 0x56a5, Some(resolver_bdf()), None),
                resolver_v2_row(0x8086, 0x56a5, Some(resolver_bdf()), None),
            ],
        ] {
            let conflict_v2 = V2PciEvidence { target: PciAddressObservation::Known(resolver_full(0x1234)), rows };
            let refusal = resolve_a380_identity(&expected, &conflict_v2, &strong_rows[..1], true, None,
                LuidPolicy::NotRequested).unwrap_err();
            assert_eq!(refusal.stage, A380RefusalStage::V2Pci);
            assert!(refusal.message.contains("conflict"));
        }
    }

    #[test]
    fn a380_resolver_count_fallback_requires_every_count_condition() {
        use super::super::igcl_read_only::PciAddressObservation;
        let expected = resolver_identity(None);
        let v2 = resolver_v2(0x1234);
        let count_rows = vec![
            resolver_v1(0x1002, 0x7550, PciAddressObservation::Unsupported, None),
            resolver_v1(0x8086, 0x56a5, PciAddressObservation::Unsupported, None),
        ];
        let proof = resolve_a380_identity(&expected, &v2, &count_rows, true, None, LuidPolicy::NotRequested).unwrap();
        assert_eq!(proof, A380IdentityProof::Count { index: 1, full: resolver_full(0x1234) });
        assert_eq!(proof.basis(), "count");
        for pnp in [None, Some(PnpEvidence::Unavailable), Some(PnpEvidence::Complete { target_bdf_matches: 1 })] {
            let proof = resolve_a380_identity(&expected, &v2, &count_rows, true, pnp, LuidPolicy::NotRequested).unwrap();
            assert_eq!(proof.basis(), "count");
        }
        for pnp in [PnpEvidence::Complete { target_bdf_matches: 0 }, PnpEvidence::Complete { target_bdf_matches: 2 }] {
            let refusal = resolve_a380_identity(&expected, &v2, &count_rows, true, Some(pnp),
                LuidPolicy::NotRequested).unwrap_err();
            assert_eq!(refusal.stage, A380RefusalStage::V1Fallback);
        }

        // Two target V1 handles always refuse, even when one has a known
        // matching address.
        for rows in [
            vec![count_rows[1].clone(), count_rows[1].clone()],
            vec![
                resolver_v1(0x8086, 0x56a5, PciAddressObservation::Known(resolver_full(0x1234)), None),
                resolver_v1(0x8086, 0x56a5, PciAddressObservation::Unsupported, None),
            ],
        ] {
            let refusal = resolve_a380_identity(&expected, &v2, &rows, true, None, LuidPolicy::NotRequested).unwrap_err();
            assert!(refusal.stage != A380RefusalStage::V2Pci);
        }

        // A known target address that mismatches either the V2 full address
        // or the ApplyIdentity BDF refuses with no fallback.
        let mismatch_full = vec![resolver_v1(0x8086, 0x56a5,
            PciAddressObservation::Known(resolver_full(0x9999)), None)];
        let refusal = resolve_a380_identity(&expected, &v2, &mismatch_full, true, None, LuidPolicy::NotRequested).unwrap_err();
        assert_eq!(refusal.stage, A380RefusalStage::V1Pci);
        assert!(refusal.message.contains("no exact full PCI identity match"));

        // Known V1 conflict (any vendor) blocks fallback.
        let conflict = vec![
            count_rows[1].clone(),
            resolver_v1(0x1002, 0x7550, PciAddressObservation::Known(resolver_full(0x7777)), None),
        ];
        let refusal = resolve_a380_identity(&expected, &v2, &conflict, true, None, LuidPolicy::NotRequested).unwrap_err();
        assert_eq!(refusal.stage, A380RefusalStage::V1Pci);

        // V1 incomplete enumeration refuses the count fallback.
        let refusal = resolve_a380_identity(&expected, &v2, &count_rows, false, None, LuidPolicy::NotRequested).unwrap_err();
        assert_eq!(refusal.stage, A380RefusalStage::V1Fallback);
    }

    #[test]
    fn a380_resolver_count_fallback_requires_v2_uniqueness_and_no_v1_luid() {
        use super::super::igcl_read_only::PciAddressObservation;
        let expected = resolver_identity(None);
        let count_rows = vec![resolver_v1(0x8086, 0x56a5, PciAddressObservation::Unsupported, None)];
        // No target vendor/device row at the expected BDF.
        let missing = V2PciEvidence {
            target: PciAddressObservation::Known(resolver_full(0x1234)),
            rows: vec![resolver_v2_row(0x8086, 0x56a5, None, None)],
        };
        let refusal = resolve_a380_identity(&expected, &missing, &count_rows, true, None, LuidPolicy::NotRequested).unwrap_err();
        assert_eq!(refusal.stage, A380RefusalStage::V1Fallback);
        // One target row at the expected BDF plus another target row with an
        // unknown BDF refuses.
        let unknown_other = V2PciEvidence {
            target: PciAddressObservation::Known(resolver_full(0x1234)),
            rows: vec![
                resolver_v2_row(0x8086, 0x56a5, Some(resolver_bdf()), None),
                resolver_v2_row(0x8086, 0x56a5, None, None),
            ],
        };
        let refusal = resolve_a380_identity(&expected, &unknown_other, &count_rows, true, None, LuidPolicy::NotRequested).unwrap_err();
        assert_eq!(refusal.stage, A380RefusalStage::V1Fallback);
        // Two target rows at the expected BDF also refuse.
        let duplicate_bdf = V2PciEvidence {
            target: PciAddressObservation::Known(resolver_full(0x1234)),
            rows: vec![
                resolver_v2_row(0x8086, 0x56a5, Some(resolver_bdf()), None),
                resolver_v2_row(0x8086, 0x56a5, Some(resolver_bdf()), None),
            ],
        };
        let refusal = resolve_a380_identity(&expected, &duplicate_bdf, &count_rows, true, None, LuidPolicy::NotRequested).unwrap_err();
        assert!(refusal.stage == A380RefusalStage::V2Pci || refusal.stage == A380RefusalStage::V1Fallback);

        // A different target vendor/device row with a known other BDF is fine.
        let other_known = V2PciEvidence {
            target: PciAddressObservation::Known(resolver_full(0x1234)),
            rows: vec![
                resolver_v2_row(0x8086, 0x56a5, Some(resolver_bdf()), None),
                resolver_v2_row(0x8086, 0x56a5, Some(AdapterBdf { bus: 4, device: 0, function: 0 }), None),
            ],
        };
        assert_eq!(resolve_a380_identity(&expected, &other_known, &count_rows, true, None,
            LuidPolicy::NotRequested).unwrap().basis(), "count");

        // Any V1 LUID observed present refuses the count fallback, never
        // falling through to it.
        let luid_rows = vec![resolver_v1(0x8086, 0x56a5, PciAddressObservation::Unsupported, Some("0x00000000:0x00000001"))];
        let v2 = resolver_v2(0x1234);
        let refusal = resolve_a380_identity(&expected, &v2, &luid_rows, true, None, LuidPolicy::DiagnosticProbe).unwrap_err();
        assert_eq!(refusal.stage, A380RefusalStage::V1Fallback);
    }

    #[test]
    fn a380_resolver_v1_luid_evidence_must_be_complete_and_a_unique_match() {
        use super::super::igcl_read_only::PciAddressObservation;
        let expected = resolver_identity(Some("0x00000000:0x00000001"));
        let v2 = resolver_v2(0x1234);
        let full = PciAddressObservation::Known(resolver_full(0x1234));
        // Complete unique match corroborates the strong proof; LUID still
        // never selects.
        let ok_rows = vec![resolver_v1(0x8086, 0x56a5, full, Some("0x00000000:0x00000001"))];
        let proof = resolve_a380_identity(&expected, &v2, &ok_rows, true, None, LuidPolicy::DiagnosticProbe).unwrap();
        assert_eq!(proof, A380IdentityProof::Full { index: 0, full: resolver_full(0x1234) });
        // Incomplete (another target row without LUID) refuses.
        let incomplete = vec![
            resolver_v1(0x8086, 0x56a5, full, Some("0x00000000:0x00000001")),
            resolver_v1(0x8086, 0x56a5, PciAddressObservation::Unsupported, None),
        ];
        let refusal = resolve_a380_identity(&expected, &v2, &incomplete, true, None, LuidPolicy::DiagnosticProbe).unwrap_err();
        assert_eq!(refusal.stage, A380RefusalStage::V1Pci);
        // A non-matching observed LUID refuses and never falls through.
        let other = resolver_identity(Some("0x00000000:0x00000002"));
        let refusal = resolve_a380_identity(&other, &v2, &ok_rows, true, None, LuidPolicy::DiagnosticProbe).unwrap_err();
        assert_eq!(refusal.stage, A380RefusalStage::V1Pci);
        // No expected LUID is not a unique match either.
        let no_expected = resolver_identity(None);
        let refusal = resolve_a380_identity(&no_expected, &v2, &ok_rows, true, None, LuidPolicy::DiagnosticProbe).unwrap_err();
        assert_eq!(refusal.stage, A380RefusalStage::V1Pci);
    }

    #[test]
    fn a380_proof_comparison_allows_only_an_index_move_and_rejects_basis_or_address_change() {
        let full = resolver_full(0x1234);
        let other = resolver_full(0x4321);
        let full_a = A380IdentityProof::Full { index: 1, full };
        let full_b = A380IdentityProof::Full { index: 4, full };
        assert!(full_a.same_proof(full_b), "only the rebound V1 index moved");
        let count = A380IdentityProof::Count { index: 1, full };
        assert!(!full_a.same_proof(count), "Full and Count never substitute for each other");
        assert!(!full_a.same_proof(A380IdentityProof::Full { index: 1, full: other }),
            "a changed V2 full-domain address is never the same proof");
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
