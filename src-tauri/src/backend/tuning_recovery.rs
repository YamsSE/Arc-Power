//! Pure, property-driven stock witness for automatic recovery.
//!
//! Why this exists: the renderer's capability mapper reports a control as
//! supported only when its value getter returned a number, and its `ranges`
//! are policy-clamped per device table. Recovery must answer a different
//! question: was every control the DRIVER exposes actually left at the
//! driver's own default? So support comes from the driver's property block
//! (`bSupported` flags plus the bound symbols), defaults come from the RAW
//! `ctl_oc_control_info_t::Default`, and a control the driver exposes but
//! whose default cannot be read is `Unprovable`, never `Stock`.

use super::auto_oc::{self, VF_RECOVERY_ORIGIN_TOLERANCE_V, VF_RECOVERY_SHAPE_TOLERANCE_V};
use super::gpu_capabilities::DriverReset;
use super::gpu_units::igcl_to_canonical;
use super::igcl_raw::{ctl_oc_control_info_t, ctl_voltage_frequency_point_t};
use super::igcl_read_only::ControlSnapshot;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// The control keys recovery proves, in reporting order. `fan`, `gpuLock`
/// and `vfCurve` are not scalar controls; their entries carry readability
/// only and are verified by their own rules.
pub const CONTROL_KEYS: [&str; 8] = [
    "powerLimitW",
    "tempLimitC",
    "gpuVoltOffsetV",
    "gpuFreqOffsetMhz",
    "vramFreqOffsetGts",
    "gpuLock",
    "vfCurve",
    "fan",
];

/// What the driver's property block says about one control.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ControlRead {
    /// The driver does not expose this control at all.
    Unsupported,
    /// The driver exposes the control. `default` is the RAW driver
    /// `Default` (canonical units) when the same control's value read also
    /// worked, never the policy-clamped renderer `ranges` default. For
    /// `gpuLock`, `vfCurve` and `fan` the scalar is a readability marker
    /// only (a reset lock and an auto fan are zero/absent by definition).
    Supported { default: Option<f64> },
}

/// Whether the driver's fan property block reports a controllable fan. No
/// probe is involved: this is exactly what the read-only snapshot can say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FanSupport {
    Unsupported,
    Supported,
}

/// One voltage/frequency point in canonical units (V, MHz).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VfPoint {
    pub voltage_v: f64,
    pub freq_mhz: f64,
}

/// The driver's stock VF curve, or why it is unavailable.
#[derive(Clone, Debug, PartialEq)]
pub enum VfDefault {
    Unsupported,
    Supported { stock: Option<Vec<VfPoint>> },
}

/// Live Sysman sustained and burst on the Tuning domain. Not persisted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct A380PowerPair {
    pub sustained_w: f64,
    pub burst_w: f64,
}

/// Independently trusted A380 stock Sysman pair, or an unreadable field.
/// Stored on the witness, never on the shared recovery-state JSON.
#[derive(Clone, Debug, PartialEq)]
pub enum A380StockPower {
    Captured { sustained_w: f64, burst_w: f64 },
    Unreadable { field: &'static str },
}

/// One corrective restore: each captured Sysman field, plus the IGCL Default.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct A380StockPowerRestore {
    pub sustained_w: f64,
    pub burst_w: f64,
    pub igcl_default_w: f64,
}

/// Everything one probe-free, identity-bound snapshot can say about the
/// driver's own stock defaults.
#[derive(Clone, Debug, PartialEq)]
pub struct RecoveryWitness {
    pub device_key: String,
    pub controls: BTreeMap<&'static str, ControlRead>,
    pub fan: FanSupport,
    pub vf: VfDefault,
    /// The driver's whole-block OC support bit (`ctl_oc_properties_t::bSupported`).
    /// It is not a per-control flag, but the vacuous-proof guard needs it:
    /// "no control is supported" may mean "the driver exposes no OC surface"
    /// (stock) or "the driver claims OC support but every control read failed"
    /// (unprovable).
    pub oc_supported: bool,
    /// A380 only. `None` means no independently trusted pair provenance is available.
    /// This field is not part of the persisted recovery document.
    pub a380_stock_power: Option<A380StockPower>,
}

/// The proof result for one state read against one witness.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StockVerdict {
    Stock,
    NotStock(String),
    Unprovable(String),
}

/// A witness and the state read it must judge. Both come from the same
/// snapshot so a reordered or hot-plugged adapter cannot pair one card's
/// defaults with another card's state.
#[derive(Clone, Debug)]
pub struct RecoveryEvidence {
    pub witness: RecoveryWitness,
    pub state: Value,
}

pub(crate) const MAX_RECOVERY_EVIDENCE_SEQ: u64 = 9_007_199_254_740_991;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecoveryReadSource { Evidence, State }
#[allow(dead_code)]
impl RecoveryReadSource { pub(crate) fn as_str(self) -> &'static str { match self { Self::Evidence => "evidence", Self::State => "state" } } }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecoveryReadPhase { InitialProve, RestoreInitial, PostReset, Confirmation, FanPatch, CoreOffset }
#[allow(dead_code)]
impl RecoveryReadPhase { pub(crate) fn as_str(self) -> &'static str { match self { Self::InitialProve => "initial-prove", Self::RestoreInitial => "restore-initial", Self::PostReset => "post-reset", Self::Confirmation => "confirmation", Self::FanPatch => "fan-patch", Self::CoreOffset => "core-offset" } } }
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RecoveryReadVerdict { Stock, NotStock(String), Unprovable(String) }
#[allow(dead_code)]
impl RecoveryReadVerdict {
    pub(crate) fn verdict(&self) -> &'static str { match self { Self::Stock => "stock", Self::NotStock(_) => "not-stock", Self::Unprovable(_) => "unprovable" } }
    pub(crate) fn reason(&self) -> Option<&str> { match self { Self::Stock => None, Self::NotStock(reason) | Self::Unprovable(reason) => Some(reason) } }
}
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RecoveryReadResult { Ok { state: Value, verdict: Option<RecoveryReadVerdict> }, Error { error: String } }
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RecoveryReadRecord { pub(crate) seq: u64, pub(crate) source: RecoveryReadSource, pub(crate) phase: RecoveryReadPhase, pub(crate) device_key: String, pub(crate) result: RecoveryReadResult }
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RecoveryDriverResetRecord { Reset, Unavailable, Error(String) }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecoveryWaiverRecord { Discarded, Unavailable }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecoveryWarningState { Possible, Unprovable }
#[allow(dead_code)]
impl RecoveryWarningState { pub(crate) fn as_str(self) -> &'static str { match self { Self::Possible => "possible", Self::Unprovable => "unprovable" } } }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum RecoveryWarningStockVerdict { NotStock, Unprovable }
#[allow(dead_code)]
impl RecoveryWarningStockVerdict { pub(crate) fn as_str(self) -> &'static str { match self { Self::NotStock => "not-stock", Self::Unprovable => "unprovable" } } }
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RecoveryPartialResetWarningRecord { pub(crate) state: RecoveryWarningState, pub(crate) reason: String, pub(crate) read_seqs: Vec<u64>, pub(crate) write_attempted: bool, pub(crate) stock_verdict: Option<RecoveryWarningStockVerdict> }
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RecoveryEvidenceLog { next_seq: u64, witness: Option<RecoveryWitness>, driver_reset: Option<RecoveryDriverResetRecord>, waiver: Option<RecoveryWaiverRecord>, reads: Vec<RecoveryReadRecord>, partial_reset_warning: Option<RecoveryPartialResetWarningRecord> }
#[allow(dead_code)]
impl RecoveryEvidenceLog {
    pub(crate) fn new() -> Self { Self { next_seq: 1, witness: None, driver_reset: None, waiver: None, reads: Vec::new(), partial_reset_warning: None } }
    pub(crate) fn starting_at(start_seq: u64) -> Result<Self, String> { if start_seq == 0 || start_seq > MAX_RECOVERY_EVIDENCE_SEQ { return Err(format!("recovery evidence sequence must be between 1 and {MAX_RECOVERY_EVIDENCE_SEQ}")); } Ok(Self { next_seq: start_seq, ..Self::new() }) }
    pub(crate) fn next_seq(&self) -> u64 { self.next_seq }
    pub(crate) fn witness(&self) -> Option<&RecoveryWitness> { self.witness.as_ref() }
    pub(crate) fn driver_reset(&self) -> Option<&RecoveryDriverResetRecord> { self.driver_reset.as_ref() }
    pub(crate) fn waiver(&self) -> Option<&RecoveryWaiverRecord> { self.waiver.as_ref() }
    pub(crate) fn reads(&self) -> &[RecoveryReadRecord] { &self.reads }
    pub(crate) fn partial_reset_warning(&self) -> Option<&RecoveryPartialResetWarningRecord> { self.partial_reset_warning.as_ref() }
    fn allocate_seq(&mut self) -> Result<u64, String> { let seq = self.next_seq; if seq == 0 || seq > MAX_RECOVERY_EVIDENCE_SEQ { return Err("recovery evidence sequence exhausted".to_owned()); } self.next_seq = seq.checked_add(1).ok_or_else(|| "recovery evidence sequence overflow".to_owned())?; Ok(seq) }
    fn record_warning(&mut self, warning: RecoveryPartialResetWarningRecord) -> Result<(), String> { if self.partial_reset_warning.is_some() { return Err("recovery evidence already contains a partial-reset warning".to_owned()); } validate_partial_reset_warning(&warning, &self.reads)?; self.partial_reset_warning = Some(warning); Ok(()) }
}
fn validate_partial_reset_warning(warning: &RecoveryPartialResetWarningRecord, reads: &[RecoveryReadRecord]) -> Result<(), String> {
    if !warning.write_attempted || (warning.state == RecoveryWarningState::Possible && warning.read_seqs.is_empty()) || (warning.read_seqs.is_empty() && (warning.state != RecoveryWarningState::Unprovable || warning.stock_verdict.is_some())) { return Err("invalid partial-reset warning evidence".to_owned()); }
    let mut seen = BTreeSet::new();
    for &seq in &warning.read_seqs { if seq == 0 || seq > MAX_RECOVERY_EVIDENCE_SEQ || !seen.insert(seq) || !reads.iter().any(|read| read.seq == seq) { return Err("invalid partial-reset warning evidence".to_owned()); } }
    Ok(())
}

impl RecoveryWitness {
    /// Derive the witness from driver properties, never from "the getter
    /// worked" and never from the policy-clamped renderer ranges. Crate-only:
    /// the raw snapshot is crate-private, and every consumer is inside this
    /// crate (the public seam is `RecoveryEvidence`).
    pub(crate) fn from_snapshot(snapshot: &ControlSnapshot, device: &Value) -> Self {
        let oc = &snapshot.oc;
        let mut controls = BTreeMap::new();
        controls.insert(
            "powerLimitW",
            scalar_control(&oc.powerLimit, snapshot.power_limit),
        );
        controls.insert(
            "tempLimitC",
            scalar_control(&oc.temperatureLimit, snapshot.temp_limit),
        );
        controls.insert(
            "gpuVoltOffsetV",
            scalar_control(&oc.gpuVoltageOffset, snapshot.voltage_offset),
        );
        controls.insert(
            "gpuFreqOffsetMhz",
            scalar_control(&oc.gpuFrequencyOffset, snapshot.frequency_offset),
        );
        controls.insert(
            "vramFreqOffsetGts",
            scalar_control(&oc.vramMemSpeedLimit, snapshot.vram_freq),
        );
        // The fixed clock/voltage lock is supported only when the driver
        // binds the lock getter and the adapter's voltage control is not the
        // percent-shaped (units 11) surface, which cannot express a lock.
        let lock_supported = snapshot.gpu_lock_symbol && oc.gpuVoltageOffset.units != 11;
        controls.insert(
            "gpuLock",
            if lock_supported {
                ControlRead::Supported { default: Some(0.0) }
            } else {
                ControlRead::Unsupported
            },
        );
        let vf_supported = oc.gpuVFCurveVoltageLimit.bSupported != 0
            && oc.gpuVFCurveFrequencyLimit.bSupported != 0;
        let stock_vf = if vf_supported {
            vf_points(snapshot.vf_stock.as_deref())
        } else {
            None
        };
        controls.insert(
            "vfCurve",
            if vf_supported {
                ControlRead::Supported {
                    default: stock_vf.as_ref().map(|_| 0.0),
                }
            } else {
                ControlRead::Unsupported
            },
        );
        let fan = if snapshot.fan.canControl != 0 {
            FanSupport::Supported
        } else {
            FanSupport::Unsupported
        };
        controls.insert(
            "fan",
            if fan == FanSupport::Supported {
                ControlRead::Supported { default: Some(0.0) }
            } else {
                ControlRead::Unsupported
            },
        );
        let vf = if vf_supported {
            VfDefault::Supported { stock: stock_vf }
        } else {
            VfDefault::Unsupported
        };
        Self {
            device_key: device["deviceKey"].as_str().unwrap_or_default().to_owned(),
            controls,
            fan,
            vf,
            oc_supported: oc.bSupported != 0,
            a380_stock_power: None,
        }
    }

    /// The witness's view of one control key.
    pub fn control(&self, control: &str) -> Option<&ControlRead> {
        self.controls.get(control)
    }

    /// Prove the state against this witness for the target adapter.
    ///
    /// The verdict is deliberately three-valued:
    /// - `Unprovable` when the witness belongs to another card, when an
    ///   exposed control's default could not be read, or when no control at
    ///   all could be judged on a device that claims OC support;
    /// - `NotStock` when a readable control differs from its default, or a
    ///   readable fan is not auto;
    /// - `Stock` only when every exposed control matches.
    pub fn prove(&self, state: &Value, target_device_key: &str) -> StockVerdict {
        if self.device_key != target_device_key {
            return StockVerdict::Unprovable(format!(
                "recovery witness was captured for '{}', not '{}'",
                self.device_key, target_device_key
            ));
        }
        let mut judged = false;
        for &control in &CONTROL_KEYS {
            let read = self
                .controls
                .get(control)
                .copied()
                .unwrap_or(ControlRead::Unsupported);
            let ControlRead::Supported { default } = read else {
                continue;
            };
            judged = true;
            let verdict = match control {
                "gpuLock" => prove_lock(state),
                "vfCurve" => self.prove_vf(state, default),
                "fan" => prove_fan(state),
                _ => prove_scalar(control, state, default),
            };
            if let Some(verdict) = verdict {
                return verdict;
            }
        }
        if judged {
            StockVerdict::Stock
        } else if self.oc_supported {
            // The driver claims an OC surface yet every property read came
            // back unsupported: that is not evidence of stock.
            StockVerdict::Unprovable(
                "the driver reports overclocking support, but no control's default could be read"
                    .to_owned(),
            )
        } else {
            StockVerdict::Stock
        }
    }

    fn prove_vf(&self, state: &Value, default: Option<f64>) -> Option<StockVerdict> {
        if default.is_none() {
            return Some(unreadable_default("vfCurve"));
        }
        let VfDefault::Supported { stock: Some(stock) } = &self.vf else {
            return Some(unreadable_default("vfCurve"));
        };
        let Some(live) = state.get("vfCurve").and_then(parse_curve) else {
            return Some(StockVerdict::Unprovable(
                "vfCurve is exposed by the driver, but the live curve could not be read".to_owned(),
            ));
        };
        if vf_matches(stock, &live) {
            None
        } else {
            Some(StockVerdict::NotStock(
                "vfCurve differs from the driver's stock curve".to_owned(),
            ))
        }
    }
}

/// A control the driver exposes but whose RAW default is unknown.
fn unreadable_default(control: &str) -> StockVerdict {
    StockVerdict::Unprovable(format!(
        "{control} is exposed by the driver, but its default could not be read"
    ))
}

/// Support from `bSupported`; the default is the RAW driver `Default`
/// (canonical units) and only counts as readable when the same control's
/// value read succeeded. A property block that carries a `Default` while its
/// getter refuses is exactly the exposed-but-unreadable trap.
fn scalar_control(info: &ctl_oc_control_info_t, value: Option<f64>) -> ControlRead {
    if info.bSupported == 0 {
        return ControlRead::Unsupported;
    }
    let default = value
        .filter(|value| value.is_finite())
        .map(|_| igcl_to_canonical(info.Default, f64::from(info.units)))
        .filter(|default| default.is_finite());
    ControlRead::Supported { default }
}

fn prove_scalar(control: &str, state: &Value, default: Option<f64>) -> Option<StockVerdict> {
    let Some(default) = default else {
        return Some(unreadable_default(control));
    };
    match state.get(control).and_then(Value::as_f64) {
        Some(actual) if auto_oc::stock_matches(default, actual) => None,
        Some(actual) => Some(StockVerdict::NotStock(format!(
            "{control} is {actual}, stock default is {default}"
        ))),
        None => Some(StockVerdict::NotStock(format!(
            "{control} is unreadable, stock default is {default}"
        ))),
    }
}

/// After a driver reset the lock is absent/null or reports a zero pair.
///
/// Residual: `gpuLock` support is symbol-bound, not presence-bound. A bound
/// lock getter that fails reports `None`, and this rule treats `None` as
/// unlocked (a discrete card with no fixed lock is legitimately unlocked).
/// Telling "the driver says no lock" from "the getter failed" needs a
/// lock-presence signal the snapshot does not currently carry, so the design
/// keeps null/absent => `Stock` rather than deadlocking boot recovery on a
/// legitimately unlocked GPU.
fn prove_lock(state: &Value) -> Option<StockVerdict> {
    match state.get("gpuLock") {
        None | Some(Value::Null) => None,
        Some(lock) => {
            let zero_voltage = lock
                .get("voltageV")
                .and_then(Value::as_f64)
                .is_some_and(|voltage| auto_oc::stock_matches(0.0, voltage));
            let zero_frequency = lock
                .get("freqMhz")
                .and_then(Value::as_f64)
                .is_some_and(|frequency| auto_oc::stock_matches(0.0, frequency));
            if zero_voltage && zero_frequency {
                None
            } else {
                Some(StockVerdict::NotStock(format!("gpuLock is set ({lock})")))
            }
        }
    }
}

/// A controllable fan is stock only in auto mode. An unreadable mode on a
/// controllable fan is `NotStock` on purpose: it is a readable control
/// surface that simply did not answer, so claiming stock would be a guess.
fn prove_fan(state: &Value) -> Option<StockVerdict> {
    match state.get("fanMode").and_then(Value::as_str) {
        Some("auto") => None,
        Some(other) => Some(StockVerdict::NotStock(format!(
            "fan mode is {other}, stock is auto"
        ))),
        None => Some(StockVerdict::NotStock(
            "fan mode is unreadable on a controllable fan".to_owned(),
        )),
    }
}

fn vf_points(points: Option<&[ctl_voltage_frequency_point_t]>) -> Option<Vec<VfPoint>> {
    let points = points?;
    if points.len() < 2 {
        return None;
    }
    Some(
        points
            .iter()
            .map(|point| VfPoint {
                voltage_v: point.Voltage as f64 / 1000.0,
                freq_mhz: point.Frequency as f64,
            })
            .collect(),
    )
}

fn parse_curve(value: &Value) -> Option<Vec<VfPoint>> {
    let array = value.as_array()?;
    if array.len() < 2 {
        return None;
    }
    array
        .iter()
        .map(|point| {
            Some(VfPoint {
                voltage_v: point.get("voltageV")?.as_f64().filter(|v| v.is_finite())?,
                freq_mhz: point.get("freqMhz")?.as_f64().filter(|v| v.is_finite())?,
            })
        })
        .collect()
}

/// Equal point count, identical integer MHz per point, one common voltage
/// origin shift within `VF_RECOVERY_ORIGIN_TOLERANCE_V`, and every residual
/// within `VF_RECOVERY_SHAPE_TOLERANCE_V`.
fn vf_matches(stock: &[VfPoint], live: &[VfPoint]) -> bool {
    if stock.len() < 2 || live.len() != stock.len() {
        return false;
    }
    let shift = live[0].voltage_v - stock[0].voltage_v;
    shift.is_finite()
        && shift.abs() <= VF_RECOVERY_ORIGIN_TOLERANCE_V + 1e-9
        && stock.iter().zip(live).all(|(stock, live)| {
            stock.voltage_v.is_finite()
                && stock.freq_mhz.is_finite()
                && live.voltage_v.is_finite()
                && live.freq_mhz.is_finite()
                && stock.freq_mhz == live.freq_mhz
                && ((live.voltage_v - stock.voltage_v) - shift).abs()
                    <= VF_RECOVERY_SHAPE_TOLERANCE_V + 1e-9
        })
}

/// The canonical physical identity recovery carries from resolution to write.
///
/// Mirrors the identity fields of an inventory row: `deviceKey`,
/// `pciVendorId`, `pciDeviceId`, `bdf` and `luid`. It never carries the
/// ordinal; that is a write hint only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryFingerprint {
    pub device_key: String,
    pub pci_vendor_id: u32,
    pub pci_device_id: u32,
    pub bdf: (u32, u32, u32),
    pub luid: Option<String>,
}

/// One adapter resolved once by durable alias, with the physical identity the
/// rest of recovery must keep proving. Every hardware read and write takes this
/// value; nothing re-resolves the alias to a row of its own.
#[derive(Clone, Debug)]
pub struct RecoveryTarget {
    alias: String,
    row: Value,
    physical: super::gpu_apply_identity::ApplyIdentity,
    ordinal: u64,
}

impl RecoveryTarget {
    /// Resolve `alias` against a supplied inventory. An exact `deviceKey` or
    /// `deviceKeys` match wins; otherwise the alias is matched by physical
    /// identity (`pnp:`, `luid:` and `pci:` forms, including the
    /// `domain:bus:device.function` BDF spelling). Zero matches and ambiguous
    /// matches fail closed.
    pub fn resolve_in(rows: &[Value], alias: &str) -> Result<Self, String> {
        let alias = alias.trim();
        if alias.is_empty() {
            return Err("recovery target: a GPU alias is required".to_owned());
        }
        let exact: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row_has_alias_token(row, alias))
            .map(|(index, _)| index)
            .collect();
        let index = match exact.len() {
            1 => exact[0],
            0 => {
                let Some(identity) = alias_identity(alias) else {
                    return Err(format!(
                        "recovery target '{alias}' is not a recognized GPU identity"
                    ));
                };
                let matches: Vec<usize> = rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| row_matches_alias(row, &identity))
                    .map(|(index, _)| index)
                    .collect();
                match matches.len() {
                    0 => {
                        return Err(format!(
                            "recovery target '{alias}' no longer resolves to an enumerated GPU"
                        ))
                    }
                    1 => matches[0],
                    count => {
                        return Err(format!(
                            "recovery target '{alias}' is ambiguous across {count} adapters"
                        ))
                    }
                }
            }
            count => {
                return Err(format!(
                    "recovery target '{alias}' is ambiguous across {count} adapters"
                ))
            }
        };
        let row = rows[index].clone();
        let physical = canonical_identity(&row)
            .map_err(|error| format!("recovery target '{alias}': {error}"))?;
        let ordinal = row
            .get("id")
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("recovery target '{alias}' has no stable inventory ordinal"))?;
        Ok(Self {
            alias: alias.to_owned(),
            row,
            physical,
            ordinal,
        })
    }

    /// Resolve against the merged native inventory.
    pub fn resolve(alias: &str) -> Result<Self, String> {
        let rows = super::gpu_devices::list_devices_merged();
        let rows = rows
            .as_array()
            .ok_or_else(|| "recovery target: the native GPU inventory is unavailable".to_owned())?;
        Self::resolve_in(rows, alias)
    }

    /// Prove the target still names exactly the same physical adapter. The
    /// ordinal may move; the canonical identity may not.
    pub fn revalidate_in(&self, rows: &[Value]) -> Result<(), String> {
        let expected = self.physical_target();
        let mut matched = 0usize;
        let mut last_error = None;
        for row in rows {
            let Some(current) = canonical_row(row) else {
                continue;
            };
            if current.get("deviceKey").and_then(Value::as_str) != Some(self.device_key()) {
                continue;
            }
            match super::services::recovery_identity_matches_row(&expected, &current) {
                Ok(()) => matched += 1,
                Err(error) => last_error = Some(error),
            }
        }
        match matched {
            1 => Ok(()),
            0 => Err(self.changed(
                last_error
                    .as_deref()
                    .unwrap_or("the adapter is no longer enumerated"),
            )),
            _ => Err(self.changed("more than one adapter now claims this physical identity")),
        }
    }

    /// Revalidate against the merged native inventory.
    pub fn revalidate(&self) -> Result<(), String> {
        let rows = super::gpu_devices::list_devices_merged();
        let rows = rows
            .as_array()
            .ok_or_else(|| "recovery target: the native GPU inventory is unavailable".to_owned())?;
        self.revalidate_in(rows)
    }

    /// The `expectedTarget` payload an apply-settings call carries:
    /// `{"deviceKey":...,"physicalTarget":{...}}`.
    pub fn expected_target(&self) -> Value {
        json!({
            "deviceKey": self.device_key(),
            "physicalTarget": self.physical_target(),
        })
    }

    /// The row-shaped physical identity, shaped exactly like an inventory row
    /// so `identity_from_row` (and the recovery services that re-derive it)
    /// can bind a read or write without ever seeing the ordinal.
    pub fn physical_target(&self) -> Value {
        json!({
            "deviceKey": self.physical.device_key.clone(),
            "pciVendorId": format!("0x{:08x}", self.physical.vendor),
            "pciDeviceId": format!("0x{:08x}", self.physical.device),
            "bdf": {
                "bus": self.physical.bus,
                "device": self.physical.slot,
                "function": self.physical.function,
            },
            "luid": self.physical.luid.clone(),
        })
    }

    /// The inventory ordinal captured at resolution. A write hint only; it is
    /// never an identity proof.
    pub fn ordinal(&self) -> u64 {
        self.ordinal
    }

    /// The canonical PCI `deviceKey` the target resolved to (the durable
    /// alias may be a `pnp:` or legacy spelling).
    pub fn device_key(&self) -> &str {
        &self.physical.device_key
    }

    /// The canonical fingerprint, for recording and comparison.
    pub fn fingerprint(&self) -> RecoveryFingerprint {
        RecoveryFingerprint {
            device_key: self.physical.device_key.clone(),
            pci_vendor_id: self.physical.vendor,
            pci_device_id: self.physical.device,
            bdf: (
                self.physical.bus,
                self.physical.slot,
                self.physical.function,
            ),
            luid: self.physical.luid.clone(),
        }
    }

    /// The resolved inventory row as it was when the target was created. It is
    /// a snapshot, not proof; revalidate before trusting it.
    pub fn row(&self) -> &Value {
        &self.row
    }

    fn changed(&self, why: &str) -> String {
        format!(
            "recovery target '{}' [{}] is no longer the same GPU: {why}",
            self.alias, self.physical.device_key
        )
    }
}

/// Prove two durable GPU aliases name the same canonical physical adapter.
///
/// A record may spell the card as a `pnp:` id, a legacy `pci:` key or the
/// canonical `deviceKey`; ownership compares identities, never strings. An
/// alias that cannot be resolved (or is ambiguous) is NOT the same device, so
/// adoption never widens by accident.
pub fn same_physical_device_in(rows: &[Value], left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }
    let (Ok(left), Ok(right)) = (
        RecoveryTarget::resolve_in(rows, left),
        RecoveryTarget::resolve_in(rows, right),
    ) else {
        return false;
    };
    super::services::recovery_identity_matches_row(
        &left.physical_target(),
        &right.physical_target(),
    )
    .is_ok()
}

/// The same proof against the merged native inventory. An exact string match
/// needs no enumeration, so the common case performs no device read.
pub fn same_physical_device(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }
    let rows = super::gpu_devices::list_devices_merged();
    let Some(rows) = rows.as_array() else {
        return false;
    };
    same_physical_device_in(rows, left, right)
}

fn row_has_alias_token(row: &Value, alias: &str) -> bool {
    row.get("deviceKey").and_then(Value::as_str) == Some(alias)
        || row
            .get("deviceKeys")
            .and_then(Value::as_array)
            .is_some_and(|keys| keys.iter().any(|key| key.as_str() == Some(alias)))
}

/// A durable GPU key parsed into the identity it can prove.
enum AliasIdentity {
    Pnp {
        pnp: String,
        vendor: Option<u32>,
        device: Option<u32>,
    },
    Luid(String),
    Pci {
        vendor: Option<u32>,
        device: Option<u32>,
        bdf: Option<(u32, u32, u32)>,
    },
}

fn parse_hex_u32(text: &str) -> Option<u32> {
    let text = text.trim();
    let text = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    u32::from_str_radix(text, 16).ok()
}

fn normalize_pnp(text: &str) -> String {
    text.trim().to_ascii_uppercase()
}

/// The PCI vendor/device ids embedded in a Windows PNP id
/// (`PCI\VEN_8086&DEV_E20B&SUBSYS_...`).
fn pnp_vendor_device(pnp: &str) -> (Option<u32>, Option<u32>) {
    let upper = pnp.to_ascii_uppercase();
    let field = |prefix: &str| -> Option<u32> {
        let start = upper.find(prefix)? + prefix.len();
        let digits: String = upper[start..]
            .chars()
            .take_while(|c| c.is_ascii_hexdigit())
            .collect();
        if digits.len() < 4 {
            return None;
        }
        u32::from_str_radix(&digits[..4], 16).ok()
    };
    (field("VEN_"), field("DEV_"))
}

/// Parse both BDF spellings in use: `bus:device.function` (decimal, as
/// `deviceKey` writes it) and `domain:bus:device.function` (hex, as the
/// legacy alias writes it).
fn parse_alias_bdf(text: &str) -> Option<(u32, u32, u32)> {
    let parts: Vec<&str> = text.trim().split(':').collect();
    let decimal = |value: &str| value.trim().parse::<u32>().ok();
    let hex = |value: &str| u32::from_str_radix(value.trim(), 16).ok();
    match parts.as_slice() {
        [bus, device_function] => {
            let (device, function) = device_function.split_once('.')?;
            Some((decimal(bus)?, decimal(device)?, decimal(function)?))
        }
        [_domain, bus, device_function] => {
            let (device, function) = device_function.split_once('.')?;
            Some((hex(bus)?, hex(device)?, hex(function)?))
        }
        _ => None,
    }
}

fn alias_identity(alias: &str) -> Option<AliasIdentity> {
    if let Some(pnp) = alias.strip_prefix("pnp:") {
        let (vendor, device) = pnp_vendor_device(pnp);
        return Some(AliasIdentity::Pnp {
            pnp: normalize_pnp(pnp),
            vendor,
            device,
        });
    }
    if let Some(rest) = alias.strip_prefix("pci:") {
        let (ids, bdf_text) = rest.split_once('@').unwrap_or((rest, ""));
        let mut ids = ids.split(':');
        let vendor = ids.next().and_then(parse_hex_u32);
        let device = ids.next().and_then(parse_hex_u32);
        if vendor.is_none() || device.is_none() {
            return None;
        }
        let bdf = if bdf_text.trim().is_empty() {
            None
        } else {
            Some(parse_alias_bdf(bdf_text)?)
        };
        return Some(AliasIdentity::Pci {
            vendor,
            device,
            bdf,
        });
    }
    if let Some(luid) = alias.strip_prefix("luid:") {
        let luid = luid.trim().to_ascii_lowercase();
        return (!luid.is_empty()).then_some(AliasIdentity::Luid(luid));
    }
    None
}

fn row_bdf(row: &Value) -> Option<(u32, u32, u32)> {
    let bdf = row.get("bdf")?;
    Some((
        u32::try_from(bdf.get("bus")?.as_u64()?).ok()?,
        u32::try_from(bdf.get("device")?.as_u64()?).ok()?,
        u32::try_from(bdf.get("function")?.as_u64()?).ok()?,
    ))
}

fn row_matches_alias(row: &Value, alias: &AliasIdentity) -> bool {
    match alias {
        AliasIdentity::Pnp {
            pnp,
            vendor,
            device,
        } => {
            let pnp_matches = row
                .get("pnpDeviceId")
                .and_then(Value::as_str)
                .is_some_and(|candidate| normalize_pnp(candidate) == *pnp)
                || row
                    .get("deviceKeys")
                    .and_then(Value::as_array)
                    .is_some_and(|keys| {
                        keys.iter().any(|key| {
                            key.as_str()
                                .and_then(|key| key.strip_prefix("pnp:"))
                                .is_some_and(|candidate| normalize_pnp(candidate) == *pnp)
                        })
                    });
            if pnp_matches {
                return true;
            }
            // The PNP id embeds the model ids; use them when the exact PNP
            // token is gone (a renamed or composite device node).
            match (vendor, device) {
                (Some(vendor), Some(device)) => {
                    row.get("pciVendorId")
                        .and_then(Value::as_str)
                        .and_then(parse_hex_u32)
                        == Some(*vendor)
                        && row
                            .get("pciDeviceId")
                            .and_then(Value::as_str)
                            .and_then(parse_hex_u32)
                            == Some(*device)
                }
                _ => false,
            }
        }
        AliasIdentity::Luid(luid) => row
            .get("luid")
            .and_then(Value::as_str)
            .is_some_and(|candidate| candidate.trim().to_ascii_lowercase() == *luid),
        AliasIdentity::Pci {
            vendor,
            device,
            bdf,
        } => {
            if row
                .get("pciVendorId")
                .and_then(Value::as_str)
                .and_then(parse_hex_u32)
                != *vendor
                || row
                    .get("pciDeviceId")
                    .and_then(Value::as_str)
                    .and_then(parse_hex_u32)
                    != *device
            {
                return false;
            }
            match (bdf, row_bdf(row)) {
                (Some(expected), Some(actual)) => *expected == actual,
                (Some(_), None) => false,
                (None, _) => true,
            }
        }
    }
}

/// `identity_from_row` without the self-named-key requirement: a row may name
/// itself with the durable PNP form while its PCI fields are the authority.
/// The canonical key is re-derived from those fields, so a forged key cannot
/// smuggle a different physical adapter past the identity proof.
fn canonical_identity(row: &Value) -> Result<super::gpu_apply_identity::ApplyIdentity, String> {
    if let Ok(identity) = super::gpu_apply_identity::identity_from_row(row) {
        return Ok(identity);
    }
    let mut canonical = row.clone();
    canonical["deviceKey"] = json!(super::gpu_devices::device_key(&canonical));
    super::gpu_apply_identity::identity_from_row(&canonical)
}

fn canonical_row(row: &Value) -> Option<Value> {
    let mut canonical = row.clone();
    if super::gpu_apply_identity::identity_from_row(&canonical).is_ok() {
        return Some(canonical);
    }
    canonical["deviceKey"] = json!(super::gpu_devices::device_key(&canonical));
    super::gpu_apply_identity::identity_from_row(&canonical)
        .ok()
        .map(|_| canonical)
}

/// Proof that the caller already holds the one documented write-gate order
/// (apply FIFO turn, process apply lock and the reset write fence) on this
/// thread.
///
/// The token grants no authority by itself: it only tells a
/// [`RecoveryHardware`] implementation that re-acquiring those non-reentrant
/// gates would deadlock. Only the owner of the gate order may mint it; a
/// hardware implementation must never treat a token as a substitute for the
/// real locks.
#[derive(Clone, Copy, Debug)]
pub struct HeldWriteGates {
    _private: (),
}

impl HeldWriteGates {
    /// Mint the token. The caller must already hold the gates; tests use it
    /// to model a gate owner without touching the OS locks.
    pub fn held_by_gate_owner() -> Self {
        Self { _private: () }
    }
}

/// The read/write seam for automatic recovery.
///
/// Every method takes the already-resolved target: implementations must bind
/// their read or write to `t`'s canonical identity and must never select the
/// card by `t.ordinal()`. A failed write is not evidence; the caller decides
/// from the read-back.
pub trait RecoveryHardware: Send + Sync {
    /// The inventory the target is revalidated against. Production returns
    /// `list_devices_merged()`; fake IO returns its own rows.
    fn inventory(&self) -> Result<Vec<Value>, String>;
    /// Driver defaults plus the state they judge, from one identity-bound read.
    fn evidence(&self, t: &RecoveryTarget) -> Result<RecoveryEvidence, String>;
    /// A fresh identity-bound state read.
    fn read_state(&self, t: &RecoveryTarget) -> Result<Value, String>;
    /// The driver's whole-device OC reset.
    fn driver_reset(&self, t: &RecoveryTarget) -> Result<DriverReset, String>;
    /// [`Self::driver_reset`] when the caller already holds the write gates.
    /// The default refuses: a hardware that cannot separate acquisition from
    /// the write must never be called under externally held gates.
    fn driver_reset_with_gates(
        &self,
        _t: &RecoveryTarget,
        _held: HeldWriteGates,
    ) -> Result<DriverReset, String> {
        Err("recovery: this hardware cannot write under externally held gates".to_owned())
    }
    /// The per-control default patch for drivers without a whole-device reset.
    fn patch_reset(&self, t: &RecoveryTarget, settings: &Value) -> Result<Value, String>;
    /// [`Self::patch_reset`] when the caller already holds the write gates.
    /// The default refuses for the same reason as `driver_reset_with_gates`.
    fn patch_reset_with_gates(
        &self,
        _t: &RecoveryTarget,
        _settings: &Value,
        _held: HeldWriteGates,
    ) -> Result<Value, String> {
        Err("recovery: this hardware cannot write under externally held gates".to_owned())
    }
    /// The leased temperature lane: the ONLY lane that may write a
    /// temperature limit. The direct apply channel behind patch_reset
    /// declines every temperature-bearing payload, so a restore that must
    /// land a recorded tempLimitC routes it here instead. The default
    /// fails closed; hosts with the real lane override it.
    fn patch_temperature(&self, _t: &RecoveryTarget, _settings: &Value) -> Result<Value, String> {
        Err("recovery: this host has no leased temperature restore lane".to_owned())
    }
    /// Wait for the adapter to settle, bounded by `deadline`.
    fn wait_idle(&self, deadline: std::time::Duration) -> bool;
    /// True while another apply still owns a write.
    fn write_in_flight(&self) -> bool;
    /// Called once the card is proven at stock, before any success is
    /// reported. Hosts use it to drop session-only display masks (for example
    /// the Alchemist frequency-offset guard) so the next renderer read is the
    /// driver's own value; the default does nothing.
    fn stock_proven(&self, _t: &RecoveryTarget) {}
    /// Live Sysman sustained and burst. Non-A380 hardware returns `Ok(None)`
    /// and does not touch Sysman.
    fn read_a380_power_pair(&self, _t: &RecoveryTarget) -> Result<Option<A380PowerPair>, String> {
        Ok(None)
    }
    /// One corrective write of the captured stock pair and the IGCL Default.
    /// Non-A380 hardware does nothing.
    fn restore_a380_stock_power(
        &self,
        _t: &RecoveryTarget,
        _stock: &A380StockPowerRestore,
    ) -> Result<(), String> {
        Ok(())
    }
}

/// Prove the target is already at the driver's stock defaults. The verdict
/// comes only from the witness and the state read with it; a successful write
/// never decides anything.
pub fn prove_stock(hw: &dyn RecoveryHardware, t: &RecoveryTarget) -> Result<StockVerdict, String> { prove_stock_inner(hw, t, None) }

#[allow(dead_code)]
pub(crate) fn prove_stock_logged(hw: &dyn RecoveryHardware, t: &RecoveryTarget, log: &mut RecoveryEvidenceLog) -> Result<StockVerdict, String> { prove_stock_inner(hw, t, Some(log)) }

fn prove_stock_inner(hw: &dyn RecoveryHardware, t: &RecoveryTarget, log: Option<&mut RecoveryEvidenceLog>) -> Result<StockVerdict, String> {
    let (_, verdict, _) = read_evidence_logged(hw, t, RecoveryReadPhase::InitialProve, log)?;
    Ok(verdict)
}

fn read_verdict(verdict: StockVerdict) -> RecoveryReadVerdict {
    match verdict { StockVerdict::Stock => RecoveryReadVerdict::Stock, StockVerdict::NotStock(reason) => RecoveryReadVerdict::NotStock(reason), StockVerdict::Unprovable(reason) => RecoveryReadVerdict::Unprovable(reason) }
}

fn read_evidence_logged(hw: &dyn RecoveryHardware, t: &RecoveryTarget, phase: RecoveryReadPhase, mut log: Option<&mut RecoveryEvidenceLog>) -> Result<(RecoveryEvidence, StockVerdict, Option<u64>), String> {
    let seq = match log.as_deref_mut() { Some(log) => Some(log.allocate_seq()?), None => None };
    match hw.evidence(t) {
        Ok(evidence) => {
            let verdict = judge_stock(hw, t, &evidence.witness, &evidence.state);
            if let (Some(log), Some(seq)) = (log.as_deref_mut(), seq) {
                log.witness = Some(evidence.witness.clone());
                log.reads.push(RecoveryReadRecord { seq, source: RecoveryReadSource::Evidence, phase, device_key: t.device_key().to_owned(), result: RecoveryReadResult::Ok { state: evidence.state.clone(), verdict: Some(read_verdict(verdict.clone())) } });
            }
            Ok((evidence, verdict, seq))
        }
        Err(error) => {
            if let (Some(log), Some(seq)) = (log.as_deref_mut(), seq) { log.reads.push(RecoveryReadRecord { seq, source: RecoveryReadSource::Evidence, phase, device_key: t.device_key().to_owned(), result: RecoveryReadResult::Error { error: error.clone() } }); }
            Err(error)
        }
    }
}

/// Revalidate through the hardware's own inventory so fake IO and the live
/// broker prove the same thing. Production `inventory()` is
/// `list_devices_merged()`, which is exactly what `RecoveryTarget::revalidate`
/// reads.
fn revalidate_with(hw: &dyn RecoveryHardware, t: &RecoveryTarget) -> Result<(), String> {
    let rows = hw.inventory()?;
    t.revalidate_in(&rows)
}

fn unprovable_restore(reason: &str) -> String {
    format!("recovery: stock cannot be proven: {reason}")
}

/// A second consecutive Stock prove from a fresh identity-bound read.
/// The caller clears the VF cleanup latch only when this returns Stock;
/// a single prove (including prove_stock) never clears it.
fn confirmation_stock_prove(hw: &dyn RecoveryHardware, t: &RecoveryTarget, witness: &RecoveryWitness, log: Option<&mut RecoveryEvidenceLog>) -> Result<(StockVerdict, Option<u64>), String> {
    revalidate_with(hw, t)?;
    let (_, verdict, seq) = read_state_logged(hw, t, RecoveryReadPhase::Confirmation, Some(witness), log)?;
    Ok((verdict.expect("confirmation read is judged"), seq))
}

fn read_state_logged(hw: &dyn RecoveryHardware, t: &RecoveryTarget, phase: RecoveryReadPhase, witness: Option<&RecoveryWitness>, mut log: Option<&mut RecoveryEvidenceLog>) -> Result<(Value, Option<StockVerdict>, Option<u64>), String> {
    let seq = match log.as_deref_mut() { Some(log) => Some(log.allocate_seq()?), None => None };
    match hw.read_state(t) {
        Ok(state) => {
            let verdict = witness.map(|witness| judge_stock(hw, t, witness, &state));
            if let (Some(log), Some(seq)) = (log.as_deref_mut(), seq) {
                log.reads.push(RecoveryReadRecord { seq, source: RecoveryReadSource::State, phase, device_key: t.device_key().to_owned(), result: RecoveryReadResult::Ok { state: state.clone(), verdict: verdict.clone().map(read_verdict) } });
            }
            Ok((state, verdict, seq))
        }
        Err(error) => {
            if let (Some(log), Some(seq)) = (log.as_deref_mut(), seq) { log.reads.push(RecoveryReadRecord { seq, source: RecoveryReadSource::State, phase, device_key: t.device_key().to_owned(), result: RecoveryReadResult::Error { error: error.clone() } }); }
            Err(error)
        }
    }
}

/// The last step before any restore success: the core frequency offset is an
/// OFFSET, so stock is exactly ZERO - never merely whatever the driver's
/// property block calls its `Default`. A driver that reports the applied
/// offset as its own default would otherwise prove "stock" while the offset
/// stays applied. A non-zero fresh read is corrected once through the
/// per-control patch lane and re-read; a failed write or a residual offset is
/// an error, never a success.
fn settle_core_offset(hw: &dyn RecoveryHardware, t: &RecoveryTarget, witness: &RecoveryWitness, mut log: Option<&mut RecoveryEvidenceLog>) -> Result<(), String> {
    if !matches!(
        witness.control("gpuFreqOffsetMhz"),
        Some(ControlRead::Supported { .. })
    ) {
        // The driver exposes no core offset: there is nothing to write and
        // nothing to prove.
        return Ok(());
    }
    let offset = |state: &Value| state.get("gpuFreqOffsetMhz").and_then(Value::as_f64);
    let (state, _, _) = read_state_logged(hw, t, RecoveryReadPhase::CoreOffset, None, log.as_deref_mut())?;
    let Some(value) = offset(&state) else {
        return Err("recovery: the core frequency offset could not be read back".to_owned());
    };
    if auto_oc::stock_matches(0.0, value) {
        return Ok(());
    }
    hw.patch_reset(t, &json!({"gpuFreqOffsetMhz": 0.0}))
        .map_err(|error| {
            format!(
                "recovery: the core frequency offset ({value} MHz) could not be written back to 0: {error}"
            )
        })?;
    let (after, _, _) = read_state_logged(hw, t, RecoveryReadPhase::CoreOffset, None, log.as_deref_mut())?;
    match offset(&after) {
        Some(value) if auto_oc::stock_matches(0.0, value) => Ok(()),
        Some(value) => Err(format!(
            "recovery: the core frequency offset is still {value} MHz after writing 0"
        )),
        None => Err(
            "recovery: the core frequency offset could not be read back after writing 0"
                .to_owned(),
        ),
    }
}

/// Finish a proven restore: settle the one control whose driver default is an
/// offset, then clear the VF cleanup latch and any host display mask only now.
fn settle_stock(hw: &dyn RecoveryHardware, t: &RecoveryTarget, witness: &RecoveryWitness, log: Option<&mut RecoveryEvidenceLog>) -> Result<StockVerdict, String> {
    settle_core_offset(hw, t, witness, log)?;
    super::vf_apply::clear_cleanup_latch_for_device(t.device_key());
    hw.stock_proven(t);
    Ok(StockVerdict::Stock)
}

const A380_PCI_DEVICE_ID: u32 = 0x56a5;

fn is_a380_target(t: &RecoveryTarget) -> bool {
    t.fingerprint().pci_device_id == A380_PCI_DEVICE_ID
}

fn igcl_power_default(witness: &RecoveryWitness) -> Option<f64> {
    match witness.control("powerLimitW") {
        Some(ControlRead::Supported { default: Some(default) }) if default.is_finite() => Some(*default),
        _ => None,
    }
}

fn a380_stock_restore_request(t: &RecoveryTarget, witness: &RecoveryWitness) -> Option<A380StockPowerRestore> {
    if !is_a380_target(t) { return None; }
    let A380StockPower::Captured { sustained_w, burst_w } = witness.a380_stock_power.as_ref()? else {
        return None;
    };
    Some(A380StockPowerRestore {
        sustained_w: *sustained_w,
        burst_w: *burst_w,
        igcl_default_w: igcl_power_default(witness)?,
    })
}

fn a380_power_triple_differs(
    hw: &dyn RecoveryHardware,
    t: &RecoveryTarget,
    witness: &RecoveryWitness,
    state: &Value,
) -> bool {
    let Some(stock) = a380_stock_restore_request(t, witness) else { return false; };
    let igcl = state.get("powerLimitW").and_then(Value::as_f64);
    let igcl_matches = igcl.is_some_and(|actual| auto_oc::stock_matches(stock.igcl_default_w, actual));
    let pair_matches = match hw.read_a380_power_pair(t) {
        Ok(Some(pair)) => {
            super::sysman_power::same_power_value(pair.sustained_w, stock.sustained_w)
                && super::sysman_power::same_power_value(pair.burst_w, stock.burst_w)
        }
        _ => false,
    };
    !igcl_matches || !pair_matches
}

/// IGCL stock proof plus, for an A380 with an independently trusted Sysman pair,
/// milliwatt equality of sustained and burst. Missing provenance is Unprovable:
/// current values and scalar defaults are never promoted to pair defaults.
fn judge_stock(
    hw: &dyn RecoveryHardware,
    t: &RecoveryTarget,
    witness: &RecoveryWitness,
    state: &Value,
) -> StockVerdict {
    if is_a380_target(t) {
        match &witness.a380_stock_power {
            Some(A380StockPower::Unreadable { field }) => {
                return StockVerdict::Unprovable(format!(
                    "{field} could not be read; stock power was not guessed"
                ));
            }
            None => {
                return StockVerdict::Unprovable(
                    "sustainedW and burstW factory defaults have no trusted provenance; stock power was not guessed".into(),
                );
            }
            _ => {}
        }
    }
    let base = witness.prove(state, t.device_key());
    let Some(A380StockPower::Captured { sustained_w, burst_w }) = &witness.a380_stock_power else {
        return base;
    };
    if !is_a380_target(t) || matches!(base, StockVerdict::Unprovable(_)) {
        return base;
    }
    match hw.read_a380_power_pair(t) {
        Ok(Some(pair)) => {
            if !super::sysman_power::same_power_value(pair.sustained_w, *sustained_w) {
                return StockVerdict::NotStock(format!(
                    "sustainedW is {}, stock is {sustained_w}",
                    pair.sustained_w
                ));
            }
            if !super::sysman_power::same_power_value(pair.burst_w, *burst_w) {
                return StockVerdict::NotStock(format!(
                    "burstW is {}, stock is {burst_w}",
                    pair.burst_w
                ));
            }
            base
        }
        Ok(None) | Err(_) => StockVerdict::Unprovable(
            "sustainedW and burstW could not be read; stock power was not guessed".into(),
        ),
    }
}

// Unlike prove(), this checks every supported control: a first mismatch must
// not hide an unreadable later control. The approved exception permits an
// indeterminate GPU lock, but no other indeterminate control.
fn a380_unknown_pair_reset_eligible(witness: &RecoveryWitness, state: &Value, t: &RecoveryTarget) -> bool {
    if !is_a380_target(t) || witness.a380_stock_power.is_some()
        || witness.device_key != t.device_key()
        || !matches!(witness.control("powerLimitW"), Some(ControlRead::Supported { default: Some(v) }) if v.is_finite())
    { return false; }
    for &control in &CONTROL_KEYS {
        let Some(ControlRead::Supported { default }) = witness.control(control) else { continue; };
        if control != "gpuLock" && !default.is_some_and(f64::is_finite) { return false; }
        let readable = match control {
            "gpuLock" => true,
            "vfCurve" => matches!(&witness.vf, VfDefault::Supported { stock: Some(stock) } if stock.len() >= 2 && stock.iter().all(|p| p.voltage_v.is_finite() && p.freq_mhz.is_finite()))
                && state.get("vfCurve").and_then(parse_curve).is_some(),
            "fan" => matches!(state.get("fanMode").and_then(Value::as_str), Some("auto" | "fixed" | "curve")),
            _ => state.get(control).and_then(Value::as_f64).is_some_and(f64::is_finite),
        };
        if !readable { return false; }
    }
    true
}

fn a380_lock_indeterminate(witness: &RecoveryWitness, state: &Value) -> bool {
    matches!(witness.control("gpuLock"), Some(ControlRead::Supported { .. }))
        && !state.get("gpuLock").is_some_and(|lock| {
            ["voltageV", "freqMhz"].iter().all(|key| lock.get(key).and_then(Value::as_f64).is_some_and(f64::is_finite))
        })
}

fn readable_a380_pair(hw: &dyn RecoveryHardware, t: &RecoveryTarget) -> bool {
    matches!(hw.read_a380_power_pair(t), Ok(Some(pair))
        if super::sysman_power::same_power_value(pair.sustained_w, pair.sustained_w)
        && super::sysman_power::same_power_value(pair.burst_w, pair.burst_w))
}

/// The one approved A770 fan recovery exception: after a successful driver
/// reset, a fan mode left on curve/fixed can be the ONLY remaining mismatch.
/// This requires A770 PCI 0x56a0, a controllable fan, a readable non-auto fan
/// mode, and a full stock proof of every other supported control (VF
/// included) once fan is assumed auto. It decides nothing about writes.
fn sole_fan_curve_mismatch(t: &RecoveryTarget, witness: &RecoveryWitness, state: &Value) -> bool {
    if t.fingerprint().pci_device_id != 0x56a0 { return false; }
    if witness.fan != FanSupport::Supported
        || !matches!(witness.control("fan"), Some(ControlRead::Supported { .. })) {
        return false;
    }
    if !matches!(state.get("fanMode").and_then(Value::as_str), Some("curve" | "fixed")) { return false; }
    let mut fan_auto = state.clone();
    if let Some(map) = fan_auto.as_object_mut() { map.insert("fanMode".into(), json!("auto")); }
    witness.prove(&fan_auto, t.device_key()) == StockVerdict::Stock
}

/// Drive the target back to stock and prove it from the read-back.
///
/// Order is fixed: evidence, prove, then revalidate and reset when warranted.
/// The narrowly gated A380 unknown-provenance case also attempts reset, but
/// cannot succeed without independent stock proof. A successful driver reset is
/// necessary to choose the fallback arm but never sufficient: every arm ends
/// with a read-back verdict, and `Unprovable` is always an error.
pub fn restore_stock(hw: &dyn RecoveryHardware, t: &RecoveryTarget) -> Result<StockVerdict, String> { restore_stock_inner(hw, t, None) }

#[allow(dead_code)]
pub(crate) fn restore_stock_logged(hw: &dyn RecoveryHardware, t: &RecoveryTarget, log: &mut RecoveryEvidenceLog) -> Result<StockVerdict, String> { restore_stock_inner(hw, t, Some(log)) }

fn record_warning_error(log: Option<&mut RecoveryEvidenceLog>, state: RecoveryWarningState, message: String, read_seqs: Vec<u64>, stock_verdict: Option<RecoveryWarningStockVerdict>) -> String {
    if let Some(log) = log {
        let warning = RecoveryPartialResetWarningRecord { state, reason: message.clone(), read_seqs, write_attempted: true, stock_verdict };
        if let Err(error) = log.record_warning(warning) { return format!("{message}; recovery evidence warning not recorded: {error}"); }
    }
    message
}

fn restore_stock_inner(hw: &dyn RecoveryHardware, t: &RecoveryTarget, mut log: Option<&mut RecoveryEvidenceLog>) -> Result<StockVerdict, String> {
    let (evidence, verdict, _) = read_evidence_logged(hw, t, RecoveryReadPhase::RestoreInitial, log.as_deref_mut())?;
    let RecoveryEvidence { witness, state } = evidence;
    let mut unknown_pair_reset = false;
    match verdict {
        StockVerdict::Stock => return match confirmation_stock_prove(hw, t, &witness, log.as_deref_mut())? {
            (StockVerdict::Stock, _) => settle_stock(hw, t, &witness, log),
            (StockVerdict::Unprovable(reason), _) => Err(unprovable_restore(&reason)),
            (StockVerdict::NotStock(reason), _) => Err(format!("recovery: {reason}. The confirmation read did not prove stock")),
        },
        StockVerdict::Unprovable(reason) => {
            if !a380_unknown_pair_reset_eligible(&witness, &state, t) { return Err(unprovable_restore(&reason)); }
            revalidate_with(hw, t)?;
            if !readable_a380_pair(hw, t) { return Err(unprovable_restore("sustainedW and burstW could not be read")); }
            unknown_pair_reset = true;
        }
        StockVerdict::NotStock(_) => {}
    }
    revalidate_with(hw, t)?;
    let reset = hw.driver_reset(t);
    if let Some(log) = log.as_deref_mut() {
        match &reset {
            Ok(DriverReset::Reset) => { log.driver_reset = Some(RecoveryDriverResetRecord::Reset); log.waiver = Some(RecoveryWaiverRecord::Discarded); }
            Ok(DriverReset::Unavailable) => { log.driver_reset = Some(RecoveryDriverResetRecord::Unavailable); log.waiver = Some(RecoveryWaiverRecord::Discarded); }
            Err(error) => { log.driver_reset = Some(RecoveryDriverResetRecord::Error(error.clone())); log.waiver = Some(RecoveryWaiverRecord::Unavailable); }
        }
    }
    let reset = reset?;
    if unknown_pair_reset {
        if matches!(reset, DriverReset::Unavailable) {
            return Err("recovery: the driver reset is unavailable. Full stock is unverified. No corrective power write was sent.".into());
        }
        if let Err(error) = revalidate_with(hw, t) {
            let message = format!("recovery: reset attempted. Full stock is unverified. The GPU may be partly reset: {error}");
            return Err(record_warning_error(log, RecoveryWarningState::Unprovable, message, vec![], None));
        }
        let (post_state, _, seq) = match read_state_logged(hw, t, RecoveryReadPhase::PostReset, Some(&witness), log.as_deref_mut()) {
            Ok(read) => read,
            Err(error) => {
                let message = format!("recovery: reset attempted. Full stock is unverified. The GPU may be partly reset: {error}");
                return Err(record_warning_error(log, RecoveryWarningState::Unprovable, message, vec![], None));
            }
        };
        let pair_readable = readable_a380_pair(hw, t);
        let reason = if !pair_readable { "sustainedW and burstW could not be read" }
            else if !a380_unknown_pair_reset_eligible(&witness, &post_state, t) { "post-reset control readback is incomplete" }
            else if matches!(witness.prove(&post_state, t.device_key()), StockVerdict::NotStock(_)) { "one or more controls remain away from their defaults" }
            else if a380_lock_indeterminate(&witness, &state) || a380_lock_indeterminate(&witness, &post_state) { "GPU lock state is indeterminate and factory sustained/burst defaults lack trusted provenance" }
            else { "factory sustained/burst defaults lack trusted provenance" };
        let message = format!("recovery: reset attempted. Full stock is unverified ({reason}). The GPU may be partly reset");
        return Err(record_warning_error(log, RecoveryWarningState::Unprovable, message, seq.into_iter().collect(), if seq.is_some() { Some(RecoveryWarningStockVerdict::Unprovable) } else { None }));
    }
    match reset {
        DriverReset::Reset => {
            let mut last = String::new();
            let mut last_seq = None;
            let mut power_patched = false;
            for attempt in 0..6 {
                if attempt > 0 { std::thread::sleep(std::time::Duration::from_millis(200)); }
                // The reset can reorder or re-enumerate the inventory; the read-back must still belong to the same adapter.
                revalidate_with(hw, t)?;
                let (state, post_reset, post_seq) = read_state_logged(hw, t, RecoveryReadPhase::PostReset, Some(&witness), log.as_deref_mut())?;
                match post_reset.expect("post-reset read is judged") {
                    StockVerdict::Stock => match confirmation_stock_prove(hw, t, &witness, log.as_deref_mut())? {
                        (StockVerdict::Stock, _) => return settle_stock(hw, t, &witness, log),
                        (StockVerdict::Unprovable(reason), _) => return Err(unprovable_restore(&reason)),
                        (StockVerdict::NotStock(reason), seq) => { last = reason; last_seq = seq; }
                    },
                    StockVerdict::Unprovable(reason) => return Err(unprovable_restore(&reason)),
                    StockVerdict::NotStock(reason) => {
                        if !power_patched {
                            if let Some(stock) = a380_stock_restore_request(t, &witness) {
                                if a380_power_triple_differs(hw, t, &witness, &state) {
                                    power_patched = true;
                                    if let Err(error) = hw.restore_a380_stock_power(t, &stock) {
                                        let message = format!("recovery: the A380 stock power patch failed: {error}. No further power write was sent");
                                        return Err(record_warning_error(log.as_deref_mut(), RecoveryWarningState::Unprovable, message, vec![], None));
                                    }
                                    revalidate_with(hw, t)?;
                                    let (_, after_verdict, after_seq) = read_state_logged(hw, t, RecoveryReadPhase::PostReset, Some(&witness), log.as_deref_mut())?;
                                    match after_verdict.expect("A380 power-patch read is judged") {
                                        StockVerdict::Stock => match confirmation_stock_prove(hw, t, &witness, log.as_deref_mut())? {
                                            (StockVerdict::Stock, _) => return settle_stock(hw, t, &witness, log),
                                            (StockVerdict::Unprovable(reason), _) => return Err(unprovable_restore(&reason)),
                                            (StockVerdict::NotStock(reason), seq) => {
                                                let message = format!("recovery: {reason}. The GPU may be partly reset");
                                                return Err(record_warning_error(log.as_deref_mut(), RecoveryWarningState::Possible, message, seq.into_iter().collect(), Some(RecoveryWarningStockVerdict::NotStock)));
                                            }
                                        },
                                        StockVerdict::Unprovable(reason) => return Err(unprovable_restore(&reason)),
                                        StockVerdict::NotStock(reason) => {
                                            // One patch already ran. Keep the remaining
                                            // post-reset reads; a later read may settle
                                            // without a second power write.
                                            last = reason;
                                            last_seq = after_seq;
                                            continue;
                                        }
                                    }
                                }
                            }
                        }
                        if sole_fan_curve_mismatch(t, &witness, &state) {
                            revalidate_with(hw, t)?;
                            if let Err(error) = hw.patch_reset(t, &json!({"fanMode": "auto"})) {
                                let message = format!("recovery: the driver reset succeeded, but the guarded fan Auto patch failed: {error}. The GPU may be partly reset and the fan state is unverified");
                                return Err(record_warning_error(log.as_deref_mut(), RecoveryWarningState::Unprovable, message, vec![], None));
                            }
                            revalidate_with(hw, t)?;
                            let (_, after_verdict, after_seq) = read_state_logged(hw, t, RecoveryReadPhase::FanPatch, Some(&witness), log.as_deref_mut())?;
                            match after_verdict.expect("fan-patch read is judged") {
                                StockVerdict::Stock => match confirmation_stock_prove(hw, t, &witness, log.as_deref_mut())? {
                                    (StockVerdict::Stock, _) => return settle_stock(hw, t, &witness, log),
                                    (StockVerdict::Unprovable(reason), _) => return Err(unprovable_restore(&reason)),
                                    (StockVerdict::NotStock(reason), seq) => {
                                        let message = format!("recovery: the confirmation read after the fan Auto patch did not prove stock ({reason}). The GPU may be partly reset");
                                        return Err(record_warning_error(log.as_deref_mut(), RecoveryWarningState::Possible, message, seq.into_iter().collect(), Some(RecoveryWarningStockVerdict::NotStock)));
                                    }
                                },
                                StockVerdict::Unprovable(reason) => return Err(unprovable_restore(&reason)),
                                StockVerdict::NotStock(reason) => {
                                    let message = format!("recovery: the fan Auto patch did not prove full stock ({reason}). The GPU may be partly reset");
                                    return Err(record_warning_error(log.as_deref_mut(), RecoveryWarningState::Possible, message, after_seq.into_iter().collect(), Some(RecoveryWarningStockVerdict::NotStock)));
                                }
                            }
                        }
                        last = reason; last_seq = post_seq;
                    }
                }
            }
            let message = format!("recovery: stock was not proven after the driver reset ({last}). The GPU may be partly reset");
            Err(record_warning_error(log, RecoveryWarningState::Possible, message, last_seq.into_iter().collect(), Some(RecoveryWarningStockVerdict::NotStock)))
        }
        DriverReset::Unavailable => {
            let mut settings = reset_settings_from_witness(&witness, &state);
            let a380_power = a380_stock_restore_request(t, &witness);
            if a380_power.is_some() {
                if let Some(map) = settings.as_object_mut() { map.remove("powerLimitW"); }
            }
            let state = hw.patch_reset(t, &settings)?;
            if let Some(stock) = a380_power {
                if let Err(error) = hw.restore_a380_stock_power(t, &stock) {
                    let message = format!("recovery: the A380 stock power patch failed: {error}. No further power write was sent");
                    return Err(record_warning_error(log, RecoveryWarningState::Unprovable, message, vec![], None));
                }
                revalidate_with(hw, t)?;
                let (_, after_verdict, after_seq) = read_state_logged(hw, t, RecoveryReadPhase::PostReset, Some(&witness), log.as_deref_mut())?;
                return match after_verdict.expect("A380 unavailable power read is judged") {
                    StockVerdict::Stock => match confirmation_stock_prove(hw, t, &witness, log.as_deref_mut())? {
                        (StockVerdict::Stock, _) => settle_stock(hw, t, &witness, log),
                        (StockVerdict::Unprovable(reason), _) => Err(unprovable_restore(&reason)),
                        (StockVerdict::NotStock(reason), seq) => {
                            let message = format!("recovery: {reason}. The GPU may be partly reset");
                            Err(record_warning_error(log, RecoveryWarningState::Possible, message, seq.into_iter().collect(), Some(RecoveryWarningStockVerdict::NotStock)))
                        }
                    },
                    StockVerdict::Unprovable(reason) => Err(unprovable_restore(&reason)),
                    StockVerdict::NotStock(reason) => {
                        let message = format!("recovery: {reason}. The GPU may be partly reset");
                        Err(record_warning_error(log, RecoveryWarningState::Possible, message, after_seq.into_iter().collect(), Some(RecoveryWarningStockVerdict::NotStock)))
                    }
                };
            }
            match witness.prove(&state, t.device_key()) {
                StockVerdict::Stock => match confirmation_stock_prove(hw, t, &witness, log.as_deref_mut())? {
                    (StockVerdict::Stock, _) => settle_stock(hw, t, &witness, log),
                    (StockVerdict::Unprovable(reason), _) => Err(unprovable_restore(&reason)),
                    (StockVerdict::NotStock(reason), seq) => {
                        let message = format!("recovery: {reason}. The GPU may be partly reset");
                        Err(record_warning_error(log, RecoveryWarningState::Possible, message, seq.into_iter().collect(), Some(RecoveryWarningStockVerdict::NotStock)))
                    }
                },
                StockVerdict::Unprovable(reason) => Err(unprovable_restore(&reason)),
                StockVerdict::NotStock(reason) => {
                    let message = format!("recovery: {reason}. The GPU may be partly reset");
                    Err(record_warning_error(log, RecoveryWarningState::Unprovable, message, vec![], None))
                }
            }
        }
    }
}

/// Drive the target back to a recorded last-known-good tuple.
///
/// An LKG is a positive record of control values the card already ran, so the
/// restore is a direct patch - at most TWO writes on the apply FIFO: every
/// scalar control (and the fan mode) in one `apply-settings`, then the VF curve
/// alone, so a curve failure cannot re-write or roll back scalars that already
/// landed. The first failure stops the restore and is returned. Each call is
/// bound to the target's canonical identity by the apply's `expectedTarget`,
/// and the caller's read-back decides whether the tuple is live; the write's
/// own reply is never proof.
///
/// The curve write is a REFERENCED write, never an absolute one. Immediately
/// before it, this reads the card's live tuple (one identity-bound read) and
/// the driver's stock curve, then asks `LkgTuple::curve_settings` for the
/// documented shape: reset intent when the recorded curve is stock-equivalent,
/// otherwise `{vfCurve, vfCurveBaseline: <that live read>,
/// vfCurveSearchAdmission: true}` - the same shape the working apply path
/// uses. A live curve that cannot be read (or no longer matches the recorded
/// point count) fails the restore instead of writing an origin-bound curve.
pub fn restore_lkg(
    hw: &dyn RecoveryHardware,
    t: &RecoveryTarget,
    tuple: &super::tuning_lkg::LkgTuple,
) -> Result<(), String> {
    if let Some(settings) = tuple.settings() {
        hw.patch_reset(t, &settings)?;
    }
    if tuple.vf_curve.is_none() {
        return Ok(());
    }
    let state = hw.read_state(t)?;
    let curve_of = |key: &str| {
        state.get(key).and_then(|value| {
            serde_json::from_value::<Vec<super::vf_curve::VfCurvePoint>>(value.clone()).ok()
        })
    };
    let live = curve_of("vfCurve");
    let stock = curve_of("vfCurveDefault");
    if let Some(settings) = tuple.curve_settings(live.as_deref(), stock.as_deref())? {
        hw.patch_reset(t, &settings)?;
    }
    Ok(())
}

/// Build the per-control reset patch for drivers that export no whole-device
/// reset.
///
/// Every written value is the driver's own RAW `Default` captured by the
/// witness; an exposed control whose default could not be read is simply
/// omitted. `gpuLock` is omitted because a per-control patch cannot express
/// "clear the lock" (the proof after the patch reports it instead of assuming
/// success), and `vfCurve` comes from the state's `vfCurveDefault` - the same
/// stock curve the witness judged. The fan returns to auto only when the
/// driver reports it controllable.
pub fn reset_settings_from_witness(witness: &RecoveryWitness, state: &Value) -> Value {
    let mut settings = serde_json::Map::new();
    for &control in &CONTROL_KEYS {
        let Some(ControlRead::Supported {
            default: Some(default),
        }) = witness.control(control).copied()
        else {
            continue;
        };
        if matches!(control, "gpuLock" | "vfCurve" | "fan") {
            continue;
        }
        if default.is_finite() {
            settings.insert(control.to_owned(), json!(default));
        }
    }
    if matches!(
        witness.control("vfCurve"),
        Some(ControlRead::Supported { .. })
    ) {
        if let Some(default) = state.get("vfCurveDefault").filter(|value| !value.is_null()) {
            settings.insert("vfCurve".to_owned(), default.clone());
            settings.insert("vfCurveResetToDefault".to_owned(), json!(true));
        }
    }
    if witness.fan == FanSupport::Supported {
        settings.insert("fanMode".to_owned(), json!("auto"));
    }
    Value::Object(settings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::gpu_capabilities::{map_capabilities, map_state, DriverReset};
    use crate::backend::igcl_raw::{
        ctl_fan_config_t, ctl_oc_properties_t, ctl_oc_vf_pair_t, ctl_voltage_frequency_point_t,
    };
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;

    #[test]
    fn prove_lock_pins_a_set_pair_as_not_stock_and_a_zero_pair_as_stock() {
        assert_eq!(prove_lock(&json!({})), None);
        assert_eq!(prove_lock(&json!({"gpuLock": null})), None);
        assert_eq!(
            prove_lock(&json!({"gpuLock": {"voltageV": 0, "freqMhz": 0}})),
            None,
            "a zero pair is the driver's unlocked reading"
        );
        assert_eq!(
            prove_lock(&json!({"gpuLock": {"freqMhz": 2600, "voltageV": 1}})),
            Some(StockVerdict::NotStock(
                "gpuLock is set ({\"freqMhz\":2600,\"voltageV\":1})".to_owned()
            ))
        );
    }

    fn control(
        supported: bool,
        units: i32,
        default: f64,
        min: f64,
        max: f64,
    ) -> ctl_oc_control_info_t {
        let mut info: ctl_oc_control_info_t = unsafe { std::mem::zeroed() };
        info.bSupported = u8::from(supported);
        info.units = units;
        info.Default = default;
        info.min = min;
        info.max = max;
        info.step = 1.0;
        info
    }

    fn point(voltage: u32, frequency: u32) -> ctl_voltage_frequency_point_t {
        ctl_voltage_frequency_point_t {
            Voltage: voltage,
            Frequency: frequency,
        }
    }

    fn vf_pair(voltage: f64, frequency: f64) -> ctl_oc_vf_pair_t {
        let mut pair: ctl_oc_vf_pair_t = unsafe { std::mem::zeroed() };
        pair.Voltage = voltage;
        pair.Frequency = frequency;
        pair
    }

    fn fan_config(mode: i32) -> ctl_fan_config_t {
        let mut config: ctl_fan_config_t = unsafe { std::mem::zeroed() };
        config.mode = mode;
        config
    }

    fn empty_snapshot() -> ControlSnapshot {
        ControlSnapshot {
            oc: unsafe { std::mem::zeroed::<ctl_oc_properties_t>() },
            fan: unsafe { std::mem::zeroed() },
            fan_config: None,
            power_limit: None,
            temp_limit: None,
            voltage_offset: None,
            frequency_offset: None,
            vram_freq: None,
            gpu_lock: None,
            vf_stock: None,
            vf_live: None,
            gpu_lock_symbol: false,
        }
    }

    fn device() -> Value {
        json!({
            "id": 0,
            "name": "Intel Arc A770",
            "deviceKey": "pci:0x8086:0x56a0",
            "memType": "GDDR6",
            "pciDeviceId": "0x000056a0",
            "pciSubsysVendorId": 0x1025,
            "pciSubsysId": 0xB102,
            "driverVersion": "0x00000000",
            "bdf": {"bus": 3, "device": 0, "function": 0},
        })
    }

    fn device_key() -> &'static str {
        "pci:0x8086:0x56a0"
    }

    /// A770 Intel Limited Edition: the stock device row clamps the power
    /// ceiling to 228 W even though this card's driver reports a higher value.
    fn limited_edition_device() -> Value {
        json!({
            "id": 0,
            "name": "Intel Arc A770",
            "deviceKey": "pci:0x8086:0x56a0",
            "memType": "GDDR6",
            "pciDeviceId": "0x000056a0",
            "pciSubsysVendorId": 0x8086,
            "pciSubsysId": 0x0000,
            "driverVersion": "0x00000000",
            "bdf": {"bus": 3, "device": 0, "function": 0},
        })
    }

    fn trap_snapshot() -> ControlSnapshot {
        let mut snapshot = empty_snapshot();
        // The trap: the driver exposes the power limit and carries a Default
        // in its property block, yet the value getter returns nothing.
        snapshot.oc.powerLimit = control(true, 11, 100.0, 50.0, 150.0);
        snapshot.power_limit = None;
        snapshot.oc.gpuFrequencyOffset = control(true, 0, 0.0, -100.0, 100.0);
        snapshot.frequency_offset = Some(0.0);
        // Percent-shaped voltage (units 11) also disables the fixed lock.
        snapshot.oc.gpuVoltageOffset = control(false, 11, 0.0, 0.0, 0.0);
        snapshot.gpu_lock_symbol = true;
        snapshot.gpu_lock = None;
        snapshot.vf_stock = None;
        snapshot.fan.canControl = 0;
        snapshot
    }

    fn readable_snapshot() -> ControlSnapshot {
        let mut snapshot = empty_snapshot();
        snapshot.oc.bSupported = 1;
        snapshot.oc.powerLimit = control(true, 11, 100.0, 50.0, 150.0);
        snapshot.power_limit = Some(100.0);
        snapshot.oc.temperatureLimit = control(true, 5, 90.0, 50.0, 100.0);
        snapshot.temp_limit = Some(90.0);
        snapshot.oc.gpuVoltageOffset = control(true, 13, -50.0, -300.0, 100.0);
        snapshot.voltage_offset = Some(-50.0);
        snapshot.oc.gpuFrequencyOffset = control(true, 0, 0.0, -100.0, 100.0);
        snapshot.frequency_offset = Some(0.0);
        snapshot.oc.vramMemSpeedLimit = control(true, 1, 0.0, -500.0, 500.0);
        snapshot.vram_freq = Some(0.0);
        snapshot.gpu_lock_symbol = true;
        snapshot.gpu_lock = Some(vf_pair(0.0, 0.0));
        snapshot.oc.gpuVFCurveVoltageLimit = control(true, 13, 0.0, 500.0, 1200.0);
        snapshot.oc.gpuVFCurveFrequencyLimit = control(true, 0, 0.0, 300.0, 3000.0);
        snapshot.vf_stock = Some(vec![point(700, 1200), point(800, 2400), point(900, 2500)]);
        snapshot.vf_live = snapshot.vf_stock.clone();
        snapshot.fan.canControl = 1;
        snapshot.fan_config = Some(fan_config(0));
        snapshot
    }

    #[test]
    fn a_supported_but_unreadable_power_limit_is_unprovable_not_stock() {
        let snapshot = trap_snapshot();
        let device = device();
        let caps = map_capabilities(&snapshot, &device, "stock", false, None);
        // Trap: the interactive mapper gates support on "the getter worked",
        // so a driver that exposes the control but refuses the read reports
        // both the power limit and the fixed lock as unsupported. The witness
        // must still refuse to call this state stock.
        assert_eq!(caps["controls"]["powerLimit"], json!(false));
        assert_eq!(caps["controls"]["gpuLock"], json!(false));
        let witness = RecoveryWitness::from_snapshot(&snapshot, &device);
        assert_eq!(
            witness.control("powerLimitW"),
            Some(&ControlRead::Supported { default: None })
        );
        let defaults = map_state(&snapshot, &device);
        let verdict = witness.prove(&defaults, device_key());
        assert!(
            matches!(verdict, StockVerdict::Unprovable(_)),
            "unreadable default must be Unprovable, got {verdict:?}"
        );
        assert_eq!(
            verdict,
            unreadable_default("powerLimitW"),
            "the first unprovable control names the reason"
        );
        let mut raised = defaults.clone();
        raised["powerLimitW"] = json!(140.0);
        let verdict = witness.prove(&raised, device_key());
        assert!(
            matches!(verdict, StockVerdict::Unprovable(_)),
            "a raised unreadable-default control must stay Unprovable, got {verdict:?}"
        );
    }

    #[test]
    fn the_witness_default_is_the_raw_driver_default_not_the_clamped_range() {
        let mut snapshot = empty_snapshot();
        snapshot.oc.bSupported = 1;
        // A770 Limited Edition stock row: driver default 247.4 W, device-table
        // ceiling 228 W.
        snapshot.oc.powerLimit = control(true, 4, 247.4, 50.0, 300.0);
        snapshot.power_limit = Some(247.4);
        let device = limited_edition_device();
        let caps = map_capabilities(&snapshot, &device, "stock", false, None);
        assert_eq!(caps["ranges"]["powerLimitW"]["default"], json!(228.0));
        let witness = RecoveryWitness::from_snapshot(&snapshot, &device);
        assert_eq!(
            witness.control("powerLimitW"),
            Some(&ControlRead::Supported {
                default: Some(247.4)
            }),
            "the witness must keep the driver's own default"
        );
        assert_ne!(
            witness.control("powerLimitW"),
            Some(&ControlRead::Supported {
                default: caps["ranges"]["powerLimitW"]["default"].as_f64()
            }),
            "the witness must never reuse the policy-clamped ranges default"
        );
        // The old driverRanges witness and the new proof agree on the RAW value.
        assert_eq!(
            witness.control("powerLimitW"),
            Some(&ControlRead::Supported {
                default: caps["driverRanges"]["powerLimitW"]["default"].as_f64()
            })
        );
    }

    #[test]
    fn readable_defaults_prove_stock_and_not_stock_for_every_control() {
        let snapshot = readable_snapshot();
        let device = device();
        let witness = RecoveryWitness::from_snapshot(&snapshot, &device);
        let state = map_state(&snapshot, &device);
        assert_eq!(
            witness.prove(&state, device_key()),
            StockVerdict::Stock,
            "a reset state must prove stock: {state}"
        );

        let not_stock: Vec<(&str, Value)> = vec![
            ("powerLimitW", json!(140.0)),
            ("tempLimitC", json!(80.0)),
            ("gpuVoltOffsetV", json!(-0.1)),
            ("gpuFreqOffsetMhz", json!(50.0)),
            ("vramFreqOffsetGts", json!(500.0)),
            ("gpuLock", json!({"voltageV": 0.9, "freqMhz": 2000})),
            ("fanMode", json!("fixed")),
        ];
        for (key, value) in not_stock {
            let mut changed = state.clone();
            changed[key] = value;
            let verdict = witness.prove(&changed, device_key());
            assert!(
                matches!(verdict, StockVerdict::NotStock(_)),
                "{key} change must be NotStock, got {verdict:?}"
            );
        }

        // VF: a 150 mV common origin shift is still stock.
        let mut shifted = state.clone();
        shifted["vfCurve"] = json!([
            {"voltageV": 0.85, "freqMhz": 1200},
            {"voltageV": 0.95, "freqMhz": 2400},
            {"voltageV": 1.05, "freqMhz": 2500},
        ]);
        assert_eq!(witness.prove(&shifted, device_key()), StockVerdict::Stock);

        // More than 150 mV of origin shift is off-stock.
        let mut over_shifted = state.clone();
        over_shifted["vfCurve"] = json!([
            {"voltageV": 0.86, "freqMhz": 1200},
            {"voltageV": 0.96, "freqMhz": 2400},
            {"voltageV": 1.06, "freqMhz": 2500},
        ]);
        assert!(matches!(
            witness.prove(&over_shifted, device_key()),
            StockVerdict::NotStock(_)
        ));

        // Equal origin shift but one MHz different is off-stock.
        let mut retuned = state.clone();
        retuned["vfCurve"] = json!([
            {"voltageV": 0.85, "freqMhz": 1200},
            {"voltageV": 0.95, "freqMhz": 2401},
            {"voltageV": 1.05, "freqMhz": 2500},
        ]);
        assert!(matches!(
            witness.prove(&retuned, device_key()),
            StockVerdict::NotStock(_)
        ));

        // A shape residual beyond 1 mV at a fixed origin is off-stock.
        let mut bent = state.clone();
        bent["vfCurve"] = json!([
            {"voltageV": 0.85, "freqMhz": 1200},
            {"voltageV": 0.952, "freqMhz": 2400},
            {"voltageV": 1.05, "freqMhz": 2500},
        ]);
        assert!(matches!(
            witness.prove(&bent, device_key()),
            StockVerdict::NotStock(_)
        ));

        // An unreadable live curve cannot prove stock.
        let mut unreadable = state.clone();
        unreadable["vfCurve"] = Value::Null;
        assert!(matches!(
            witness.prove(&unreadable, device_key()),
            StockVerdict::Unprovable(_)
        ));

        // gpuLock residual, pinned: lock support is symbol-bound, not
        // presence-bound, so a bound getter that reports null/absent is
        // indistinguishable from a legitimately unlocked card and proves
        // Stock. A zero pair is the same state; any other value is NotStock
        // (asserted above).
        for unlocked in [Value::Null, json!({"voltageV": 0.0, "freqMhz": 0})] {
            let mut state_unlocked = state.clone();
            state_unlocked["gpuLock"] = unlocked.clone();
            assert_eq!(
                witness.prove(&state_unlocked, device_key()),
                StockVerdict::Stock,
                "{unlocked}"
            );
        }
        let mut absent = state.clone();
        absent.as_object_mut().unwrap().remove("gpuLock");
        assert_eq!(witness.prove(&absent, device_key()), StockVerdict::Stock);
    }

    #[test]
    fn the_vacuous_guard_needs_the_drivers_whole_block_support_bit() {
        let device = device();
        // No OC surface at all: nothing to prove and nothing was changed.
        let plain = empty_snapshot();
        let witness = RecoveryWitness::from_snapshot(&plain, &device);
        assert!(!witness.oc_supported);
        assert_eq!(
            witness.prove(&map_state(&plain, &device), device_key()),
            StockVerdict::Stock
        );

        // The driver claims an OC surface but no control read worked: that is
        // unprovable, never stock.
        let mut claimed = empty_snapshot();
        claimed.oc.bSupported = 1;
        let witness = RecoveryWitness::from_snapshot(&claimed, &device);
        assert!(witness.oc_supported);
        assert!(matches!(
            witness.prove(&map_state(&claimed, &device), device_key()),
            StockVerdict::Unprovable(_)
        ));
    }

    #[test]
    fn a_witness_cannot_prove_another_adapter() {
        let snapshot = readable_snapshot();
        let device = device();
        let witness = RecoveryWitness::from_snapshot(&snapshot, &device);
        let state = map_state(&snapshot, &device);
        assert!(matches!(
            witness.prove(&state, "pci:0x8086:0xe20b"),
            StockVerdict::Unprovable(_)
        ));
    }

    const KEY_A: &str = "pci:0x00008086:0x0000e20b@3:0.0";
    const LUID_A: &str = "0x00000001:0x00000001";
    const LUID_B: &str = "0x00000002:0x00000002";

    fn recovery_row(id: u64, bus: u32, luid: &str) -> Value {
        recovery_row_for_device(id, bus, luid, 0xe20b, "Intel Arc B580")
    }

    fn recovery_row_for_device(id: u64, bus: u32, luid: &str, pci_device: u32, name: &str) -> Value {
        json!({
            "id": id,
            "name": name,
            "pciVendorId": "0x00008086",
            "pciDeviceId": format!("0x{pci_device:08x}"),
            "bdf": {"bus": bus, "device": 0, "function": 0},
            "luid": luid,
            "deviceKey": format!("pci:0x00008086:0x{pci_device:08x}@{bus}:0.0"),
            "backendKind": "igcl",
        })
    }

    /// Fake recovery IO: no driver, no write, every step records the target it
    /// was handed so a re-resolution between steps is visible.
    struct FakeHardware {
        rows: Mutex<Vec<Value>>,
        writes: AtomicUsize,
        seen: Mutex<Vec<Value>>,
        evidence: RecoveryEvidence,
        reset_state: Value,
        reset: DriverReset,
        swap_after_evidence: Option<Vec<Value>>,
        swap_after_reset: Option<Vec<Value>>,
        read_states: Mutex<Vec<Result<Value, String>>>,
        /// What a patch write leaves behind; `None` leaves `reset_state`.
        patch_state: Mutex<Option<Value>>,
        /// A patch that fails before changing anything.
        patch_error: Option<String>,
        patch_applied: AtomicBool,
        stock_proven_calls: AtomicUsize,
        evidence_error: Option<String>,
        reset_error: Option<String>,
        power_pair_before: Mutex<Option<A380PowerPair>>,
        power_pair_after: Mutex<Option<A380PowerPair>>,
        power_restores: Mutex<Vec<A380StockPowerRestore>>,
        power_restore_count: AtomicUsize,
        power_pair_error: Option<String>,
        power_pair_reads: Mutex<Vec<Result<Option<A380PowerPair>, String>>>,
    }

    impl FakeHardware {
        fn new(row: &Value) -> Self {
            let snapshot = readable_snapshot();
            let stock = map_state(&snapshot, row);
            let mut raised = stock.clone();
            raised["powerLimitW"] = json!(140.0);
            Self {
                rows: Mutex::new(vec![row.clone()]),
                writes: AtomicUsize::new(0),
                seen: Mutex::new(Vec::new()),
                evidence: RecoveryEvidence {
                    witness: RecoveryWitness::from_snapshot(&snapshot, row),
                    state: raised,
                },
                reset_state: stock,
                reset: DriverReset::Reset,
                swap_after_evidence: None,
                swap_after_reset: None,
                read_states: Mutex::new(Vec::new()),
                patch_state: Mutex::new(None),
                patch_error: None,
                patch_applied: AtomicBool::new(false),
                stock_proven_calls: AtomicUsize::new(0),
                evidence_error: None,
                reset_error: None,
                power_pair_before: Mutex::new(None),
                power_pair_after: Mutex::new(None),
                power_restores: Mutex::new(Vec::new()),
                power_restore_count: AtomicUsize::new(0),
                power_pair_error: None,
                power_pair_reads: Mutex::new(Vec::new()),
            }
        }

        fn record(&self, step: &str, t: &RecoveryTarget) {
            self.seen.lock().expect("fake seen").push(json!({
                "step": step,
                "target": t.expected_target(),
            }));
        }

        fn writes(&self) -> usize {
            self.writes.load(Ordering::SeqCst)
        }

        fn entry_for(&self, step: &str) -> Value {
            self.seen
                .lock()
                .expect("fake seen")
                .iter()
                .find(|entry| entry["step"].as_str() == Some(step))
                .cloned()
                .unwrap_or_else(|| panic!("{step} was never called"))
        }
    }

    impl RecoveryHardware for FakeHardware {
        fn inventory(&self) -> Result<Vec<Value>, String> {
            Ok(self.rows.lock().expect("fake rows").clone())
        }

        fn evidence(&self, t: &RecoveryTarget) -> Result<RecoveryEvidence, String> {
            self.record("evidence", t);
            if let Some(error) = &self.evidence_error { return Err(error.clone()); }
            if let Some(rows) = &self.swap_after_evidence {
                *self.rows.lock().expect("fake rows") = rows.clone();
            }
            Ok(self.evidence.clone())
        }

        fn read_state(&self, t: &RecoveryTarget) -> Result<Value, String> {
            self.record("read_state", t);
            let mut queued = self.read_states.lock().expect("fake read states");
            if queued.is_empty() {
                if self.patch_applied.load(Ordering::SeqCst) {
                    if let Some(state) = self.patch_state.lock().expect("fake patch state").clone() {
                        return Ok(state);
                    }
                }
                Ok(self.reset_state.clone())
            } else {
                queued.remove(0)
            }
        }

        fn driver_reset(&self, t: &RecoveryTarget) -> Result<DriverReset, String> {
            self.record("driver_reset", t);
            if let Some(error) = &self.reset_error { return Err(error.clone()); }
            match self.reset {
                DriverReset::Reset => {
                    self.writes.fetch_add(1, Ordering::SeqCst);
                    if let Some(rows) = &self.swap_after_reset {
                        *self.rows.lock().expect("fake rows") = rows.clone();
                    }
                    Ok(DriverReset::Reset)
                }
                DriverReset::Unavailable => Ok(DriverReset::Unavailable),
            }
        }

        fn patch_reset(&self, t: &RecoveryTarget, settings: &Value) -> Result<Value, String> {
            self.seen.lock().expect("fake seen").push(json!({
                "step": "patch_reset",
                "target": t.expected_target(),
                "settings": settings,
            }));
            self.writes.fetch_add(1, Ordering::SeqCst);
            self.patch_applied.store(true, Ordering::SeqCst);
            if let Some(error) = &self.patch_error { return Err(error.clone()); }
            if let Some(state) = self.patch_state.lock().expect("fake patch state").clone() {
                return Ok(state);
            }
            Ok(self.reset_state.clone())
        }

        fn wait_idle(&self, _deadline: std::time::Duration) -> bool {
            true
        }

        fn write_in_flight(&self) -> bool {
            false
        }

        fn stock_proven(&self, t: &RecoveryTarget) {
            self.record("stock_proven", t);
            self.stock_proven_calls.fetch_add(1, Ordering::SeqCst);
        }

        fn read_a380_power_pair(&self, t: &RecoveryTarget) -> Result<Option<A380PowerPair>, String> {
            self.record("read_a380_power_pair", t);
            if let Some(error) = &self.power_pair_error { return Err(error.clone()); }
            let mut reads = self.power_pair_reads.lock().unwrap();
            if !reads.is_empty() { return reads.remove(0); }
            if self.power_restore_count.load(Ordering::SeqCst) > 0 {
                return Ok(*self.power_pair_after.lock().expect("pair after"));
            }
            Ok(*self.power_pair_before.lock().expect("pair before"))
        }

        fn restore_a380_stock_power(&self, t: &RecoveryTarget, stock: &A380StockPowerRestore) -> Result<(), String> {
            self.record("restore_a380_stock_power", t);
            self.power_restores.lock().expect("restores").push(*stock);
            self.power_restore_count.fetch_add(1, Ordering::SeqCst);
            self.writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[test]
    fn a_swap_after_evidence_cannot_write_to_the_original_target() {
        let row_a = recovery_row(1, 3, LUID_A);
        let row_b = recovery_row(0, 3, LUID_B);
        let target = RecoveryTarget::resolve_in(&[row_a.clone()], KEY_A).unwrap();
        // The original target is valid at validation time.
        target.revalidate_in(&[row_a.clone()]).unwrap();
        let mut hardware = FakeHardware::new(&row_a);
        // Same model and BDF, different LUID, swapped in after the evidence
        // read but before any write.
        hardware.swap_after_evidence = Some(vec![row_b]);
        let error = restore_stock(&hardware, &target).unwrap_err();
        assert!(
            error.contains(KEY_A),
            "the error must name the identity: {error}"
        );
        assert!(
            error.contains("identity"),
            "the error must say why: {error}"
        );
        assert_eq!(
            hardware.writes(),
            0,
            "a swapped target must never be written"
        );
        assert!(
            hardware
                .seen
                .lock()
                .unwrap()
                .iter()
                .all(|entry| entry["step"] != json!("driver_reset")),
            "the reset must not run once revalidation failed"
        );
    }

    #[test]
    fn restore_stock_uses_one_resolved_fingerprint_for_every_step() {
        let row_a = recovery_row(1, 3, LUID_A);
        let target = RecoveryTarget::resolve_in(&[row_a.clone()], KEY_A).unwrap();
        let expected = target.expected_target();

        // Control: the driver reset succeeds and the read-back proves stock.
        let reset = FakeHardware::new(&row_a);
        assert!(matches!(
            prove_stock(&reset, &target),
            Ok(StockVerdict::NotStock(_))
        ));
        assert_eq!(restore_stock(&reset, &target).unwrap(), StockVerdict::Stock);
        assert_eq!(reset.writes(), 1, "one driver reset, no per-control patch");
        assert_eq!(reset.entry_for("evidence")["target"], expected);
        assert_eq!(reset.entry_for("driver_reset")["target"], expected);
        assert_eq!(reset.entry_for("read_state")["target"], expected);

        // Fallback: no whole-device reset export. The per-control patch must
        // still be bound to the same resolved fingerprint and its defaults must
        // come from the witness.
        let mut fallback = FakeHardware::new(&row_a);
        fallback.reset = DriverReset::Unavailable;
        assert_eq!(
            restore_stock(&fallback, &target).unwrap(),
            StockVerdict::Stock
        );
        assert_eq!(fallback.writes(), 1, "the fallback writes once");
        for step in ["evidence", "driver_reset", "patch_reset"] {
            assert_eq!(
                fallback.entry_for(step)["target"],
                expected,
                "{step} re-resolved the target"
            );
        }
        let patch = fallback.entry_for("patch_reset");
        assert_eq!(patch["settings"]["powerLimitW"], json!(100.0));
        assert_eq!(patch["settings"]["fanMode"], json!("auto"));

        // Every call in both runs is bound to the one resolved target.
        for hardware in [&reset, &fallback] {
            for entry in hardware.seen.lock().unwrap().iter() {
                assert_eq!(
                    entry["target"], expected,
                    "{} re-resolved the target",
                    entry["step"]
                );
            }
        }

        // An already-stock target returns from the proof with no write and no
        // reset at all.
        let mut stock = FakeHardware::new(&row_a);
        let proof = stock.reset_state.clone();
        stock.evidence.state = proof;
        assert_eq!(restore_stock(&stock, &target).unwrap(), StockVerdict::Stock);
        assert_eq!(stock.writes(), 0);
        assert!(
            stock
                .seen
                .lock()
                .unwrap()
                .iter()
                .all(|entry| entry["step"] != json!("driver_reset")),
            "a stock target must not reset"
        );
    }

    #[test]
    fn a770_successful_driver_reset_patches_only_the_sole_fan_curve_mismatch_then_reproves_stock() {
        let row = recovery_row_for_device(1, 3, LUID_A, 0x56a0, "Intel Arc A770 Graphics");
        let key = row["deviceKey"].as_str().unwrap();
        let target = RecoveryTarget::resolve_in(&[row.clone()], key).unwrap();
        let expected = target.expected_target();
        let mut hardware = FakeHardware::new(&row);
        hardware.evidence.witness.fan = FanSupport::Supported;
        hardware.evidence.witness.controls.insert("fan", ControlRead::Supported { default: Some(0.0) });
        hardware.evidence.state["fanMode"] = json!("curve");
        hardware.reset_state["fanMode"] = json!("curve");
        let mut patched = hardware.reset_state.clone();
        patched["fanMode"] = json!("auto");
        *hardware.patch_state.lock().unwrap() = Some(patched);

        let proof = restore_stock(&hardware, &target).unwrap();
        assert_eq!(proof, StockVerdict::Stock);
        assert_eq!(hardware.writes(), 2, "one driver reset and at most one fan patch");
        let patch = hardware.entry_for("patch_reset");
        assert_eq!(patch["settings"], json!({"fanMode":"auto"}),
            "the exception writes only fan Auto, never a second full reset patch");
        assert_eq!(patch["target"], expected, "the patch remains bound to the resolved A770 identity");
        assert_eq!(hardware.stock_proven_calls.load(Ordering::SeqCst), 1,
            "only the independent full-stock proof releases the stock latch");
    }

    fn a770_fan_setup(state: &str) -> (FakeHardware, RecoveryTarget) {
        let row = recovery_row_for_device(1, 3, LUID_A, 0x56a0, "Intel Arc A770 Graphics");
        let target = RecoveryTarget::resolve_in(&[row.clone()], row["deviceKey"].as_str().unwrap()).unwrap();
        let mut hardware = FakeHardware::new(&row);
        hardware.evidence.witness.fan = FanSupport::Supported;
        hardware.evidence.witness.controls.insert("fan", ControlRead::Supported { default: Some(0.0) });
        hardware.evidence.state["fanMode"] = json!(state);
        hardware.reset_state["fanMode"] = json!(state);
        (hardware, target)
    }

    #[test]
    fn a770_fan_patch_error_is_truthful_and_never_retried_or_rolled_back() {
        let (mut hardware, target) = a770_fan_setup("curve");
        hardware.patch_error = Some("the driver refused the fan write".into());
        let error = restore_stock(&hardware, &target).unwrap_err();
        assert!(error.contains("guarded fan Auto patch failed"), "{error}");
        assert!(error.contains("partly reset"), "{error}");
        assert_eq!(hardware.writes(), 2, "one driver reset, one fan patch attempt");
        let seen = hardware.seen.lock().unwrap();
        assert_eq!(seen.iter().filter(|entry| entry["step"] == "patch_reset").count(), 1,
            "at most one fan patch");
        assert_eq!(seen.iter().filter(|entry| entry["step"] == "driver_reset").count(), 1,
            "no rollback or retry reset");
        assert_eq!(hardware.stock_proven_calls.load(Ordering::SeqCst), 0,
            "an unproven patch never releases the stock latch");
    }

    #[test]
    fn a770_fan_patch_readback_is_independent_and_not_retried() {
        for (fan_after_patch, reason) in [(Some("curve"), "fan mode is curve"), (None, "unreadable")] {
            let (hardware, target) = a770_fan_setup("curve");
            let mut patched = hardware.reset_state.clone();
            match fan_after_patch {
                Some(mode) => patched["fanMode"] = json!(mode),
                None => { patched.as_object_mut().unwrap().remove("fanMode"); }
            }
            *hardware.patch_state.lock().unwrap() = Some(patched);
            let error = restore_stock(&hardware, &target).unwrap_err();
            assert!(error.contains("did not prove full stock"), "{error}");
            assert!(error.contains(reason), "{error}");
            assert!(error.contains("partly reset"), "{error}");
            assert_eq!(hardware.writes(), 2);
            assert_eq!(hardware.seen.lock().unwrap().iter()
                .filter(|entry| entry["step"] == "patch_reset").count(), 1);
            assert_eq!(hardware.stock_proven_calls.load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn a770_fan_patch_failed_confirmation_is_not_reported_as_success() {
        let (hardware, target) = a770_fan_setup("curve");
        let curve = hardware.reset_state.clone();
        let mut auto = curve.clone();
        auto["fanMode"] = json!("auto");
        *hardware.patch_state.lock().unwrap() = Some(auto.clone());
        hardware.read_states.lock().unwrap().extend([Ok(curve.clone()), Ok(auto), Ok(curve)]);
        let error = restore_stock(&hardware, &target).unwrap_err();
        assert!(error.contains("confirmation"), "{error}");
        assert!(error.contains("partly reset"), "{error}");
        assert_eq!(hardware.writes(), 2);
        assert_eq!(hardware.seen.lock().unwrap().iter()
            .filter(|entry| entry["step"] == "patch_reset").count(), 1);
        assert_eq!(hardware.stock_proven_calls.load(Ordering::SeqCst), 0,
            "a failed confirmation read must not release the latch");
    }

    #[test]
    fn fan_curve_patch_is_not_attempted_for_other_stock_mismatches_or_other_gpus() {
        let a770 = recovery_row_for_device(1, 3, LUID_A, 0x56a0, "Intel Arc A770 Graphics");
        let mut other_mismatch = FakeHardware::new(&a770);
        other_mismatch.evidence.witness.fan = FanSupport::Supported;
        other_mismatch.evidence.witness.controls.insert("fan", ControlRead::Supported { default: Some(0.0) });
        other_mismatch.reset_state["fanMode"] = json!("curve");
        other_mismatch.reset_state["powerLimitW"] = json!(99.0);
        let target = RecoveryTarget::resolve_in(&[a770.clone()], a770["deviceKey"].as_str().unwrap()).unwrap();
        assert!(restore_stock(&other_mismatch, &target).is_err());
        assert_eq!(other_mismatch.writes(), 1, "a non-fan mismatch blocks the special patch");
        assert!(other_mismatch.seen.lock().unwrap().iter().all(|entry| entry["step"] != "patch_reset"));

        let b580 = recovery_row(1, 3, LUID_A);
        let mut wrong_gpu = FakeHardware::new(&b580);
        wrong_gpu.evidence.witness.fan = FanSupport::Supported;
        wrong_gpu.evidence.witness.controls.insert("fan", ControlRead::Supported { default: Some(0.0) });
        wrong_gpu.reset_state["fanMode"] = json!("curve");
        let target = RecoveryTarget::resolve_in(&[b580.clone()], KEY_A).unwrap();
        assert!(restore_stock(&wrong_gpu, &target).is_err());
        assert_eq!(wrong_gpu.writes(), 1, "the A770 exception does not widen to B580");
        assert!(wrong_gpu.seen.lock().unwrap().iter().all(|entry| entry["step"] != "patch_reset"));
    }

    #[test]
    fn unsupported_a770_fan_keeps_the_existing_no_fan_write_proof() {
        let row = recovery_row_for_device(1, 3, LUID_A, 0x56a0, "Intel Arc A770 Graphics");
        let target = RecoveryTarget::resolve_in(&[row.clone()], row["deviceKey"].as_str().unwrap()).unwrap();
        let mut hardware = FakeHardware::new(&row);
        hardware.evidence.witness.fan = FanSupport::Unsupported;
        hardware.evidence.witness.controls.insert("fan", ControlRead::Unsupported);
        hardware.reset_state["fanMode"] = json!("curve");
        assert_eq!(restore_stock(&hardware, &target).unwrap(), StockVerdict::Stock,
            "unsupported fan state does not create a new write requirement");
        assert_eq!(hardware.writes(), 1, "driver reset only; no unsupported fan patch");
        assert!(hardware.seen.lock().unwrap().iter().all(|entry| entry["step"] != "patch_reset"));
    }

    #[test]
    fn a_target_change_after_driver_reset_blocks_the_fan_patch() {
        let row = recovery_row_for_device(1, 3, LUID_A, 0x56a0, "Intel Arc A770 Graphics");
        let other = recovery_row_for_device(0, 3, LUID_B, 0x56a0, "Intel Arc A770 Graphics");
        let target = RecoveryTarget::resolve_in(&[row.clone()], row["deviceKey"].as_str().unwrap()).unwrap();
        let mut hardware = FakeHardware::new(&row);
        hardware.evidence.witness.fan = FanSupport::Supported;
        hardware.evidence.witness.controls.insert("fan", ControlRead::Supported { default: Some(0.0) });
        hardware.reset_state["fanMode"] = json!("curve");
        hardware.swap_after_reset = Some(vec![other]);
        let error = restore_stock(&hardware, &target).unwrap_err();
        assert!(error.contains("identity"), "{error}");
        assert_eq!(hardware.writes(), 1, "only the already-successful whole-device reset ran");
        assert!(hardware.seen.lock().unwrap().iter().all(|entry| entry["step"] != "patch_reset"));
    }

    #[test]
    fn an_alias_resolves_once_and_a_model_only_alias_fails_closed() {
        // The board's durable key is the PNP form; the saved alias is the PCI
        // form of the same adapter.
        let board = json!({
            "id": 2,
            "name": "Intel Arc B580",
            "deviceKey": "pnp:PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000",
            "deviceKeys": [
                "pnp:PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000",
                KEY_A,
            ],
            "pnpDeviceId": "PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000",
            "pciVendorId": "0x00008086",
            "pciDeviceId": "0x0000e20b",
            "bdf": {"bus": 3, "device": 0, "function": 0},
            "luid": LUID_A,
            "backendKind": "os",
            "synthetic": true,
        });
        let target = RecoveryTarget::resolve_in(&[board.clone()], KEY_A).unwrap();
        assert_eq!(target.device_key(), KEY_A, "the canonical fingerprint wins");
        assert_eq!(target.ordinal(), 2);
        assert_eq!(target.fingerprint().luid.as_deref(), Some(LUID_A));
        target.revalidate_in(&[board]).unwrap();
        assert_eq!(target.fingerprint().pci_vendor_id, 0x8086);
        assert_eq!(
            target.expected_target(),
            json!({
                "deviceKey": KEY_A,
                "physicalTarget": {
                    "deviceKey": KEY_A,
                    "pciVendorId": "0x00008086",
                    "pciDeviceId": "0x0000e20b",
                    "bdf": {"bus": 3, "device": 0, "function": 0},
                    "luid": LUID_A,
                },
            }),
            "the apply-settings expectedTarget must carry the canonical identity"
        );

        // A model-only alias cannot separate two same-model adapters.
        let rows = vec![recovery_row(0, 3, LUID_A), recovery_row(1, 4, LUID_B)];
        let hardware = FakeHardware::new(&rows[0]);
        let error = RecoveryTarget::resolve_in(&rows, "pci:0x00008086:0x0000e20b").unwrap_err();
        assert!(
            error.contains("ambiguous"),
            "a model-only alias must fail closed: {error}"
        );
        assert_eq!(hardware.writes(), 0);
    }

    #[test]
    fn two_spellings_of_one_adapter_are_the_same_physical_device() {
        let rows = vec![recovery_row(0, 3, LUID_A)];
        // The canonical key and the legacy model-only spelling resolve to the
        // same fingerprint; the journal compares identity, not text.
        assert!(same_physical_device_in(&rows, KEY_A, "pci:0x8086:0xe20b"));
        assert!(same_physical_device_in(
            &rows,
            "pci:0x8086:0xe20b",
            "pnp:PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000"
        ));
        // A different adapter, an unknown alias and an exact-string match.
        let other = recovery_row(1, 4, LUID_B);
        assert!(!same_physical_device_in(
            &rows,
            KEY_A,
            other["deviceKey"].as_str().unwrap()
        ));
        assert!(!same_physical_device_in(&rows, KEY_A, "pci:0x8086:0xe20c"));
        assert!(same_physical_device_in(&rows, KEY_A, KEY_A));
    }

    #[test]
    fn the_witness_patch_uses_driver_defaults_and_never_guesses() {
        let row = recovery_row(1, 3, LUID_A);
        let snapshot = readable_snapshot();
        let witness = RecoveryWitness::from_snapshot(&snapshot, &row);
        let state = map_state(&snapshot, &row);
        let patch = reset_settings_from_witness(&witness, &state);
        assert_eq!(patch["powerLimitW"], json!(100.0));
        assert_eq!(patch["tempLimitC"], json!(90.0));
        assert_eq!(patch["gpuVoltOffsetV"], json!(-0.05));
        assert_eq!(patch["gpuFreqOffsetMhz"], json!(0.0));
        assert_eq!(patch["vramFreqOffsetGts"], json!(0.0));
        assert_eq!(patch["fanMode"], json!("auto"));
        assert_eq!(patch["vfCurve"], state["vfCurveDefault"]);
        assert!(
            patch.get("gpuLock").is_none(),
            "a per-control patch cannot clear a lock"
        );

        // An exposed-but-unreadable default is omitted, never guessed.
        let trap = RecoveryWitness::from_snapshot(&trap_snapshot(), &row);
        let partial = reset_settings_from_witness(&trap, &state);
        assert!(partial.get("powerLimitW").is_none());
    }

    #[test]
    fn restore_stock_driver_reset_clears_cleanup_latch() {
        let row_a = recovery_row(1, 3, LUID_A);
        let target = RecoveryTarget::resolve_in(&[row_a.clone()], KEY_A).unwrap();
        let key = target.device_key().to_string();
        crate::backend::vf_apply::set_cleanup_latch_for_device(&key);
        assert!(crate::backend::vf_apply::cleanup_latched_for_device(&key));
        let hardware = FakeHardware::new(&row_a);
        assert_eq!(
            restore_stock(&hardware, &target).unwrap(),
            StockVerdict::Stock
        );
        assert!(
            !crate::backend::vf_apply::cleanup_latched_for_device(&key),
            "verified driver-reset recovery must clear the latch"
        );
    }

    #[test]
    fn restore_stock_failed_recovery_keeps_cleanup_latch() {
        let row_b = recovery_row(0, 4, LUID_B);
        let alias = row_b["deviceKey"].as_str().unwrap().to_string();
        let target = RecoveryTarget::resolve_in(&[row_b.clone()], &alias).unwrap();
        let key = target.device_key().to_string();
        crate::backend::vf_apply::set_cleanup_latch_for_device(&key);
        let mut hardware = FakeHardware::new(&row_b);
        hardware.reset_state = hardware.evidence.state.clone();
        assert!(restore_stock(&hardware, &target).is_err());
        assert!(
            crate::backend::vf_apply::cleanup_latched_for_device(&key),
            "unverified recovery must leave the latch set"
        );
        crate::backend::vf_apply::clear_cleanup_latch_for_device(&key);
    }

    #[test]
    fn patch_reset_settings_carry_vf_reset_intent() {
        let row = recovery_row(1, 3, LUID_A);
        let snapshot = readable_snapshot();
        let witness = RecoveryWitness::from_snapshot(&snapshot, &row);
        let state = map_state(&snapshot, &row);
        let patch = reset_settings_from_witness(&witness, &state);
        assert_eq!(patch["vfCurveResetToDefault"], json!(true));
    }

    #[test]
    fn restore_stock_already_stock_clears_latch_only_after_confirmation_prove() {
        let row = recovery_row(1, 7, LUID_A);
        let alias = row["deviceKey"].as_str().unwrap().to_string();
        let target = RecoveryTarget::resolve_in(&[row.clone()], &alias).unwrap();
        let key = target.device_key().to_string();
        crate::backend::vf_apply::set_cleanup_latch_for_device(&key);
        let mut hardware = FakeHardware::new(&row);
        hardware.evidence.state = hardware.reset_state.clone();
        assert_eq!(
            restore_stock(&hardware, &target).unwrap(),
            StockVerdict::Stock
        );
        assert_eq!(hardware.writes(), 0, "an already-stock target must not write");
        assert_eq!(hardware.stock_proven_calls.load(Ordering::SeqCst), 1,
            "the host display mask is dropped on a proven stock state");
        assert!(
            !crate::backend::vf_apply::cleanup_latched_for_device(&key),
            "the confirmation prove must clear the latch"
        );
    }

    #[test]
    fn restore_stock_already_stock_confirmation_failure_keeps_latch() {
        let row = recovery_row(1, 8, LUID_A);
        let alias = row["deviceKey"].as_str().unwrap().to_string();
        let target = RecoveryTarget::resolve_in(&[row.clone()], &alias).unwrap();
        let key = target.device_key().to_string();
        crate::backend::vf_apply::set_cleanup_latch_for_device(&key);
        let mut hardware = FakeHardware::new(&row);
        let raised = hardware.evidence.state.clone();
        hardware.evidence.state = hardware.reset_state.clone();
        hardware
            .read_states
            .lock()
            .expect("fake read states")
            .push(Ok(raised));
        assert!(
            restore_stock(&hardware, &target).is_err(),
            "a confirmation read that is not stock must fail the restore"
        );
        assert_eq!(hardware.writes(), 0);
        assert!(
            crate::backend::vf_apply::cleanup_latched_for_device(&key),
            "one prove alone must never clear the latch"
        );
        crate::backend::vf_apply::clear_cleanup_latch_for_device(&key);
    }

    #[test]
    fn restore_stock_patch_fallback_clears_latch_after_confirmation_prove() {
        let row = recovery_row(1, 9, LUID_A);
        let alias = row["deviceKey"].as_str().unwrap().to_string();
        let target = RecoveryTarget::resolve_in(&[row.clone()], &alias).unwrap();
        let key = target.device_key().to_string();
        crate::backend::vf_apply::set_cleanup_latch_for_device(&key);
        let mut hardware = FakeHardware::new(&row);
        hardware.reset = DriverReset::Unavailable;
        assert_eq!(
            restore_stock(&hardware, &target).unwrap(),
            StockVerdict::Stock
        );
        assert_eq!(hardware.writes(), 1, "the fallback writes once");
        assert!(
            !crate::backend::vf_apply::cleanup_latched_for_device(&key),
            "the patch arm must clear only after the confirmation prove"
        );
    }

    #[test]
    fn restore_stock_patch_confirmation_failure_keeps_latch() {
        let row = recovery_row(1, 10, LUID_A);
        let alias = row["deviceKey"].as_str().unwrap().to_string();
        let target = RecoveryTarget::resolve_in(&[row.clone()], &alias).unwrap();
        let key = target.device_key().to_string();
        crate::backend::vf_apply::set_cleanup_latch_for_device(&key);
        let mut hardware = FakeHardware::new(&row);
        hardware.reset = DriverReset::Unavailable;
        let raised = hardware.evidence.state.clone();
        hardware
            .read_states
            .lock()
            .expect("fake read states")
            .push(Ok(raised));
        assert!(
            restore_stock(&hardware, &target).is_err(),
            "a patch confirmation read that is not stock must fail the restore"
        );
        assert!(
            crate::backend::vf_apply::cleanup_latched_for_device(&key),
            "a patch write alone must never clear the latch"
        );
        crate::backend::vf_apply::clear_cleanup_latch_for_device(&key);
    }

    #[test]
    fn restore_stock_writes_core_zero_even_when_the_driver_calls_the_applied_offset_its_default() {
        let row_a = recovery_row(1, 3, LUID_A);
        let target = RecoveryTarget::resolve_in(&[row_a.clone()], KEY_A).unwrap();
        let key = target.device_key().to_string();
        let mut hardware = FakeHardware::new(&row_a);
        // The driver's property block reports the applied 175 MHz as the core
        // offset's own Default, so the witness alone would prove "stock".
        hardware.evidence.witness.controls.insert(
            "gpuFreqOffsetMhz",
            ControlRead::Supported { default: Some(175.0) },
        );
        hardware.reset_state["gpuFreqOffsetMhz"] = json!(175.0);
        *hardware.patch_state.lock().unwrap() = Some(json!({"gpuFreqOffsetMhz": 0.0}));
        crate::backend::vf_apply::set_cleanup_latch_for_device(&key);
        assert_eq!(
            restore_stock(&hardware, &target).unwrap(),
            StockVerdict::Stock
        );
        assert_eq!(
            hardware.entry_for("patch_reset")["settings"],
            json!({"gpuFreqOffsetMhz": 0.0}),
            "the offset is an offset: stock is written as 0, not the driver's claimed default"
        );
        assert_eq!(hardware.stock_proven_calls.load(Ordering::SeqCst), 1,
            "the host is told only after the absolute zero is proven");
        assert!(
            !crate::backend::vf_apply::cleanup_latched_for_device(&key),
            "a proven core zero clears the latch"
        );
    }

    #[test]
    fn a_core_offset_that_does_not_take_is_an_honest_failure_and_keeps_the_latch() {
        let row_a = recovery_row(1, 3, LUID_A);
        let target = RecoveryTarget::resolve_in(&[row_a.clone()], KEY_A).unwrap();
        let key = target.device_key().to_string();
        let mut hardware = FakeHardware::new(&row_a);
        hardware.evidence.witness.controls.insert(
            "gpuFreqOffsetMhz",
            ControlRead::Supported { default: Some(175.0) },
        );
        hardware.reset_state["gpuFreqOffsetMhz"] = json!(175.0);
        hardware.evidence.state = hardware.reset_state.clone();
        // The patch reports the unchanged state: the offset never lands.
        *hardware.patch_state.lock().unwrap() = Some(json!({"gpuFreqOffsetMhz": 175.0}));
        crate::backend::vf_apply::set_cleanup_latch_for_device(&key);
        let error = restore_stock(&hardware, &target).unwrap_err();
        assert!(error.contains("still 175"), "{error}");
        assert_eq!(hardware.stock_proven_calls.load(Ordering::SeqCst), 0,
            "a residual offset is never reported as proven stock");
        assert!(
            crate::backend::vf_apply::cleanup_latched_for_device(&key),
            "an unverified core offset keeps the latch"
        );
        crate::backend::vf_apply::clear_cleanup_latch_for_device(&key);
    }

    #[test]
    fn recovery_target_device_key_matches_caps_device_key_form() {
        let row = recovery_row(1, 3, LUID_A);
        let target = RecoveryTarget::resolve_in(&[row.clone()], KEY_A).unwrap();
        let caps_key = super::super::gpu_devices::device_key(&row);
        assert_eq!(target.device_key(), caps_key.as_str());
        assert_eq!(
            target.device_key(),
            row["deviceKey"].as_str().unwrap(),
            "the latch key, the caps deviceKey and the recovery key must be one form"
        );
    }

    fn log_target(bus: u32) -> (Value, RecoveryTarget) {
        let row = recovery_row(1, bus, &format!("0x{bus:08x}:0x{bus:08x}"));
        let target = RecoveryTarget::resolve_in(std::slice::from_ref(&row), row["deviceKey"].as_str().unwrap()).unwrap();
        (row, target)
    }

    fn seqs(log: &RecoveryEvidenceLog) -> Vec<u64> { log.reads().iter().map(|r| r.seq).collect() }

    fn warning(state: RecoveryWarningState, reason: &str, read_seqs: Vec<u64>, stock_verdict: Option<RecoveryWarningStockVerdict>) -> RecoveryPartialResetWarningRecord {
        RecoveryPartialResetWarningRecord { state, reason: reason.into(), read_seqs, write_attempted: true, stock_verdict }
    }

    fn assert_warning(log: &RecoveryEvidenceLog, error: &str, expected: RecoveryPartialResetWarningRecord) {
        assert_eq!(expected.reason, error, "exact branch reason");
        assert!(expected.write_attempted && validate_partial_reset_warning(&expected, log.reads()).is_ok());
        assert!(expected.read_seqs.iter().all(|seq| log.reads().iter().any(|read| read.seq == *seq)), "warning read_seqs must link to actual reads");
        assert_eq!(log.partial_reset_warning(), Some(&expected));
    }

    #[test]
    fn prove_stock_logs_identity_bound_witness_and_initial_read() {
        let (row, target) = log_target(41); let snapshot = readable_snapshot(); let witness = RecoveryWitness::from_snapshot(&snapshot, &row);
        let state = map_state(&snapshot, &row); let mut raised = state.clone(); raised["powerLimitW"] = json!(140.0);
        let mut hw = FakeHardware::new(&row); hw.evidence = RecoveryEvidence { witness: witness.clone(), state: raised.clone() };
        let mut log = RecoveryEvidenceLog::new(); let reason = "powerLimitW is 140, stock default is 100";
        assert_eq!(prove_stock_logged(&hw, &target, &mut log), Ok(StockVerdict::NotStock(reason.into())));
        let logged = log.witness().expect("witness logged"); assert_eq!(logged, &witness); assert_eq!(logged.device_key, target.device_key()); assert_eq!(logged.controls.len(), 8);
        for (key, default) in [("powerLimitW", 100.0), ("tempLimitC", 90.0), ("gpuVoltOffsetV", -0.05), ("gpuFreqOffsetMhz", 0.0), ("vramFreqOffsetGts", 0.0), ("gpuLock", 0.0), ("vfCurve", 0.0), ("fan", 0.0)] {
            assert_eq!(logged.control(key), Some(&ControlRead::Supported { default: Some(default) }), "{key}");
        }
        assert_eq!(logged.fan, FanSupport::Supported); assert!(logged.oc_supported); assert_eq!(logged.vf, VfDefault::Supported { stock: Some(vec![VfPoint { voltage_v: 0.7, freq_mhz: 1200.0 }, VfPoint { voltage_v: 0.8, freq_mhz: 2400.0 }, VfPoint { voltage_v: 0.9, freq_mhz: 2500.0 }]) });
        assert_eq!(log.next_seq(), 2); assert_eq!(log.reads(), &[RecoveryReadRecord { seq: 1, source: RecoveryReadSource::Evidence, phase: RecoveryReadPhase::InitialProve, device_key: target.device_key().into(), result: RecoveryReadResult::Ok { state: raised, verdict: Some(RecoveryReadVerdict::NotStock(reason.into())) } }]);
        let empty = empty_snapshot(); let unsupported = RecoveryWitness::from_snapshot(&empty, &row); let unsupported_state = map_state(&empty, &row);
        hw.evidence = RecoveryEvidence { witness: unsupported.clone(), state: unsupported_state.clone() };
        assert_eq!(prove_stock_logged(&hw, &target, &mut log), Ok(StockVerdict::Stock));
        assert_eq!(log.witness(), Some(&unsupported)); assert_eq!(unsupported.vf, VfDefault::Unsupported); assert_eq!(unsupported.fan, FanSupport::Unsupported); assert!(!unsupported.oc_supported); assert!(unsupported.controls.values().all(|read| *read == ControlRead::Unsupported));
        assert_eq!(log.reads()[1].result, RecoveryReadResult::Ok { state: unsupported_state, verdict: Some(RecoveryReadVerdict::Stock) });
        hw.evidence_error = Some("probe failed".into());
        assert_eq!(prove_stock_logged(&hw, &target, &mut log), Err("probe failed".into()));
        assert_eq!(log.witness(), Some(&unsupported), "failed evidence must not erase the last successful witness");
        assert_eq!(seqs(&log), vec![1, 2, 3]); assert_eq!(log.reads()[2], RecoveryReadRecord { seq: 3, source: RecoveryReadSource::Evidence, phase: RecoveryReadPhase::InitialProve, device_key: target.device_key().into(), result: RecoveryReadResult::Error { error: "probe failed".into() } });
        let mut failed_only = RecoveryEvidenceLog::new(); assert_eq!(prove_stock_logged(&hw, &target, &mut failed_only), Err("probe failed".into())); assert!(failed_only.witness().is_none()); assert_eq!(seqs(&failed_only), vec![1]); assert_eq!(failed_only.reads()[0].result, RecoveryReadResult::Error { error: "probe failed".into() });
        hw.evidence_error = None; let mut raw_witness = RecoveryWitness::from_snapshot(&snapshot, &row); raw_witness.controls.insert("powerLimitW", ControlRead::Supported { default: Some(247.4) });
        hw.evidence = RecoveryEvidence { witness: raw_witness.clone(), state: state.clone() };
        assert_eq!(prove_stock_logged(&hw, &target, &mut log), Ok(StockVerdict::NotStock("powerLimitW is 100, stock default is 247.4".into())));
        assert_eq!(log.witness(), Some(&raw_witness)); assert_eq!(seqs(&log), vec![1, 2, 3, 4]); assert_eq!(log.next_seq(), 5);
        assert_eq!(log.reads()[3].result, RecoveryReadResult::Ok { state, verdict: Some(RecoveryReadVerdict::NotStock("powerLimitW is 100, stock default is 247.4".into())) });
    }

    #[test]
    fn restore_stock_logs_restore_initial_reads_and_driver_reset_waiver_mapping() {
        let (row, target) = log_target(42);
        let mut stock = FakeHardware::new(&row); stock.evidence.state = stock.reset_state.clone(); let mut log = RecoveryEvidenceLog::new();
        assert_eq!(restore_stock_logged(&stock, &target, &mut log), Ok(StockVerdict::Stock)); assert_eq!((log.driver_reset(), log.waiver()), (None, None)); assert_eq!(log.reads().iter().map(|r| r.phase).collect::<Vec<_>>(), vec![RecoveryReadPhase::RestoreInitial, RecoveryReadPhase::Confirmation, RecoveryReadPhase::CoreOffset]); assert_eq!((log.reads()[0].source, log.reads()[0].seq), (RecoveryReadSource::Evidence, 1)); assert!(log.partial_reset_warning().is_none());
        let mut stock_w = FakeHardware::new(&row); stock_w.evidence.state = stock_w.reset_state.clone(); assert_eq!(restore_stock(&stock_w, &target), Ok(StockVerdict::Stock));
        let mut reset = FakeHardware::new(&row); reset.reset = DriverReset::Reset; let mut reset_log = RecoveryEvidenceLog::new();
        assert_eq!(restore_stock_logged(&reset, &target, &mut reset_log), Ok(StockVerdict::Stock)); assert_eq!(reset_log.driver_reset(), Some(&RecoveryDriverResetRecord::Reset)); assert_eq!(reset_log.waiver(), Some(&RecoveryWaiverRecord::Discarded)); assert_eq!(reset_log.reads()[0].phase, RecoveryReadPhase::RestoreInitial); assert!(reset_log.partial_reset_warning().is_none());
        let reset_w = FakeHardware::new(&row); assert_eq!(restore_stock(&reset_w, &target), Ok(StockVerdict::Stock));
        let mut unavailable = FakeHardware::new(&row); unavailable.reset = DriverReset::Unavailable; let mut unavailable_log = RecoveryEvidenceLog::new();
        assert_eq!(restore_stock_logged(&unavailable, &target, &mut unavailable_log), Ok(StockVerdict::Stock)); assert_eq!(unavailable_log.driver_reset(), Some(&RecoveryDriverResetRecord::Unavailable)); assert_eq!(unavailable_log.waiver(), Some(&RecoveryWaiverRecord::Discarded)); assert_eq!(unavailable_log.reads().iter().map(|r| r.phase).collect::<Vec<_>>(), vec![RecoveryReadPhase::RestoreInitial, RecoveryReadPhase::Confirmation, RecoveryReadPhase::CoreOffset]);
        let mut unavailable_w = FakeHardware::new(&row); unavailable_w.reset = DriverReset::Unavailable; assert_eq!(restore_stock(&unavailable_w, &target), Ok(StockVerdict::Stock));
        let mut failed = FakeHardware::new(&row); failed.reset_error = Some("driver reset exploded".into()); let mut failed_log = RecoveryEvidenceLog::new();
        assert_eq!(restore_stock_logged(&failed, &target, &mut failed_log), Err("driver reset exploded".into())); assert_eq!(failed_log.driver_reset(), Some(&RecoveryDriverResetRecord::Error("driver reset exploded".into()))); assert_eq!(failed_log.waiver(), Some(&RecoveryWaiverRecord::Unavailable)); assert_eq!(failed_log.reads().iter().map(|r| r.phase).collect::<Vec<_>>(), vec![RecoveryReadPhase::RestoreInitial]); assert!(failed_log.partial_reset_warning().is_none());
        let mut failed_w = FakeHardware::new(&row); failed_w.reset_error = Some("driver reset exploded".into()); assert_eq!(restore_stock(&failed_w, &target), Err("driver reset exploded".into()));
        let mut other = row.clone(); other["luid"] = json!("0x00000043:0x00000043"); let mut swapped = FakeHardware::new(&row); swapped.swap_after_evidence = Some(vec![other]); let mut swapped_log = RecoveryEvidenceLog::new();
        assert!(restore_stock_logged(&swapped, &target, &mut swapped_log).unwrap_err().contains("identity")); assert_eq!((swapped_log.driver_reset(), swapped_log.waiver()), (None, None)); assert_eq!(swapped_log.reads().len(), 1); assert_eq!(swapped_log.reads()[0].phase, RecoveryReadPhase::RestoreInitial);
    }

    #[test]
    fn restore_stock_logs_actual_post_reset_confirmation_fan_and_core_offset_reads() {
        let (hw, target) = a770_fan_setup("curve"); let initial = hw.evidence.state.clone(); let curve = hw.reset_state.clone(); let mut auto = curve.clone(); auto["fanMode"] = json!("auto"); *hw.patch_state.lock().unwrap() = Some(auto.clone());
        let mut log = RecoveryEvidenceLog::new(); assert!(matches!(prove_stock_logged(&hw, &target, &mut log), Ok(StockVerdict::NotStock(_)))); assert_eq!(restore_stock_logged(&hw, &target, &mut log), Ok(StockVerdict::Stock));
        assert_eq!(log.reads().iter().map(|r| r.phase).collect::<Vec<_>>(), vec![RecoveryReadPhase::InitialProve, RecoveryReadPhase::RestoreInitial, RecoveryReadPhase::PostReset, RecoveryReadPhase::FanPatch, RecoveryReadPhase::Confirmation, RecoveryReadPhase::CoreOffset]);
        assert_eq!(seqs(&log), vec![1, 2, 3, 4, 5, 6]); assert_eq!(log.next_seq(), 7); assert_eq!(log.reads().iter().map(|r| r.source).collect::<Vec<_>>(), vec![RecoveryReadSource::Evidence, RecoveryReadSource::Evidence, RecoveryReadSource::State, RecoveryReadSource::State, RecoveryReadSource::State, RecoveryReadSource::State]);
        assert!(log.reads().iter().all(|r| r.device_key == target.device_key())); assert!(log.partial_reset_warning().is_none());
        let initial_not_stock = RecoveryReadVerdict::NotStock("powerLimitW is 140, stock default is 100".into()); let curve_not_stock = RecoveryReadVerdict::NotStock("fan mode is curve, stock is auto".into());
        assert_eq!(log.reads()[0].result, RecoveryReadResult::Ok { state: initial.clone(), verdict: Some(initial_not_stock.clone()) }); assert_eq!(log.reads()[1].result, RecoveryReadResult::Ok { state: initial, verdict: Some(initial_not_stock) });
        assert_eq!(log.reads()[2].result, RecoveryReadResult::Ok { state: curve, verdict: Some(curve_not_stock) }); assert_eq!(log.reads()[3].result, RecoveryReadResult::Ok { state: auto.clone(), verdict: Some(RecoveryReadVerdict::Stock) }); assert_eq!(log.reads()[4].result, RecoveryReadResult::Ok { state: auto.clone(), verdict: Some(RecoveryReadVerdict::Stock) }); assert_eq!(log.reads()[5].result, RecoveryReadResult::Ok { state: auto, verdict: None });
        assert!(hw.seen.lock().unwrap().iter().any(|entry| entry["step"] == "patch_reset"), "the fan setter ran but contributed no read record");
        let (row, target) = log_target(45); let mut hw = FakeHardware::new(&row); hw.reset = DriverReset::Unavailable; hw.read_states.lock().unwrap().push(Err("confirmation read failed".into())); let mut log = RecoveryEvidenceLog::new();
        assert_eq!(restore_stock_logged(&hw, &target, &mut log), Err("confirmation read failed".into())); assert_eq!(seqs(&log), vec![1, 2]); assert_eq!(log.reads()[1], RecoveryReadRecord { seq: 2, source: RecoveryReadSource::State, phase: RecoveryReadPhase::Confirmation, device_key: target.device_key().into(), result: RecoveryReadResult::Error { error: "confirmation read failed".into() } }); assert!(log.partial_reset_warning().is_none());
        let (row, target) = log_target(46); let mut hw = FakeHardware::new(&row); hw.reset_state = hw.evidence.state.clone(); let mut log = RecoveryEvidenceLog::new();
        assert!(restore_stock_logged(&hw, &target, &mut log).unwrap_err().contains("stock was not proven after the driver reset")); assert_eq!(seqs(&log), (1..=7).collect::<Vec<_>>()); assert_eq!(log.reads()[1..].iter().filter(|r| r.phase == RecoveryReadPhase::PostReset).count(), 6); assert_eq!(hw.seen.lock().unwrap().iter().filter(|entry| entry["step"] == "read_state").count(), 6);
        assert!(RecoveryEvidenceLog::starting_at(0).is_err()); assert!(RecoveryEvidenceLog::starting_at(MAX_RECOVERY_EVIDENCE_SEQ + 1).is_err()); let mut log = RecoveryEvidenceLog::starting_at(MAX_RECOVERY_EVIDENCE_SEQ).unwrap(); let hw = FakeHardware::new(&row);
        assert_eq!(prove_stock_logged(&hw, &target, &mut log), Ok(StockVerdict::NotStock("powerLimitW is 140, stock default is 100".into()))); let calls = hw.seen.lock().unwrap().len();
        assert_eq!(prove_stock_logged(&hw, &target, &mut log), Err("recovery evidence sequence exhausted".into())); assert_eq!(seqs(&log), vec![MAX_RECOVERY_EVIDENCE_SEQ]); assert_eq!(log.next_seq(), MAX_RECOVERY_EVIDENCE_SEQ + 1); assert_eq!(hw.seen.lock().unwrap().len(), calls);
    }

    #[test]
    fn partial_reset_warning_uses_direct_branch_evidence_and_validates_read_seqs() {
        let (mut hw, target) = a770_fan_setup("curve"); hw.patch_error = Some("the driver refused the fan write".into()); let mut log1 = RecoveryEvidenceLog::new();
        let reason1 = "recovery: the driver reset succeeded, but the guarded fan Auto patch failed: the driver refused the fan write. The GPU may be partly reset and the fan state is unverified";
        assert_eq!(restore_stock_logged(&hw, &target, &mut log1), Err(reason1.into())); assert_warning(&log1, reason1, warning(RecoveryWarningState::Unprovable, reason1, vec![], None));
        let original = log1.partial_reset_warning().cloned(); assert!(log1.record_warning(warning(RecoveryWarningState::Possible, "second", vec![1], Some(RecoveryWarningStockVerdict::NotStock))).is_err()); assert_eq!(log1.partial_reset_warning(), original.as_ref());
        let (hw, target) = a770_fan_setup("curve"); let curve = hw.reset_state.clone(); let mut auto = curve.clone(); auto["fanMode"] = json!("auto"); *hw.patch_state.lock().unwrap() = Some(auto.clone()); hw.read_states.lock().unwrap().extend([Ok(curve.clone()), Ok(auto), Ok(curve)]);
        let mut log = RecoveryEvidenceLog::new(); let reason2 = "recovery: the confirmation read after the fan Auto patch did not prove stock (fan mode is curve, stock is auto). The GPU may be partly reset";
        assert_eq!(restore_stock_logged(&hw, &target, &mut log), Err(reason2.into())); assert_eq!(log.reads()[3].phase, RecoveryReadPhase::Confirmation); assert_warning(&log, reason2, warning(RecoveryWarningState::Possible, reason2, vec![4], Some(RecoveryWarningStockVerdict::NotStock)));
        let (hw, target) = a770_fan_setup("curve"); let mut log = RecoveryEvidenceLog::new(); let reason3 = "recovery: the fan Auto patch did not prove full stock (fan mode is curve, stock is auto). The GPU may be partly reset";
        assert_eq!(restore_stock_logged(&hw, &target, &mut log), Err(reason3.into())); assert_eq!(log.reads()[2].phase, RecoveryReadPhase::FanPatch); assert_warning(&log, reason3, warning(RecoveryWarningState::Possible, reason3, vec![3], Some(RecoveryWarningStockVerdict::NotStock)));
        let (row, target) = log_target(48); let hw = FakeHardware::new(&row); let (stock, raised) = (hw.reset_state.clone(), hw.evidence.state.clone()); for _ in 0..6 { hw.read_states.lock().unwrap().extend([Ok(stock.clone()), Ok(raised.clone())]); }
        let mut log = RecoveryEvidenceLog::new(); let reason4 = "recovery: stock was not proven after the driver reset (powerLimitW is 140, stock default is 100). The GPU may be partly reset";
        assert_eq!(restore_stock_logged(&hw, &target, &mut log), Err(reason4.into())); assert_eq!(log.reads()[12].phase, RecoveryReadPhase::Confirmation); assert_warning(&log, reason4, warning(RecoveryWarningState::Possible, reason4, vec![13], Some(RecoveryWarningStockVerdict::NotStock)));
        let (row, target) = log_target(49); let mut hw = FakeHardware::new(&row); hw.reset = DriverReset::Unavailable; hw.read_states.lock().unwrap().push(Ok(hw.evidence.state.clone())); let mut log = RecoveryEvidenceLog::new(); let reason5 = "recovery: powerLimitW is 140, stock default is 100. The GPU may be partly reset";
        assert_eq!(restore_stock_logged(&hw, &target, &mut log), Err(reason5.into())); assert_eq!(log.reads().len(), 2); assert_warning(&log, reason5, warning(RecoveryWarningState::Possible, reason5, vec![2], Some(RecoveryWarningStockVerdict::NotStock)));
        let (row, target) = log_target(50); let mut hw = FakeHardware::new(&row); hw.reset = DriverReset::Unavailable; let mut notstock = hw.reset_state.clone(); notstock["fanMode"] = json!("fixed"); *hw.patch_state.lock().unwrap() = Some(notstock); let mut log = RecoveryEvidenceLog::new(); let reason6 = "recovery: fan mode is fixed, stock is auto. The GPU may be partly reset";
        assert_eq!(restore_stock_logged(&hw, &target, &mut log), Err(reason6.into())); assert_eq!(seqs(&log), vec![1]); assert_warning(&log, reason6, warning(RecoveryWarningState::Unprovable, reason6, vec![], None));
        let (row, target) = log_target(51); let mut reads = RecoveryEvidenceLog::new(); assert!(prove_stock_logged(&FakeHardware::new(&row), &target, &mut reads).is_ok());
        assert!(validate_partial_reset_warning(&warning(RecoveryWarningState::Unprovable, "r", vec![], None), reads.reads()).is_ok());
        assert!(validate_partial_reset_warning(&warning(RecoveryWarningState::Unprovable, "r", vec![], Some(RecoveryWarningStockVerdict::NotStock)), reads.reads()).is_err());
        assert!(validate_partial_reset_warning(&warning(RecoveryWarningState::Possible, "r", vec![], None), reads.reads()).is_err());
        assert!(validate_partial_reset_warning(&warning(RecoveryWarningState::Possible, "r", vec![], Some(RecoveryWarningStockVerdict::NotStock)), reads.reads()).is_err());
        for (state, verdict) in [(RecoveryWarningState::Possible, Some(RecoveryWarningStockVerdict::NotStock)), (RecoveryWarningState::Unprovable, None)] {
            assert!(validate_partial_reset_warning(&warning(state, "r", vec![1], verdict), reads.reads()).is_ok());
            for bad in [vec![1, 1], vec![2], vec![0], vec![MAX_RECOVERY_EVIDENCE_SEQ + 1]] { assert!(validate_partial_reset_warning(&warning(state, "r", bad.clone(), verdict), reads.reads()).is_err(), "{state:?} {bad:?}"); }
            let mut unwritten = warning(state, "r", vec![1], verdict); unwritten.write_attempted = false; assert!(validate_partial_reset_warning(&unwritten, reads.reads()).is_err());
        }
        let (row, target) = log_target(52); let success = FakeHardware::new(&row); let mut log = RecoveryEvidenceLog::new(); assert_eq!(restore_stock_logged(&success, &target, &mut log), Ok(StockVerdict::Stock)); assert!(log.partial_reset_warning().is_none());
        let (other, _) = log_target(53); let mut prewrite = FakeHardware::new(&row); prewrite.swap_after_evidence = Some(vec![other]); let mut log = RecoveryEvidenceLog::new(); assert!(restore_stock_logged(&prewrite, &target, &mut log).is_err()); assert_eq!(prewrite.writes(), 0); assert!(log.partial_reset_warning().is_none());
        let mut decoy = FakeHardware::new(&row); decoy.reset = DriverReset::Unavailable; decoy.patch_error = Some("the GPU may be partly reset".into()); let mut log = RecoveryEvidenceLog::new(); assert_eq!(restore_stock_logged(&decoy, &target, &mut log), Err("the GPU may be partly reset".into())); assert!(decoy.writes() > 0); assert!(log.partial_reset_warning().is_none());
    }

    #[test]
    fn existing_prove_and_restore_wrappers_and_recovery_hardware_behavior_are_unchanged() {
        let _: fn(&dyn RecoveryHardware, &RecoveryTarget) -> Result<StockVerdict, String> = prove_stock;
        let _: fn(&dyn RecoveryHardware, &RecoveryTarget) -> Result<StockVerdict, String> = restore_stock;
        let (row, target) = log_target(54); let untouched = RecoveryEvidenceLog::new();
        let wrapper = FakeHardware::new(&row); let logged = FakeHardware::new(&row); let mut log = RecoveryEvidenceLog::new();
        assert_eq!(prove_stock(&wrapper, &target), prove_stock_logged(&logged, &target, &mut log)); assert_eq!(*wrapper.seen.lock().unwrap(), *logged.seen.lock().unwrap());
        assert_eq!(untouched, RecoveryEvidenceLog::new()); assert_eq!(untouched.next_seq(), 1); assert!(untouched.reads().is_empty());
        let wrapper = FakeHardware::new(&row); let logged = FakeHardware::new(&row); let mut log = RecoveryEvidenceLog::new();
        let wrapper_result = restore_stock(&wrapper, &target); assert!(matches!(wrapper_result, Ok(StockVerdict::Stock))); assert_eq!(wrapper_result, restore_stock_logged(&logged, &target, &mut log)); assert_eq!(*wrapper.seen.lock().unwrap(), *logged.seen.lock().unwrap()); assert_eq!((wrapper.writes(), wrapper.stock_proven_calls.load(Ordering::SeqCst)), (logged.writes(), logged.stock_proven_calls.load(Ordering::SeqCst)));
        let mut wrapper = FakeHardware::new(&row); wrapper.reset = DriverReset::Unavailable; let mut logged = FakeHardware::new(&row); logged.reset = DriverReset::Unavailable; let mut log = RecoveryEvidenceLog::new();
        let wrapper_result = restore_stock(&wrapper, &target); assert_eq!(wrapper_result, Ok(StockVerdict::Stock)); assert_eq!(wrapper_result, restore_stock_logged(&logged, &target, &mut log)); assert_eq!(*wrapper.seen.lock().unwrap(), *logged.seen.lock().unwrap());
        let mut wrapper = FakeHardware::new(&row); wrapper.reset_error = Some("reset failed".into()); let mut logged = FakeHardware::new(&row); logged.reset_error = Some("reset failed".into()); let mut log = RecoveryEvidenceLog::new();
        let wrapper_err = restore_stock(&wrapper, &target).unwrap_err(); assert_eq!(wrapper_err, "reset failed"); assert_eq!(restore_stock_logged(&logged, &target, &mut log).unwrap_err(), wrapper_err); assert_eq!(*wrapper.seen.lock().unwrap(), *logged.seen.lock().unwrap());
        let mut wrapper = FakeHardware::new(&row); wrapper.evidence_error = Some("evidence failed".into()); let mut logged = FakeHardware::new(&row); logged.evidence_error = Some("evidence failed".into()); let mut log = RecoveryEvidenceLog::new();
        assert_eq!(prove_stock(&wrapper, &target).unwrap_err(), "evidence failed"); assert_eq!(prove_stock_logged(&logged, &target, &mut log).unwrap_err(), "evidence failed"); assert_eq!(*wrapper.seen.lock().unwrap(), *logged.seen.lock().unwrap());
        assert_eq!(untouched, RecoveryEvidenceLog::new(), "wrappers have no log/sequence side effects");
        let hw: &dyn RecoveryHardware = &FakeHardware::new(&row); assert!(hw.inventory().is_ok() && hw.evidence(&target).is_ok() && hw.read_state(&target).is_ok());
        assert!(matches!(hw.driver_reset(&target), Ok(DriverReset::Reset)) && hw.patch_reset(&target, &json!({})).is_ok());
        assert!(hw.wait_idle(std::time::Duration::from_millis(0)) && !hw.write_in_flight()); hw.stock_proven(&target);
    }

    #[test]
    fn forbidden_evidence_remains_omitted_and_no_inferred_claims() {
        assert_eq!([RecoveryReadSource::Evidence.as_str(), RecoveryReadSource::State.as_str()], ["evidence", "state"]);
        assert_eq!([RecoveryReadPhase::InitialProve.as_str(), RecoveryReadPhase::RestoreInitial.as_str(), RecoveryReadPhase::PostReset.as_str(), RecoveryReadPhase::Confirmation.as_str(), RecoveryReadPhase::FanPatch.as_str(), RecoveryReadPhase::CoreOffset.as_str()], ["initial-prove", "restore-initial", "post-reset", "confirmation", "fan-patch", "core-offset"]);
        assert_eq!((RecoveryReadVerdict::Stock.verdict(), RecoveryReadVerdict::Stock.reason()), ("stock", None));
        for (verdict, name) in [(RecoveryReadVerdict::NotStock("why".into()), "not-stock"), (RecoveryReadVerdict::Unprovable("why".into()), "unprovable")] { assert_eq!(verdict.verdict(), name); assert_eq!(verdict.reason(), Some("why")); }
        assert_eq!([RecoveryWarningState::Possible.as_str(), RecoveryWarningState::Unprovable.as_str()], ["possible", "unprovable"]);
        assert_eq!([RecoveryWarningStockVerdict::NotStock.as_str(), RecoveryWarningStockVerdict::Unprovable.as_str()], ["not-stock", "unprovable"]);
        let empty = RecoveryEvidenceLog::new();
        assert_eq!(format!("{empty:?}"), "RecoveryEvidenceLog { next_seq: 1, witness: None, driver_reset: None, waiver: None, reads: [], partial_reset_warning: None }");
        let RecoveryEvidenceLog { next_seq: _, witness: _, driver_reset: _, waiver: _, reads: _, partial_reset_warning: _ } = &empty;
        let sample_warning = warning(RecoveryWarningState::Unprovable, "r", vec![], None);
        let RecoveryPartialResetWarningRecord { state: _, reason: _, read_seqs: _, write_attempted: _, stock_verdict: _ } = &sample_warning;
        let (row, target) = log_target(55); let hw = FakeHardware::new(&row); let mut log = RecoveryEvidenceLog::new();
        assert_eq!(restore_stock_logged(&hw, &target, &mut log), Ok(StockVerdict::Stock)); assert!(log.partial_reset_warning().is_none());
        let RecoveryReadRecord { seq: _, source: _, phase: _, device_key: _, result: _ } = &log.reads()[0];
        for forbidden in ["perControl", "lastAttemptUnixMs", "lastReportedW", "timestamp", "retest", "lkg", "LKG"] { assert!(!format!("{log:?}").contains(forbidden), "{forbidden}"); }
        let lkg_hw = FakeHardware::new(&row); let tuple = crate::backend::tuning_lkg::LkgTuple::from_state(&lkg_hw.reset_state); let before = log.clone();
        assert_eq!(restore_lkg(&lkg_hw, &target, &tuple), Ok(())); assert_eq!(log, before); assert!(lkg_hw.seen.lock().unwrap().iter().any(|entry| entry["step"] == "read_state")); assert!(lkg_hw.writes() > 0); assert_eq!(RecoveryEvidenceLog::new().next_seq(), 1);
        let (row, target) = log_target(56); let mut hw = FakeHardware::new(&row); let trap = trap_snapshot(); hw.evidence = RecoveryEvidence { witness: RecoveryWitness::from_snapshot(&trap, &row), state: map_state(&trap, &row) }; let mut log = RecoveryEvidenceLog::new();
        let reason = "powerLimitW is exposed by the driver, but its default could not be read"; assert_eq!(prove_stock_logged(&hw, &target, &mut log), Ok(StockVerdict::Unprovable(reason.into())));
        assert_eq!(log.reads()[0].result, RecoveryReadResult::Ok { state: map_state(&trap, &row), verdict: Some(RecoveryReadVerdict::Unprovable(reason.into())) }); assert!(log.partial_reset_warning().is_none());
    }

    fn a380_row() -> Value {
        recovery_row_for_device(1, 9, LUID_A, 0x56a5, "Intel Arc A380")
    }

    fn a380_power_case(live_igcl: f64, live_pair: A380PowerPair, stock: A380StockPowerRestore) -> (FakeHardware, RecoveryTarget) {
        let row = a380_row();
        let key = row["deviceKey"].as_str().unwrap();
        let target = RecoveryTarget::resolve_in(&[row.clone()], key).unwrap();
        let mut hw = FakeHardware::new(&row);
        let mut witness = RecoveryWitness::from_snapshot(&empty_snapshot(), &row);
        witness.oc_supported = true;
        witness.controls.insert("powerLimitW", ControlRead::Supported { default: Some(stock.igcl_default_w) });
        witness.a380_stock_power = Some(A380StockPower::Captured {
            sustained_w: stock.sustained_w,
            burst_w: stock.burst_w,
        });
        let mut evidence_state = json!({"powerLimitW": live_igcl});
        evidence_state["deviceKey"] = json!(key);
        hw.evidence = RecoveryEvidence { witness, state: evidence_state };
        hw.reset_state = json!({"powerLimitW": stock.igcl_default_w, "deviceKey": key});
        *hw.power_pair_before.lock().unwrap() = Some(live_pair);
        *hw.power_pair_after.lock().unwrap() = Some(A380PowerPair {
            sustained_w: stock.sustained_w,
            burst_w: stock.burst_w,
        });
        let mut post_reset = hw.reset_state.clone();
        post_reset["powerLimitW"] = json!(live_igcl);
        hw.read_states.lock().unwrap().push(Ok(post_reset));
        (hw, target)
    }

    #[test]
    fn a380_stock_power_unknown_reference_attempts_reset_but_never_claims_stock() {
        let stock = A380StockPowerRestore { sustained_w: 43.0, burst_w: 43.0, igcl_default_w: 43.0 };
        let (mut hw, target) = a380_power_case(64.0, A380PowerPair { sustained_w: 64.0, burst_w: 43.0 }, stock);
        hw.evidence.witness.a380_stock_power = None;
        hw.read_states.lock().unwrap().clear();
        let mut log = RecoveryEvidenceLog::new();
        let error = restore_stock_logged(&hw, &target, &mut log).unwrap_err();
        assert!(error.contains("reset attempted") && error.contains("unverified"), "{error}");
        let seen = hw.seen.lock().unwrap();
        assert_eq!(seen.iter().filter(|e| e["step"] == "driver_reset").count(), 1);
        assert!(seen.iter().any(|e| e["step"] == "read_state"));
        assert!(seen.iter().any(|e| e["step"] == "read_a380_power_pair"));
        assert!(hw.power_restores.lock().unwrap().is_empty());
        assert_eq!(hw.stock_proven_calls.load(Ordering::SeqCst), 0);
        assert!(log.partial_reset_warning().is_some());
    }

    #[test]
    fn a380_stock_power_supported_readable_unlocked_lock_allows_one_reset() {
        let stock = A380StockPowerRestore { sustained_w: 43.0, burst_w: 43.0, igcl_default_w: 43.0 };
        let (mut hw, target) = a380_power_case(64.0, A380PowerPair { sustained_w: 64.0, burst_w: 43.0 }, stock);
        hw.evidence.witness.a380_stock_power = None;
        hw.evidence.witness.controls.insert("gpuLock", ControlRead::Supported { default: Some(0.0) });
        hw.evidence.state["gpuLock"] = json!({"voltageV": 0.0, "freqMhz": 0.0});
        hw.reset_state["gpuLock"] = json!({"voltageV": 0.0, "freqMhz": 0.0});
        hw.read_states.lock().unwrap().clear();
        let error = restore_stock(&hw, &target).unwrap_err();
        assert!(error.contains("reset attempted") && error.contains("unverified"), "{error}");
        let seen = hw.seen.lock().unwrap();
        assert_eq!(seen.iter().filter(|e| e["step"] == "driver_reset").count(), 1);
        assert!(seen.iter().any(|e| e["step"] == "read_state"));
        assert!(hw.power_restores.lock().unwrap().is_empty());
        assert_eq!(hw.stock_proven_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a380_stock_power_supported_null_lock_attempts_one_unverified_reset() {
        let stock = A380StockPowerRestore { sustained_w: 43.0, burst_w: 43.0, igcl_default_w: 43.0 };
        let (mut hw, target) = a380_power_case(64.0, A380PowerPair { sustained_w: 64.0, burst_w: 43.0 }, stock);
        hw.evidence.witness.a380_stock_power = None;
        hw.evidence.witness.controls.insert("gpuLock", ControlRead::Supported { default: Some(0.0) });
        hw.evidence.state["gpuLock"] = Value::Null;
        hw.reset_state["gpuLock"] = Value::Null;
        hw.read_states.lock().unwrap().clear();
        let mut log = RecoveryEvidenceLog::new();
        let error = restore_stock_logged(&hw, &target, &mut log).unwrap_err();
        assert!(error.contains("reset attempted") && error.contains("unverified") && error.contains("lock"), "{error}");
        let seen = hw.seen.lock().unwrap();
        assert_eq!(seen.iter().filter(|e| e["step"] == "driver_reset").count(), 1);
        assert!(seen.iter().any(|e| e["step"] == "read_state"));
        assert!(seen.iter().all(|e| e["step"] != "patch_reset"));
        assert!(hw.power_restores.lock().unwrap().is_empty());
        assert_eq!(hw.stock_proven_calls.load(Ordering::SeqCst), 0);
        assert!(log.partial_reset_warning().is_some());
    }

    #[test]
    fn a380_stock_power_unknown_reference_never_bypasses_missing_evidence() {
        let stock = A380StockPowerRestore { sustained_w: 43.0, burst_w: 43.0, igcl_default_w: 43.0 };
        for missing in ["pair", "default", "other-default", "other-state", "identity", "lock-and-other", "lock-and-identity"] {
            let (mut hw, target) = a380_power_case(64.0, A380PowerPair { sustained_w: 64.0, burst_w: 43.0 }, stock);
            hw.evidence.witness.a380_stock_power = None;
            match missing {
                "pair" => *hw.power_pair_before.lock().unwrap() = None,
                "default" => { hw.evidence.witness.controls.insert("powerLimitW", ControlRead::Supported { default: None }); },
                "other-default" => { hw.evidence.witness.controls.insert("tempLimitC", ControlRead::Supported { default: None }); },
                "other-state" => { hw.evidence.witness.controls.insert("tempLimitC", ControlRead::Supported { default: Some(90.0) }); },
                "identity" => hw.evidence.witness.device_key = "wrong-device".into(),
                "lock-and-other" => {
                    hw.evidence.witness.controls.insert("gpuLock", ControlRead::Supported { default: Some(0.0) });
                    hw.evidence.state["gpuLock"] = Value::Null;
                    hw.evidence.witness.controls.insert("tempLimitC", ControlRead::Supported { default: None });
                },
                "lock-and-identity" => {
                    hw.evidence.witness.controls.insert("gpuLock", ControlRead::Supported { default: Some(0.0) });
                    hw.evidence.state["gpuLock"] = Value::Null;
                    hw.evidence.witness.device_key = "wrong-device".into();
                },
                _ => unreachable!(),
            }
            assert!(restore_stock(&hw, &target).is_err(), "{missing}");
            assert!(hw.seen.lock().unwrap().iter().all(|e| e["step"] != "driver_reset"), "{missing}");
            assert_eq!(hw.writes(), 0, "{missing}");
        }
    }

    #[test]
    fn a380_stock_power_unknown_reference_reset_failures_never_patch_or_clear() {
        let stock = A380StockPowerRestore { sustained_w: 43.0, burst_w: 43.0, igcl_default_w: 43.0 };
        for case in ["unavailable", "failure", "identity-change", "read-failure"] {
            let (mut hw, target) = a380_power_case(64.0, A380PowerPair { sustained_w: 64.0, burst_w: 43.0 }, stock);
            hw.evidence.witness.a380_stock_power = None;
            hw.read_states.lock().unwrap().clear();
            match case {
                "unavailable" => hw.reset = DriverReset::Unavailable,
                "failure" => hw.reset_error = Some("reset refused".into()),
                "identity-change" => hw.swap_after_reset = Some(vec![recovery_row_for_device(1, 9, LUID_B, 0x56a5, "Intel Arc A380")]),
                "read-failure" => hw.read_states.lock().unwrap().push(Err("post-reset read failed".into())),
                _ => unreachable!(),
            }
            let mut log = RecoveryEvidenceLog::new();
            assert!(restore_stock_logged(&hw, &target, &mut log).is_err(), "{case}");
            assert!(hw.power_restores.lock().unwrap().is_empty(), "{case}");
            assert_eq!(hw.stock_proven_calls.load(Ordering::SeqCst), 0, "{case}");
            assert!(hw.seen.lock().unwrap().iter().all(|e| e["step"] != "patch_reset"), "{case}");
            if case == "identity-change" || case == "read-failure" { assert!(log.partial_reset_warning().is_some(), "{case}"); }
        }
    }

    #[test]
    fn a380_stock_power_unknown_reference_post_reset_unreadable_or_partial_stays_failed() {
        let stock = A380StockPowerRestore { sustained_w: 43.0, burst_w: 43.0, igcl_default_w: 43.0 };
        for case in ["pair", "state", "partial"] {
            let (mut hw, target) = a380_power_case(64.0, A380PowerPair { sustained_w: 64.0, burst_w: 43.0 }, stock);
            hw.evidence.witness.a380_stock_power = None;
            hw.read_states.lock().unwrap().clear();
            if case == "pair" {
                hw.power_pair_reads.lock().unwrap().extend([Ok(Some(A380PowerPair { sustained_w: 64.0, burst_w: 43.0 })), Ok(None)]);
            } else if case == "state" {
                hw.read_states.lock().unwrap().push(Ok(json!({})));
            } else {
                hw.read_states.lock().unwrap().push(Ok(json!({"powerLimitW":64.0})));
            }
            let mut log = RecoveryEvidenceLog::new();
            let error = restore_stock_logged(&hw, &target, &mut log).unwrap_err();
            assert!(error.contains("reset attempted") && error.contains("unverified") && error.contains("partly reset"), "{case}: {error}");
            let expected = match case { "pair" => "could not be read", "state" => "incomplete", _ => "remain away" };
            assert!(error.contains(expected), "{case}: {error}");
            assert!(log.partial_reset_warning().is_some());
            assert!(hw.power_restores.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn a380_stock_power_igcl_default_does_not_make_unknown_raised_burst_stock() {
        let stock = A380StockPowerRestore { sustained_w: 43.0, burst_w: 43.0, igcl_default_w: 43.0 };
        let (mut hw, target) = a380_power_case(43.0, A380PowerPair { sustained_w: 43.0, burst_w: 64.0 }, stock);
        hw.evidence.witness.a380_stock_power = None;
        assert!(matches!(prove_stock(&hw, &target), Ok(StockVerdict::Unprovable(_))));
        assert!(restore_stock(&hw, &target).is_err());
        assert!(hw.power_restores.lock().unwrap().is_empty());
        assert_eq!(hw.stock_proven_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a380_stock_power_trusted_reference_allows_fresh_stock_proof() {
        let stock = A380StockPowerRestore { sustained_w: 43.0, burst_w: 43.0, igcl_default_w: 43.0 };
        let (hw, target) = a380_power_case(64.0, A380PowerPair { sustained_w: 43.0, burst_w: 43.0 }, stock);
        hw.read_states.lock().unwrap().clear();
        assert_eq!(restore_stock(&hw, &target), Ok(StockVerdict::Stock));
        assert!(hw.power_restores.lock().unwrap().is_empty());
        assert_eq!(hw.stock_proven_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a380_stock_power_patch_restores_igcl_and_both_captured_fields() {
        let stock = A380StockPowerRestore { sustained_w: 43.0, burst_w: 43.0, igcl_default_w: 43.0 };
        let (hw, target) = a380_power_case(64.0, A380PowerPair { sustained_w: 64.0, burst_w: 43.0 }, stock);
        let verdict = restore_stock(&hw, &target).expect("one patch restores stock");
        assert_eq!(verdict, StockVerdict::Stock);
        let restores = hw.power_restores.lock().unwrap().clone();
        assert_eq!(restores, vec![stock]);
        assert_eq!(hw.power_restore_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a380_stock_power_burst_stays_raised_is_not_stock_without_a_second_patch() {
        let stock = A380StockPowerRestore { sustained_w: 43.0, burst_w: 43.0, igcl_default_w: 43.0 };
        let (hw, target) = a380_power_case(64.0, A380PowerPair { sustained_w: 64.0, burst_w: 43.0 }, stock);
        *hw.power_pair_after.lock().unwrap() = Some(A380PowerPair { sustained_w: 43.0, burst_w: 64.0 });
        let error = restore_stock(&hw, &target).expect_err("raised burst is not stock");
        assert!(error.contains("burstW"), "{error}");
        assert!(error.contains("64"), "{error}");
        assert!(error.contains("43"), "{error}");
        assert!(matches!(error.as_str(), text if text.contains("NotStock") || text.contains("burstW")));
        assert_eq!(hw.power_restore_count.load(Ordering::SeqCst), 1, "no second power patch");
    }

    #[test]
    fn a380_stock_power_post_patch_not_stock_settles_on_a_later_read() {
        let stock = A380StockPowerRestore { sustained_w: 43.0, burst_w: 43.0, igcl_default_w: 43.0 };
        let (hw, target) = a380_power_case(64.0, A380PowerPair { sustained_w: 64.0, burst_w: 43.0 }, stock);
        let mut still_raised = hw.reset_state.clone();
        still_raised["powerLimitW"] = json!(64.0);
        hw.read_states.lock().unwrap().push(Ok(still_raised));
        let verdict = restore_stock(&hw, &target).expect("a later read can settle without a second patch");
        assert_eq!(verdict, StockVerdict::Stock);
        assert_eq!(hw.power_restore_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a380_stock_power_unavailable_restores_captured_burst_different_from_default() {
        let stock = A380StockPowerRestore { sustained_w: 43.0, burst_w: 50.0, igcl_default_w: 43.0 };
        let (mut hw, target) = a380_power_case(64.0, A380PowerPair { sustained_w: 64.0, burst_w: 64.0 }, stock);
        hw.reset = DriverReset::Unavailable;
        hw.read_states.lock().unwrap().clear();
        let verdict = restore_stock(&hw, &target).expect("unavailable arm restores the captured pair");
        assert_eq!(verdict, StockVerdict::Stock);
        let patch = hw.entry_for("patch_reset");
        assert!(patch["settings"].get("powerLimitW").is_none(), "scalar patch must not force the pair to Default: {patch}");
        let restores = hw.power_restores.lock().unwrap().clone();
        assert_eq!(restores, vec![stock]);
        assert_ne!(restores[0].burst_w, restores[0].igcl_default_w);
    }

    #[test]
    fn a380_stock_power_unreadable_pair_is_unprovable_and_runs_no_setter() {
        let row = a380_row();
        let key = row["deviceKey"].as_str().unwrap();
        let target = RecoveryTarget::resolve_in(&[row.clone()], key).unwrap();
        let mut hw = FakeHardware::new(&row);
        let mut witness = RecoveryWitness::from_snapshot(&empty_snapshot(), &row);
        witness.oc_supported = true;
        witness.controls.insert("powerLimitW", ControlRead::Supported { default: Some(43.0) });
        witness.a380_stock_power = Some(A380StockPower::Unreadable { field: "burstW" });
        hw.evidence = RecoveryEvidence { witness, state: json!({"powerLimitW": 64.0, "deviceKey": key}) };
        let error = restore_stock(&hw, &target).expect_err("unreadable stock power is unprovable");
        assert!(error.contains("burstW"), "{error}");
        assert!(error.to_ascii_lowercase().contains("unprovable") || error.contains("could not be read"), "{error}");
        assert_eq!(hw.writes(), 0, "no reset or patch setter");
        assert!(hw.power_restores.lock().unwrap().is_empty());
        assert!(hw.seen.lock().unwrap().iter().all(|entry| entry["step"] != "driver_reset" && entry["step"] != "patch_reset"));
    }
}
