//! Host-initiated profile apply entry point (boot/tray actions).
//!
//! Boot (`--boot-apply`) and tray ("apply-profile") applies are host-originated:
//! they name a profile id, while the native apply seam is keyed on a renderer
//! `apply-settings` payload carrying physical target proof. This module turns
//! the id into that proven payload and runs the same shared profile preflight
//! planner a renderer apply uses.
//!
//! Slice 1 stops at the payload and the plan. Slice 2 (`apply_host_profile`)
//! owns the host-owned reads (settings, profiles, native inventory, the
//! `get-capabilities` snapshot) and executes the plan exactly once through
//! `execute_host_profile_apply`, on the host's single shared apply route. Every
//! case the host cannot prove returns `Delegate` so the caller keeps the
//! compatibility broker route; nothing is ever guessed, and `Delegate` always
//! means nothing was written.
//!
//! Target selection mirrors Electron's three-source precedence
//! (`src/main/apply-on-boot.js:357-364`): the profile's own `deviceKey`, then
//! the per-apply `deviceKey` argument, then the persisted
//! `settings.deviceKey`. The middle source is not optional: boot and tray
//! apply one profile per physical GPU and pass the `activeProfileIds` map key
//! when the profile carries no own key (`src/main/tray-apply.js:74-84`,
//! `src/main/boot-apply-mode.js:64`). Dropping it silently applies a legacy
//! profile to whatever GPU the global selection points at.

use super::{
    apply_gates::{
        extended_unavailable_per_control, split_profile_by_driver_witness, unsupported_legacy_targets,
        is_sysman_primary_power_request, oc_mode_refusal, refusal_per_control,
        LimitsKey, EXTENDED_UNAVAILABLE_MSG,
        OC_MODE_ADVANCED,
    },
    gpu_apply_identity::{identity_from_row, ApplyIdentity},
    gpu_devices,
    profile_apply_preflight::{ProfileApplyPlan, ProfileTempCeilings},
    profile_store::{profile_by_id, ProfileStore},
    services, wire,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::{Condvar, Mutex};

/// Which host is asking. Only the elevated native host may apply natively;
/// mock and unelevated runs always fall back to the compatibility broker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostApplyHost {
    ElevatedNative,
    Unelevated,
    Mock,
}

/// A host-resolved physical apply target. Unlike renderer proof, this is
/// derived from the inventory the host just read, so there is no renderer
/// session to be stale against.
#[derive(Clone, Debug, PartialEq)]
pub struct HostTarget {
    pub device_id: u64,
    pub device_key: String,
    pub physical_target: Value,
}

/// Typed failure for profile/device resolution. Compatibility callers usually
/// delegate; boot records a blocked preflight instead. Variants keep the cause.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostApplyFailure {
    ProfileNotFound { profile_id: String },
    ProfileStore { message: String },
    ProfileInvalid { message: String },
    NoDevices,
    NoPersistedDevice,
    DeviceNotEnumerated { device_key: String },
    DeviceAmbiguous { device_key: String },
    DeviceNotWritable { device_key: String },
    DeviceIdentity { message: String },
}

impl HostApplyFailure {
    /// Electron's boot/tray reason vocabulary where it exists. The three
    /// target-resolution messages are intentionally native-specific: more
    /// precise and omitting persisted GPU keys.
    pub fn reason(&self) -> String {
        match self {
            Self::ProfileNotFound { profile_id } => format!("profile '{profile_id}' not found"),
            Self::ProfileStore { message } => format!("profile store unavailable: {message}"),
            Self::ProfileInvalid { message } => format!("profile invalid: {message}"),
            Self::NoDevices => "no devices enumerated".into(),
            Self::NoPersistedDevice => "no persisted GPU selection".into(),
            Self::DeviceNotEnumerated { .. } => {
                "GPU target key is not present in the current native inventory".into()
            }
            Self::DeviceAmbiguous { .. } => {
                "GPU target key matches multiple native inventory rows".into()
            }
            Self::DeviceNotWritable { .. } => {
                "GPU target matches a read-only or identity-ambiguous inventory row".into()
            }
            Self::DeviceIdentity { message } => {
                format!("device target resolution failed: {message}")
            }
        }
    }
}

/// Why a refusal stopped the apply. The first five are config refusals made
/// before any setter; `Driver` is the driver's own per-control answer and
/// `ExecutionFailed` is the fail-closed terminal case where a setter may have
/// run. `flags` keeps Electron's reply vocabulary so the feedback slice can map
/// it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostRefusalKind {
    Ceiling,
    Identity,
    ExtendedUnavailable,
    Waiver,
    CapabilityCeiling,
    RefusalCacheUnavailable,
    /// The native apply answered with per-control refusals.
    Driver,
    /// The execution failed or is unverifiable. Nothing is retried through the
    /// compatibility broker because a setter may already have run.
    ExecutionFailed,
}

impl HostRefusalKind {
    pub fn category(self) -> &'static str {
        match self {
            Self::Ceiling => "ceiling-refused",
            Self::Identity => "identity-refused",
            Self::ExtendedUnavailable => "extended-controls-unavailable",
            Self::Waiver => "waiver-refused",
            Self::CapabilityCeiling => "capability-ceiling-refused",
            Self::RefusalCacheUnavailable => "refusal-cache-unavailable",
            Self::Driver => "driver-refused",
            Self::ExecutionFailed => "execution-failed",
        }
    }

    pub fn flags(self) -> Value {
        match self {
            Self::Ceiling => json!({ "ocModeRefused": true }),
            Self::Identity => json!({}),
            Self::ExtendedUnavailable => json!({ "extendedUnavailable": true }),
            Self::Waiver => json!({}),
            Self::CapabilityCeiling => json!({ "capabilityCeilingRefused": true }),
            Self::RefusalCacheUnavailable => json!({ "temperatureRefusalCacheUnavailable": true }),
            Self::Driver => json!({}),
            Self::ExecutionFailed => json!({ "applyFailed": true }),
        }
    }
}

/// A proven payload plus the shared preflight plan.
#[derive(Clone, Debug, PartialEq)]
pub struct HostApplyPlan {
    /// Tagged wire args, exactly the renderer `apply-settings` array shape.
    pub payload: Value,
    pub target: HostTarget,
    /// Profile settings after the planner routed refused controls out.
    pub routed_settings: Value,
    /// Per-control refusals; empty unless the planner refused a subset.
    pub refused_per_control: Value,
}

/// The host entry point's decision.
#[derive(Clone, Debug, PartialEq)]
pub enum HostApplyOutcome {
    /// The payload is proven but not yet executed. `execute_host_profile_apply`
    /// consumes it: this is the only outcome that may reach a setter.
    Planned(HostApplyPlan),
    Applied { result: Value, state: Value },
    Refused { reason: String, per_control: Value, kind: HostRefusalKind },
    AlreadyApplied { result: Value, state: Value },
    /// Nothing was written and the caller must keep the compatibility broker
    /// route. This is the only fallback signal; it is never combined with an
    /// apply.
    Delegate { reason: String },
}

impl HostApplyOutcome {
    pub fn delegate(reason: impl Into<String>) -> Self {
        Self::Delegate { reason: reason.into() }
    }

    /// Electron's `reason` field for the terminal outcomes that carry one.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Refused { reason, .. } | Self::Delegate { reason } => Some(reason),
            _ => None,
        }
    }

    pub fn category(&self) -> &'static str {
        match self {
            Self::Planned(_) => "planned",
            Self::Applied { .. } => "applied",
            Self::AlreadyApplied { .. } => "already-applied",
            Self::Refused { kind, .. } => kind.category(),
            Self::Delegate { .. } => "delegate",
        }
    }
}

/// Native boot-apply status. The legacy `ok`, `detail` and `at` fields remain
/// present in the serialized report; these additive fields identify which
/// startup stage completed without exposing profile settings or GPU state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum BootApplyStatus {
    Starting,
    Disabled,
    NoActiveEntries,
    StoreFailure,
    InventoryFailure,
    PreflightBlocked,
    Applying,
    Partial,
    Completed,
    Failed,
}

impl BootApplyStatus {
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Starting | Self::Applying)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum BootApplyEntryStatus {
    Planned,
    Blocked,
    NotAttempted,
    Applying,
    Partial,
    Completed,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootApplyBlocker {
    pub profile_id: String,
    pub category: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootApplyEntryReport {
    pub profile_id: String,
    pub status: BootApplyEntryStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Only populated from a successfully resolved native target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused_controls: Option<Vec<String>>,
}

/// What the boot journal recovery decided, attached to the terminal boot
/// report so the renderer and an offline reviewer see why the tuning was (or
/// was not) touched.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootRecoveryEvidence {
    /// `tuning-restored` (a `stage:"manual"` lease), `sweep-restored` (an
    /// Auto-OC sweep record) or `none` (no pending record: nothing was
    /// written and the saved tuning was left as-is).
    pub kind: String,
    /// The record's durable device key, when a record was pending.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The recovery code (`restored`, `already-stock`, `no-journal`,
    /// `failed`, `unreadable`, `timeout`, `skipped`, ...).
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// True when the previous session left its `session-open.json` marker.
    pub unclean: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootApplyReport {
    pub ok: bool,
    pub detail: String,
    pub at: u64,
    pub status: BootApplyStatus,
    pub entries: Vec<BootApplyEntryReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocker: Option<BootApplyBlocker>,
    /// Boot journal-recovery evidence. Absent until the boot worker attaches
    /// it, and absent entirely on a host that runs no native boot recovery.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery: Option<BootRecoveryEvidence>,
}

impl BootApplyReport {
    pub fn cancelled() -> Self {
        Self::new(BootApplyStatus::Failed, false, "Native boot apply cancelled during shutdown")
    }

    pub fn cancel(&mut self) {
        self.status = BootApplyStatus::Failed;
        self.ok = false;
        self.detail = "Native boot apply cancelled during shutdown; earlier operations may have applied".into();
        for entry in &mut self.entries {
            if matches!(entry.status, BootApplyEntryStatus::Planned | BootApplyEntryStatus::Applying) {
                entry.status = BootApplyEntryStatus::NotAttempted;
                entry.category = None;
                entry.reason = None;
            }
        }
    }
    pub fn new(status: BootApplyStatus, ok: bool, detail: impl Into<String>) -> Self {
        Self {
            ok,
            detail: detail.into(),
            at: unix_time_ms(),
            status,
            entries: Vec::new(),
            blocker: None,
            recovery: None,
        }
    }

    pub fn is_terminal(&self) -> bool {
        self.status.is_terminal()
    }

    /// Finalize the diagnostic after every preflighted profile was passed
    /// through the existing executor. A routed subset with preflight refusals
    /// is never represented as a full success.
    pub fn finish_execution(&mut self, all_planned: bool) {
        let failure = self
            .entries
            .iter()
            .find(|entry| entry.status == BootApplyEntryStatus::Failed);
        let partial_count = self
            .entries
            .iter()
            .filter(|entry| entry.status == BootApplyEntryStatus::Partial)
            .count();
        let all_succeeded = all_planned
            && !self.entries.is_empty()
            && self
                .entries
                .iter()
                .all(|entry| entry.status == BootApplyEntryStatus::Completed);

        self.ok = all_succeeded;
        self.status = if all_succeeded {
            BootApplyStatus::Completed
        } else if all_planned && failure.is_none() && partial_count > 0 {
            BootApplyStatus::Partial
        } else {
            BootApplyStatus::Failed
        };
        self.detail = if all_succeeded {
            format!("Applied {} active profile(s)", self.entries.len())
        } else if let Some(entry) = failure {
            let reason = entry.reason.as_deref().unwrap_or("native apply did not complete");
            if partial_count > 0 {
                format!(
                    "Profile '{}': {reason}; {partial_count} other profile(s) may have applied routed controls while refusing others",
                    entry.profile_id
                )
            } else {
                format!("Profile '{}': {reason}", entry.profile_id)
            }
        } else if partial_count > 0 {
            format!(
                "Partially applied {partial_count} profile(s); routed controls may have applied while refused controls were skipped"
            )
        } else {
            "Native boot apply could not execute the planned batch".into()
        };
    }
}

/// The proof threshold for "the offset is at 0 V" (one product mV step).
const VOLTAGE_RESTORED_EPSILON_V: f64 = 0.0005;

fn finite_number(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|value| value.is_finite())
}

/// `Math.round`: JS rounds `-x.5` toward +infinity where `f64::round` rounds
/// away from zero. The requested whole-mV value must render identically on
/// both surfaces, so the JS rule is reproduced rather than assumed.
fn round_like_js(value: f64) -> f64 {
    (value + 0.5).floor()
}

/// The honest voltage-offset failure sentence for the NATIVE boot `detail`.
///
/// Mirrors `voltageNotRestoredText` (src/renderer/pure/errors.ts) and
/// `voltageNotRestoredClause` (src/main/tray.js) exactly. Both sides pin the
/// same literal: the Rust test `the_native_boot_detail_carries_the_identical_not_restored_clause`
/// and the JS test `the strong sentence is the exact literal the native boot
/// detail emits`. Strong only on proof - a
/// post-rollback read proving the offset clear, or a pre-write Sysman baseline
/// of 0 at a known scale with no rollback attempted. `igclOffsetCleared` alone
/// is not proof: it only says the IGCL writer cleared its own offset before
/// the Sysman writer ran.
pub fn voltage_not_restored_clause(per: &Value) -> Option<String> {
    if per.get("ok").and_then(Value::as_bool) == Some(true) { return None; }
    let context = per.get("sysmanContext");
    let requested = finite_number(context.and_then(|context| context.get("requestedOffsetV")))?;
    let requested_mv = round_like_js(requested * 1000.0);
    if requested_mv == 0.0 { return None; }
    let rollback = per.get("rollback");
    let read_back = finite_number(rollback.and_then(|rollback| rollback.get("readBack"))
        .and_then(|read_back| read_back.get("offsetV")));
    let rollback_proven_clear = rollback.and_then(|rollback| rollback.get("ok"))
        .and_then(Value::as_bool) == Some(true)
        && read_back.is_some_and(|offset| offset.abs() <= VOLTAGE_RESTORED_EPSILON_V);
    let scale = finite_number(context.and_then(|context| context.get("scale")));
    let baseline = finite_number(context.and_then(|context| context.get("baselineOffsetNative")));
    let baseline_proven_clear = scale.is_some()
        && baseline.is_some_and(|offset| offset.abs() <= VOLTAGE_RESTORED_EPSILON_V);
    let rollback_attempted = rollback.and_then(|rollback| rollback.get("attempted"))
        .and_then(Value::as_bool) == Some(true);
    let strong = rollback_proven_clear
        || (per.get("igclOffsetCleared").and_then(Value::as_bool) == Some(true)
            && !rollback_attempted && baseline_proven_clear);
    let requested_mv = requested_mv as i64;
    if strong {
        return Some(format!("Voltage offset is currently 0 mV (stock); the profile's {requested_mv} mV was not restored. The driver did not accept the write. Refresh, then apply again."));
    }
    if per.get("stateMayHaveChanged").and_then(Value::as_bool) == Some(true) {
        return Some(format!("The voltage offset may now be 0 mV instead of the profile's {requested_mv} mV. Refresh before another apply."));
    }
    None
}

pub fn boot_apply_entry_report(
    prepared: &HostApplyBatchPrepared,
    outcome: &HostApplyOutcome,
) -> BootApplyEntryReport {
    let (target_key, refused_controls) = match &prepared.outcome {
        HostApplyOutcome::Planned(plan) => (
            Some(plan.target.device_key.clone()),
            plan.refused_per_control
                .as_object()
                .map(|refusals| refusals.keys().cloned().collect::<Vec<_>>())
                .filter(|controls| !controls.is_empty()),
        ),
        _ => (None, None),
    };
    let partial = refused_controls.is_some()
        && matches!(
            outcome,
            HostApplyOutcome::Applied { .. } | HostApplyOutcome::AlreadyApplied { .. }
        );

    let status = if partial {
        BootApplyEntryStatus::Partial
    } else if matches!(
        outcome,
        HostApplyOutcome::Applied { .. } | HostApplyOutcome::AlreadyApplied { .. }
    ) {
        BootApplyEntryStatus::Completed
    } else {
        BootApplyEntryStatus::Failed
    };
    let reason = if partial {
        Some(
            "Some requested controls were refused during preflight; routed controls may have applied"
                .into(),
        )
    } else {
        outcome.reason().map(str::to_owned)
    };
    // A failed entry names the voltage state exactly like the renderer toast
    // and the tray balloon: only the proof-carrying result produces a clause.
    let voltage = if status == BootApplyEntryStatus::Failed {
        let per_control = match outcome {
            HostApplyOutcome::Refused { per_control, .. } => Some(per_control),
            HostApplyOutcome::Applied { result, .. }
            | HostApplyOutcome::AlreadyApplied { result, .. } => result.get("perControl"),
            _ => None,
        };
        // The same key the renderer surfaces read: the canonical per-control
        // result of the voltage lane.
        per_control.and_then(|per_control| per_control.get("gpuVoltOffsetV"))
            .and_then(voltage_not_restored_clause)
    } else {
        None
    };
    let reason = match (reason, voltage) {
        (Some(reason), Some(clause)) => Some(format!("{reason} {clause}")),
        (reason, _) => reason,
    };

    BootApplyEntryReport {
        profile_id: prepared.profile_id.clone(),
        status,
        category: Some(if partial {
            "partial-apply".into()
        } else {
            outcome.category().to_owned()
        }),
        reason,
        target_key,
        refused_controls,
    }
}

fn unix_time_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

/// Shared native-only report storage. The renderer's existing outcome query
/// can wait for a terminal report without racing the detached apply worker.
#[derive(Default)]
pub struct BootApplyReportStore {
    report: Mutex<Option<BootApplyReport>>,
    changed: Condvar,
}

impl BootApplyReportStore {
    pub fn begin(&self) {
        self.set(BootApplyReport::new(
            BootApplyStatus::Starting,
            false,
            "Native boot apply is starting",
        ));
    }

    pub fn set(&self, mut report: BootApplyReport) {
        report.at = unix_time_ms();
        *self.report.lock().unwrap_or_else(|error| error.into_inner()) = Some(report);
        self.changed.notify_all();
    }

    pub fn update(&self, update: impl FnOnce(&mut BootApplyReport)) {
        let mut guard = self.report.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(report) = guard.as_mut() {
            update(report);
            report.at = unix_time_ms();
            self.changed.notify_all();
        }
    }

    pub fn snapshot(&self) -> Option<BootApplyReport> {
        self.report
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub fn wait_for_terminal(&self) -> Option<BootApplyReport> {
        let mut guard = self.report.lock().unwrap_or_else(|error| error.into_inner());
        loop {
            match guard.as_ref() {
                Some(report) if report.is_terminal() => return Some(report.clone()),
                Some(_) => {
                    guard = self
                        .changed
                        .wait(guard)
                        .unwrap_or_else(|error| error.into_inner());
                }
                None => return None,
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostApplyBatchRequest {
    pub profile_id: String,
    pub device_key: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HostApplyBatchPrepared {
    pub profile_id: String,
    pub outcome: HostApplyOutcome,
}

/// A fully preflighted batch, or the first blocker and the entries that were
/// deliberately not planned. A blocked batch is never eligible for execution.
#[derive(Clone, Debug, PartialEq)]
pub struct HostApplyBatchPlan {
    pub prepared: Vec<HostApplyBatchPrepared>,
    pub report: BootApplyReport,
}

/// Retry only inventory enumeration, before any capability read or apply can
/// invoke a setter. A nonempty snapshot must still pass normal target proof.
#[derive(Debug, PartialEq, Eq)]
pub enum BootInventoryFailure { Cancelled, Unavailable }

pub fn boot_inventory_with_retry(
    attempts: usize,
    mut inventory: impl FnMut() -> Value,
    mut sleep: impl FnMut(),
    cancelled: impl Fn() -> bool,
) -> Result<Vec<Value>, BootInventoryFailure> {
    for attempt in 0..attempts {
        if cancelled() { return Err(BootInventoryFailure::Cancelled); }
        if let Some(rows) = inventory().as_array().filter(|rows| !rows.is_empty()) {
            if cancelled() { return Err(BootInventoryFailure::Cancelled); }
            return Ok(rows.clone());
        }
        if attempt + 1 < attempts {
            sleep();
        }
    }
    if cancelled() { Err(BootInventoryFailure::Cancelled) } else { Err(BootInventoryFailure::Unavailable) }
}

#[derive(Debug, PartialEq, Eq)]
pub enum BootTargetReadinessFailure {
    Cancelled,
    Unavailable,
    Target { index: usize, failure: HostApplyFailure },
}

/// Resolve every active target from the same fresh inventory before entering
/// capability preflight. This stage calls no capability or apply functions.
/// Compare the inputs used by boot planning after target readiness. Settings are
/// compared in full because target resolution and planning consume more than the
/// boot flag; active entries include the complete selected profile documents.
pub fn boot_snapshot_unchanged(
    settings: &Value, profiles: &[Value], current_settings: &Value, current_profiles: &[Value],
) -> bool {
    settings == current_settings
        && crate::backend::profile_store::active_profile_entries(settings, profiles)
            == crate::backend::profile_store::active_profile_entries(current_settings, current_profiles)
}

pub fn boot_targets_with_retry(
    requests: &[HostApplyBatchRequest], settings: &Value, profiles: &[Value], attempts: usize,
    mut inventory: impl FnMut() -> Value, mut sleep: impl FnMut(), cancelled: impl Fn() -> bool,
) -> Result<Vec<Value>, BootTargetReadinessFailure> {
    let mut last = BootTargetReadinessFailure::Unavailable;
    for attempt in 0..attempts {
        if cancelled() { return Err(BootTargetReadinessFailure::Cancelled); }
        let snapshot = inventory();
        if cancelled() { return Err(BootTargetReadinessFailure::Cancelled); }
        if let Some(rows) = snapshot.as_array().filter(|rows| !rows.is_empty()) {
            let mut blocker = None;
            for (index, request) in requests.iter().enumerate() {
                let resolved = resolve_profile_in(profiles, &request.profile_id)
                    .and_then(|profile| resolve_host_target(rows, settings, &profile, request.device_key.as_deref()));
                if let Err(failure) = resolved {
                    blocker = Some(BootTargetReadinessFailure::Target { index, failure });
                    break;
                }
            }
            match blocker {
                None => return Ok(rows.clone()),
                Some(failure) => last = failure,
            }
        } else {
            last = BootTargetReadinessFailure::Unavailable;
        }
        if attempt + 1 < attempts { sleep(); }
    }
    if cancelled() { Err(BootTargetReadinessFailure::Cancelled) } else { Err(last) }
}

pub fn boot_target_failure_report(requests: &[HostApplyBatchRequest], index: usize, failure: &HostApplyFailure) -> BootApplyReport {
    let request = &requests[index];
    let reason = failure.reason();
    let mut report = BootApplyReport::new(BootApplyStatus::PreflightBlocked, false,
        format!("Native boot apply was blocked by profile '{}': {reason}", request.profile_id));
    report.blocker = Some(BootApplyBlocker { profile_id: request.profile_id.clone(), category: "delegate".into(), reason: reason.clone() });
    report.entries = requests.iter().enumerate().map(|(i, entry)| BootApplyEntryReport {
        profile_id: entry.profile_id.clone(),
        status: if i == index { BootApplyEntryStatus::Blocked } else { BootApplyEntryStatus::NotAttempted },
        category: (i == index).then(|| "delegate".into()),
        reason: (i == index).then(|| reason.clone()),
        target_key: None, refused_controls: None,
    }).collect();
    report
}

pub fn plan_host_apply_batch(
    requests: &[HostApplyBatchRequest],
    mut plan: impl FnMut(&HostApplyBatchRequest) -> HostApplyOutcome,
) -> HostApplyBatchPlan {
    if requests.is_empty() {
        return HostApplyBatchPlan {
            prepared: Vec::new(),
            report: BootApplyReport::new(
                BootApplyStatus::NoActiveEntries,
                true,
                "No active profiles are configured for boot apply",
            ),
        };
    }

    let mut prepared = Vec::with_capacity(requests.len());
    let mut report = BootApplyReport::new(
        BootApplyStatus::Applying,
        false,
        "Native boot apply preflight is in progress",
    );
    for (index, request) in requests.iter().enumerate() {
        let outcome = plan(request);
        if let HostApplyOutcome::Planned(ref plan) = outcome {
            report.entries.push(BootApplyEntryReport {
                profile_id: request.profile_id.clone(),
                status: BootApplyEntryStatus::Planned,
                category: Some(outcome.category().into()),
                reason: None,
                target_key: Some(plan.target.device_key.clone()),
                refused_controls: plan
                    .refused_per_control
                    .as_object()
                    .map(|refusals| refusals.keys().cloned().collect::<Vec<_>>())
                    .filter(|controls| !controls.is_empty()),
            });
            prepared.push(HostApplyBatchPrepared {
                profile_id: request.profile_id.clone(),
                outcome,
            });
            continue;
        }

        let category = outcome.category().to_owned();
        let reason = outcome
            .reason()
            .unwrap_or("profile could not be preflighted")
            .to_owned();
        report.entries.push(BootApplyEntryReport {
            profile_id: request.profile_id.clone(),
            status: BootApplyEntryStatus::Blocked,
            category: Some(category.clone()),
            reason: Some(reason.clone()),
            target_key: None,
            refused_controls: None,
        });
        report.blocker = Some(BootApplyBlocker {
            profile_id: request.profile_id.clone(),
            category,
            reason: reason.clone(),
        });
        for later in requests.iter().skip(index + 1) {
            report.entries.push(BootApplyEntryReport {
                profile_id: later.profile_id.clone(),
                status: BootApplyEntryStatus::NotAttempted,
                category: None,
                reason: None,
                target_key: None,
                refused_controls: None,
            });
        }
        report.status = BootApplyStatus::PreflightBlocked;
        report.detail = format!(
            "Native boot apply was blocked by profile '{}': {reason}",
            request.profile_id
        );
        return HostApplyBatchPlan { prepared, report };
    }

    report.detail = format!(
        "Preflight passed for {} active profile(s); native apply is starting",
        requests.len()
    );
    HostApplyBatchPlan { prepared, report }
}

/// Execute only a completely planned batch, preserving the shared per-profile
/// execution route and order. The callbacks let the host keep its existing
/// post-apply notifications while tests can inject a no-hardware executor.
pub fn execute_host_apply_batch(
    batch: &HostApplyBatchPlan,
    mut execute: impl FnMut(usize, &HostApplyBatchPrepared) -> HostApplyOutcome,
    mut after: impl FnMut(usize, &HostApplyBatchPrepared, &HostApplyOutcome),
) -> bool {
    if batch.report.status != BootApplyStatus::Applying
        || batch.prepared.len() != batch.report.entries.len()
    {
        return false;
    }
    for (index, entry) in batch.prepared.iter().enumerate() {
        let outcome = execute(index, entry);
        after(index, entry, &outcome);
    }
    true
}

/// The host inputs that come from the caller (slice 2) rather than a renderer.
pub struct HostApplyInputs<'a> {
    /// Persisted app settings (`waiverAccepted`, device selection).
    pub app_settings: &'a Value,
    /// Capabilities for the resolved device.
    pub caps: &'a Value,
    /// Bundled 2023 runtime capability (`legacy_igcl::capability`).
    pub extended_capable: bool,
    /// Whether Sysman power limits are available.
    pub sysman_power_limits: bool,
}

/// One boot/tray apply request.
pub struct HostApplyRequest<'a> {
    pub profile_id: &'a str,
    pub host: HostApplyHost,
    /// Per-apply device key from the boot/tray entry (`entry.deviceKey`, which
    /// can be the `activeProfileIds` map key when the profile has no own key).
    /// This is the middle precedence source; `None` or `""` means "not
    /// supplied" and falls through to `app_settings.deviceKey`.
    pub device_key: Option<&'a str>,
    pub app_settings: &'a Value,
    /// Native device inventory (`list-devices` / `list_devices_merged`).
    pub inventory: &'a [Value],
    /// Capabilities, or `None` when they could not be read.
    pub caps: Option<&'a Value>,
    pub extended_capable: bool,
    pub sysman_power_limits: bool,
}

/// Resolve one profile through the single profile store reader.
pub fn resolve_profile(store: &ProfileStore, profile_id: &str) -> Result<Value, HostApplyFailure> {
    let profiles = store
        .load_profiles()
        .map_err(|message| HostApplyFailure::ProfileStore { message })?;
    resolve_profile_in(&profiles, profile_id)
}

/// Resolve one profile from an already-read profile list. The host entry reads
/// the same `load-profiles` document the renderer asks for, so it never opens a
/// second profiles reader.
pub fn resolve_profile_in(
    profiles: &[Value],
    profile_id: &str,
) -> Result<Value, HostApplyFailure> {
    let profile = profile_by_id(profiles, profile_id)
        .ok_or_else(|| HostApplyFailure::ProfileNotFound { profile_id: profile_id.to_owned() })?;
    if !profile.get("settings").is_some_and(Value::is_object) {
        return Err(HostApplyFailure::ProfileInvalid {
            message: format!("profile '{profile_id}' has no settings object"),
        });
    }
    Ok(profile.clone())
}

/// Resolve the persisted selection against the native inventory.
///
/// This is a host-origin resolution, not renderer proof: the renderer asserts
/// a row it cached earlier, while the host derives the target from the current
/// inventory and pins it by durable key.
///
/// Precedence is Electron's three-source rule
/// (`src/main/apply-on-boot.js:357-364`):
/// `profile.deviceKey ?? request_key ?? app_settings.deviceKey`. The middle
/// source is the boot/tray entry's key (the `activeProfileIds` map key when
/// the profile has no own key: `src/main/tray-apply.js:74-84`,
/// `src/main/boot-apply-mode.js:64`); without it a legacy profile bound to
/// GPU A resolves to the global selection's GPU B. An absent or empty request
/// key behaves exactly like an absent profile key.
///
/// A missing, ambiguous or non-writable row is a hard stale-target failure —
/// never an ordinal fallback, because an ordinal is not stable across
/// re-enumeration. The numeric ordinal always comes from the matched row,
/// never from settings.
pub fn resolve_host_target(
    inventory: &[Value],
    app_settings: &Value,
    profile: &Value,
    request_key: Option<&str>,
) -> Result<HostTarget, HostApplyFailure> {
    if inventory.is_empty() {
        return Err(HostApplyFailure::NoDevices);
    }
    let key = profile
        .get("deviceKey")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .or_else(|| request_key.filter(|key| !key.is_empty()))
        .or_else(|| {
            app_settings
                .get("deviceKey")
                .and_then(Value::as_str)
                .filter(|key| !key.is_empty())
        })
        .ok_or(HostApplyFailure::NoPersistedDevice)?;

    let matches: Vec<&Value> = inventory
        .iter()
        .filter(|row| row_matches_key(row, key))
        .collect();
    let row = match matches.len() {
        0 => return Err(HostApplyFailure::DeviceNotEnumerated { device_key: key.into() }),
        1 => matches[0],
        _ => return Err(HostApplyFailure::DeviceAmbiguous { device_key: key.into() }),
    };
    if !writable_row(row) {
        // `list_devices_merged` adds a PNP alias to an IGCL row only when a
        // complete SetupAPI snapshot proves a unique PCI/BDF match. If that
        // proof is unavailable, a PNP key may match only the read-only OS row
        // and is refused here. Compatibility profile-load paths may delegate to
        // Electron, which bridges PNP identity through a live location snapshot
        // (`src/main/apply-on-boot.js:262-286`); native boot is fail-closed and
        // reports this as a blocked preflight.
        return Err(HostApplyFailure::DeviceNotWritable { device_key: key.into() });
    }
    let identity = identity_from_row(row)
        .map_err(|message| HostApplyFailure::DeviceIdentity { message })?;
    if identity.vendor != 0x8086 {
        return Err(HostApplyFailure::DeviceIdentity {
            message: "the persisted device is not an Intel adapter".into(),
        });
    }
    let device_id = row
        .get("id")
        .and_then(Value::as_u64)
        .ok_or_else(|| HostApplyFailure::DeviceIdentity {
            message: "the persisted device has no inventory ordinal".into(),
        })?;
    Ok(HostTarget {
        device_id,
        device_key: identity.device_key.clone(),
        physical_target: physical_target(&identity, row),
    })
}

/// Turn one resolved profile into the proven `apply-settings` payload, after
/// the same config gates and the same shared planner a renderer apply runs.
pub fn plan_host_profile_apply(
    profile: &Value,
    target: &HostTarget,
    inputs: &HostApplyInputs<'_>,
) -> HostApplyOutcome {
    plan_host_profile_apply_with(
        |device_key, settings, caps| {
            ProfileTempCeilings::plan_session_profile_apply(device_key, settings, caps)
        },
        profile,
        target,
        inputs,
    )
}

fn a380_profile_power_route(
    settings: &Value,
    target: &HostTarget,
    app_settings: &Value,
    caps: &Value,
) -> Result<Option<super::apply_gates::A380PowerRoute>, super::apply_gates::A380PowerRefusal> {
    use super::apply_gates::{A380PowerRefusal, A380PowerRefusalKind};
    let Some(value) = settings.get("powerLimitW").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let target_pci = target.physical_target.get("pciDeviceId").and_then(Value::as_str);
    let caps_pci = caps.get("pciDeviceId").and_then(Value::as_str);
    let target_is_a380 = super::device_limits::is_a380_pci(target_pci);
    let caps_is_a380 = super::device_limits::is_a380_pci(caps_pci);
    if !target_is_a380 && !caps_is_a380 { return Ok(None); }
    let identity = || A380PowerRefusal::new(A380PowerRefusalKind::Identity,
        "The A380 profile target does not match the fresh capability identity; no settings were written");
    if !target_is_a380 || !caps_is_a380
        || target.device_key != target.physical_target.get("deviceKey").and_then(Value::as_str).unwrap_or("")
        || caps.get("deviceKey").and_then(Value::as_str) != Some(target.device_key.as_str())
    {
        return Err(identity());
    }
    let physical = identity_from_row(&target.physical_target).map_err(|error| {
        A380PowerRefusal::new(A380PowerRefusalKind::Identity,
            format!("The A380 profile target is invalid: {error}; no settings were written"))
    })?;
    if physical.vendor != 0x8086 || physical.device != 0x56a5 {
        return Err(identity());
    }
    let Some(range) = caps.get("driverRanges").and_then(|ranges| ranges.get("powerLimitW")) else {
        return Err(A380PowerRefusal::new(A380PowerRefusalKind::Witness,
            "A380 profile requires a raw same-device DriverStore power witness; no settings were written"));
    };
    let Some(requested) = value.as_f64().filter(|value| value.is_finite()) else {
        return Err(A380PowerRefusal::new(A380PowerRefusalKind::Ceiling,
            "A380 profile power limit is not finite; no settings were written"));
    };
    let stored_mode = app_settings.get("ocModes").and_then(|modes| modes.get(&target.device_key))
        .and_then(Value::as_str).or_else(|| app_settings.get("ocMode").and_then(Value::as_str))
        .unwrap_or(super::apply_gates::OC_MODE_STOCK);
    let waiver = app_settings.get("waiverAccepted").and_then(Value::as_bool) == Some(true)
        && caps.get("waiverAccepted").and_then(Value::as_bool) == Some(true);
    // This plan proves the target row's unique inventory identity, not the V1
    // legacy handle's: that is re-enumerated and proved at the setter boundary.
    super::apply_gates::a380_power_exception_route(
        target_pci, stored_mode, waiver, None, Some(range), requested,
    ).map(Some)
}

fn a380_profile_power_refusal(
    refusal: super::apply_gates::A380PowerRefusal,
    kind: HostRefusalKind,
) -> HostApplyOutcome {
    let per_control = json!({"powerLimitW":{
        "ok": false, "errorCode": refusal.error_code(), "message": refusal.message,
    }});
    refused(refusal.message, per_control, kind)
}

pub(crate) fn plan_host_profile_apply_with(
    planner: impl FnOnce(&str, &Value, &Value) -> Result<ProfileApplyPlan, String>,
    profile: &Value,
    target: &HostTarget,
    inputs: &HostApplyInputs<'_>,
) -> HostApplyOutcome {
    let settings = match profile.get("settings").filter(|settings| settings.is_object()) {
        Some(settings) => settings,
        None => return HostApplyOutcome::delegate("profile settings are unavailable"),
    };
    let caps = inputs.caps;
    let ranges = caps.get("ranges");
    let limits = LimitsKey {
        pci_device_id: caps.get("pciDeviceId").and_then(Value::as_str),
        aib_vendor: caps.get("aibVendor").and_then(Value::as_str),
    };

    let a380_route = match a380_profile_power_route(settings, target, inputs.app_settings, caps) {
        Ok(route) => route,
        Err(refusal) => {
            let kind = match refusal.kind {
                super::apply_gates::A380PowerRefusalKind::Waiver => HostRefusalKind::Waiver,
                super::apply_gates::A380PowerRefusalKind::Identity => HostRefusalKind::Identity,
                _ => HostRefusalKind::Ceiling,
            };
            return a380_profile_power_refusal(refusal, kind);
        }
    };
    let a380_v1_exception = matches!(a380_route,
        Some(super::apply_gates::A380PowerRoute::LegacyV1 { .. }));

    // Electron skips both waiver gates on OC-locked devices; the driver's
    // per-control `unsupported` answers are the honest floor there.
    //
    // Known, deliberate ordering divergence: Electron probes the refusal-cache
    // latch immediately after profile lookup, before device/caps/waiver/ceiling
    // (`src/main/apply-on-boot.js:342-356`), so a poisoned cache wins over a
    // missing waiver or an above-ceiling value. Native has no
    // device-independent probe of the session latch — `profile_apply_preflight`
    // only exposes device-keyed `snapshot_for_device` / the planner — and
    // adding one would widen that module's crate surface. So the cache gate
    // stays in the planner and runs after these gates: the refusal envelope is
    // identical, but the reported reason/flags differ when the cache is
    // poisoned *and* the waiver is unaccepted or the profile is above ceiling.
    // `refusal_cache_probe_runs_after_the_waiver_and_ceiling_gates` pins this
    // order so it stays a choice, not an accident.
    if caps.get("overclockingSupported") != Some(&Value::Bool(false)) {
        if inputs.app_settings.get("waiverAccepted") != Some(&Value::Bool(true)) {
            return refused("Waiver not accepted", json!({}), HostRefusalKind::Waiver);
        }
        if caps.get("waiverAccepted") != Some(&Value::Bool(true)) {
            return refused("waiver not accepted on the device", json!({}), HostRefusalKind::Waiver);
        }
    }

    // A profile always gates as advanced: the saved values are applied as
    // saved against the driver's true limits. The ceiling refusal stays.
    if let Some(refusal) = oc_mode_refusal(OC_MODE_ADVANCED, settings, ranges, Some(limits)) {
        return refused(
            refusal.message,
            refusal_per_control(&refusal),
            HostRefusalKind::Ceiling,
        );
    }

    let sysman_primary = is_sysman_primary_power_request(settings, ranges, inputs.sysman_power_limits);
    let (_, legacy) = match split_profile_by_driver_witness(settings, caps.get("driverRanges"), sysman_primary) {
        Ok(split) => split,
        Err(error) => return HostApplyOutcome::delegate(error),
    };
    let targets: Vec<&str> = ["powerLimitW", "tempLimitC"].into_iter()
        .filter(|key| legacy.get(*key).is_some()).collect();
    let mut routed_profile_settings = settings.clone();
    let mut planned_refusals = serde_json::Map::new();
    let mut unavailable = if caps.get("extendedControls").is_some_and(Value::is_object) {
        unsupported_legacy_targets(&targets, caps)
    } else if inputs.extended_capable { Vec::new() } else { targets };
    if a380_v1_exception && !unavailable.is_empty() {
        // The approved A380 exception has no compatibility fallback. Keep its
        // refusal in the plan so a compatible sibling can still execute once;
        // an all-refused plan below terminates before the executor.
        let mut remaining = Vec::new();
        for control in unavailable.drain(..) {
            if control == "powerLimitW" {
                if let Some(settings) = routed_profile_settings.as_object_mut() { settings.remove(control); }
                planned_refusals.insert(control.to_owned(), json!({
                    "ok": false, "errorCode": "unsupported",
                    "message": "The A380 V1 power exception is unavailable on this driver; the profile power limit was not applied.",
                }));
            } else { remaining.push(control); }
        }
        unavailable = remaining;
    }
    if !unavailable.is_empty() {
        // Electron refuses only when every requested control is refused;
        // a mixed profile keeps its partial-apply behavior in the broker.
        let all_refused = routed_profile_settings.as_object().is_some_and(|settings| {
            !settings.is_empty()
                && settings.keys().all(|key| unavailable.contains(&key.as_str()))
        });
        if !all_refused {
            return HostApplyOutcome::delegate(
                "extended power/temperature controls require the compatibility broker",
            );
        }
        return refused(
            EXTENDED_UNAVAILABLE_MSG,
            extended_unavailable_per_control(&unavailable),
            HostRefusalKind::ExtendedUnavailable,
        );
    }
    if routed_profile_settings.as_object().is_some_and(|settings| settings.is_empty())
        && !planned_refusals.is_empty() {
        let per_control = Value::Object(planned_refusals);
        let reason = per_control.as_object().and_then(|map| map.values().find_map(|value|
            value.get("message").and_then(Value::as_str))).unwrap_or(EXTENDED_UNAVAILABLE_MSG).to_owned();
        return refused(reason, per_control, HostRefusalKind::ExtendedUnavailable);
    }

    // An OC-locked device cannot apply natively; the broker owns the exact
    // per-control `unsupported` envelope.
    if caps.get("overclockingSupported") == Some(&Value::Bool(false)) {
        return HostApplyOutcome::delegate("overclocking is not supported on this GPU");
    }

    // The shared process refusal cache owns learned temperature ceilings and
    // refusal-cache authority for every profile apply.
    let plan = match planner(&target.device_key, &routed_profile_settings, caps) {
        Ok(plan) => plan,
        Err(_) => return HostApplyOutcome::delegate("temperature refusal cache is unavailable"),
    };
    let mut refused_per_control = Value::Object(planned_refusals);
    if let (Some(merged), Some(planned)) = (refused_per_control.as_object_mut(), plan.refused_per_control.as_object()) {
        for (key, value) in planned { merged.insert(key.clone(), value.clone()); }
    }
    let refused_count = refused_per_control.as_object().map(|map| map.len()).unwrap_or(0);
    let routed_count = plan.routed_settings.as_object().map(|map| map.len()).unwrap_or(0);
    if refused_count > 0 && routed_count == 0 {
        let cache_unavailable = refused_per_control.as_object().is_some_and(|map| {
            map.values().any(|entry| {
                entry.get("errorCode").and_then(Value::as_str) == Some("refusal-cache-unavailable")
            })
        });
        let reason = refused_per_control
            .as_object()
            .and_then(|map| map.values().find_map(|entry| entry.get("message").and_then(Value::as_str)))
            .unwrap_or("temperature capability ceiling refused")
            .to_owned();
        return refused(
            reason,
            refused_per_control,
            if cache_unavailable {
                HostRefusalKind::RefusalCacheUnavailable
            } else if a380_v1_exception {
                HostRefusalKind::ExtendedUnavailable
            } else {
                HostRefusalKind::CapabilityCeiling
            },
        );
    }

    let args = json!([
        target.device_id,
        plan.routed_settings,
        {
            "profileApply": true,
            "expectedTarget": {
                "deviceKey": target.device_key,
                "physicalTarget": target.physical_target,
            },
        },
    ]);
    let payload = match wire::encode_json(&args) {
        Ok(payload) => payload,
        Err(_) => return HostApplyOutcome::delegate("profile settings are not JSON-safe"),
    };
    // Prove the payload is claimable by the same parser the native seam uses;
    // VF profiles, unknown controls and empty profiles keep the broker route.
    match services::native_profile_apply_request(&payload) {
        Ok(Some(_)) => HostApplyOutcome::Planned(HostApplyPlan {
            payload,
            target: target.clone(),
            routed_settings: plan.routed_settings,
            refused_per_control,
        }),
        Ok(None) => HostApplyOutcome::delegate("the profile payload is not a proven native apply"),
        Err(error) => HostApplyOutcome::delegate(error),
    }
}

/// Full host entry point: host eligibility, profile resolution, target
/// resolution and planning. Any failure delegates to the compatibility broker.
pub fn prepare_host_profile_apply(
    store: &ProfileStore,
    request: &HostApplyRequest<'_>,
) -> HostApplyOutcome {
    if let Some(reason) = host_delegate_reason(request.host) {
        return HostApplyOutcome::delegate(reason);
    }
    let profile = match resolve_profile(store, request.profile_id) {
        Ok(profile) => profile,
        Err(failure) => return HostApplyOutcome::delegate(failure.reason()),
    };
    let target = match resolve_host_target(
        request.inventory,
        request.app_settings,
        &profile,
        request.device_key,
    ) {
        Ok(target) => target,
        Err(failure) => return HostApplyOutcome::delegate(failure.reason()),
    };
    let Some(caps) = request.caps else {
        return HostApplyOutcome::delegate("GPU capabilities are unavailable");
    };
    plan_host_profile_apply(
        &profile,
        &target,
        &HostApplyInputs {
            app_settings: request.app_settings,
            caps,
            extended_capable: request.extended_capable,
            sysman_power_limits: request.sysman_power_limits,
        },
    )
}

/// Why this host can never apply natively. `None` is the only host allowed to
/// reach a setter. Mock and unelevated runs delegate before any read.
pub fn host_delegate_reason(host: HostApplyHost) -> Option<&'static str> {
    match host {
        HostApplyHost::ElevatedNative => None,
        HostApplyHost::Mock => {
            Some("mock runs delegate GPU applies to the compatibility broker")
        }
        HostApplyHost::Unelevated => {
            Some("unelevated hosts delegate GPU applies to the compatibility broker")
        }
    }
}

/// The two capability inputs that are not part of a device snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostCapabilities {
    /// The bundled 2023 runtime can write extended power/temperature
    /// (`legacy_igcl::capability`).
    pub extended: bool,
    /// Sysman power writes are available on this host.
    pub sysman_power_limits: bool,
}

/// Host-owned reads the executor needs. Every one is a closure so the complete
/// entry point runs from fakes in tests and never reads a real device there.
/// `caps` receives the already-resolved target, so the capability read happens
/// once, for the GPU the profile actually targets.
pub struct HostApplyReads<'a> {
    /// Persisted app settings (`load-settings`).
    pub settings: &'a dyn Fn() -> Result<Value, String>,
    /// The profile list (`load-profiles`).
    pub profiles: &'a dyn Fn() -> Result<Vec<Value>, String>,
    /// Native device inventory (`list-devices` / `list_devices_merged`).
    pub inventory: &'a dyn Fn() -> Vec<Value>,
    /// Device capabilities (`get-capabilities`), or `None` when unreadable.
    pub caps: &'a dyn Fn(&HostTarget) -> Option<Value>,
    pub capabilities: HostCapabilities,
}

/// One execution on the host's shared apply route.
#[derive(Clone, Debug, PartialEq)]
pub enum HostApplyExecution {
    /// The native route answered with its decoded `apply-settings` envelope
    /// (`{"result": {...}, "state": ...}` plus any envelope flags).
    Replied(Value),
    /// The native route declined before any setter. Nothing was written, so the
    /// caller may still hand the profile to the compatibility broker.
    Declined,
}

/// Plan one host apply without executing it. Shared by `apply_host_profile`
/// and the tray coordinator, which must know whether EVERY active profile can
/// be owned natively before any setter runs; otherwise one delegated GPU would
/// be applied twice (once natively, once by the broker relay).
pub fn plan_host_profile(
    host: HostApplyHost,
    profile_id: &str,
    device_key: Option<&str>,
    reads: &HostApplyReads<'_>,
) -> HostApplyOutcome {
    if let Some(reason) = host_delegate_reason(host) {
        return HostApplyOutcome::delegate(reason);
    }
    let settings = match (reads.settings)() {
        Ok(settings) => settings,
        Err(error) => {
            return HostApplyOutcome::delegate(format!("app settings are unavailable: {error}"))
        }
    };
    let profiles = match (reads.profiles)() {
        Ok(profiles) => profiles,
        Err(error) => {
            return HostApplyOutcome::delegate(format!("profile store unavailable: {error}"))
        }
    };
    let profile = match resolve_profile_in(&profiles, profile_id) {
        Ok(profile) => profile,
        Err(failure) => return HostApplyOutcome::delegate(failure.reason()),
    };
    let inventory = (reads.inventory)();
    let target = match resolve_host_target(&inventory, &settings, &profile, device_key) {
        Ok(target) => target,
        Err(failure) => return HostApplyOutcome::delegate(failure.reason()),
    };
    let Some(caps) = (reads.caps)(&target) else {
        return HostApplyOutcome::delegate("GPU capabilities are unavailable");
    };
    plan_host_profile_apply(
        &profile,
        &target,
        &HostApplyInputs {
            app_settings: &settings,
            caps: &caps,
            extended_capable: reads.capabilities.extended,
            sysman_power_limits: reads.capabilities.sysman_power_limits,
        },
    )
}

/// Full host entry point for a boot/tray apply: eligibility, reads, planning
/// and one execution. `execute` receives the plan only when it is `Planned`, so
/// a `Delegate` or `Refused` outcome performs zero executions.
pub fn apply_host_profile(
    host: HostApplyHost,
    profile_id: &str,
    device_key: Option<&str>,
    reads: &HostApplyReads<'_>,
    execute: impl FnOnce(&HostApplyPlan) -> Result<HostApplyExecution, String>,
) -> HostApplyOutcome {
    let planned = plan_host_profile(host, profile_id, device_key, reads);
    execute_host_profile_apply(planned, execute)
}

/// Execute a prepared outcome at most once. `Planned` is handed to `execute`;
/// every other outcome is returned untouched, so a refusal or a delegate never
/// reaches a setter. An execution error fails closed as
/// `Refused { kind: ExecutionFailed }` and never becomes `Delegate`, because a
/// setter may already have run.
pub fn execute_host_profile_apply(
    outcome: HostApplyOutcome,
    execute: impl FnOnce(&HostApplyPlan) -> Result<HostApplyExecution, String>,
) -> HostApplyOutcome {
    let HostApplyOutcome::Planned(plan) = outcome else {
        return outcome;
    };
    match execute(&plan) {
        Ok(HostApplyExecution::Replied(reply)) => outcome_from_reply(reply),
        Ok(HostApplyExecution::Declined) => HostApplyOutcome::delegate(
            "the native profile apply declined before any setter",
        ),
        Err(error) => execution_failed(format!(
            "profile apply failed and may have changed the GPU: {error}"
        )),
    }
}

/// Map one decoded `apply-settings` envelope into the shared outcome
/// vocabulary. Only an explicit `result.ok: true` is `Applied`.
fn outcome_from_reply(reply: Value) -> HostApplyOutcome {
    let Some(result) = reply.get("result").filter(|result| result.is_object()).cloned() else {
        return execution_failed(
            "the native profile apply reply omitted its per-control result",
        );
    };
    let state = reply.get("state").cloned().unwrap_or(Value::Null);
    if result.get("ok").and_then(Value::as_bool) == Some(true) {
        return HostApplyOutcome::Applied { result, state };
    }
    let per_control = result
        .get("perControl")
        .filter(|per_control| per_control.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let reason = per_control
        .as_object()
        .and_then(|map| {
            map.values()
                .find_map(|entry| entry.get("message").and_then(Value::as_str))
        })
        .unwrap_or("the GPU driver refused the profile")
        .to_owned();
    HostApplyOutcome::Refused { reason, per_control, kind: HostRefusalKind::Driver }
}

fn execution_failed(reason: impl Into<String>) -> HostApplyOutcome {
    HostApplyOutcome::Refused {
        reason: reason.into(),
        per_control: json!({}),
        kind: HostRefusalKind::ExecutionFailed,
    }
}

fn refused(reason: impl Into<String>, per_control: Value, kind: HostRefusalKind) -> HostApplyOutcome {
    HostApplyOutcome::Refused { reason: reason.into(), per_control, kind }
}

fn row_matches_key(row: &Value, key: &str) -> bool {
    stable_key(row) == key
        || row
            .get("deviceKeys")
            .and_then(Value::as_array)
            .is_some_and(|keys| keys.iter().any(|candidate| candidate.as_str() == Some(key)))
}

fn stable_key(row: &Value) -> String {
    row.get("deviceKey")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| gpu_devices::device_key(row))
}

fn writable_row(row: &Value) -> bool {
    row.get("synthetic").and_then(Value::as_bool) != Some(true)
        && row.get("backendKind").and_then(Value::as_str) != Some("os")
        && row.get("identityAmbiguous").and_then(Value::as_bool) != Some(true)
}

fn physical_target(identity: &ApplyIdentity, row: &Value) -> Value {
    let mut target = json!({
        "deviceKey": identity.device_key,
        "pciVendorId": format!("0x{:08x}", identity.vendor),
        "pciDeviceId": format!("0x{:08x}", identity.device),
        "bdf": {
            "bus": identity.bus,
            "device": identity.slot,
            "function": identity.function,
        },
    });
    if let Some(luid) = row.get("luid").and_then(Value::as_str).filter(|luid| !luid.is_empty()) {
        target["luid"] = json!(luid);
    }
    target
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::store_file::SchemaStore;
    use std::{fs, path::PathBuf, sync::Arc};

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("arc-host-apply-test-{:032x}", rand::random::<u128>()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn store(&self) -> ProfileStore {
            ProfileStore::new(Arc::new(SchemaStore::new(self.0.clone()).unwrap()))
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn key(bus: u64) -> String {
        format!("pci:0x00008086:0x0000e20b@{bus}:0.0")
    }

    fn row(bus: u64, id: u64) -> Value {
        json!({
            "id": id,
            "deviceKey": key(bus),
            "pciVendorId": "0x00008086",
            "pciDeviceId": "0x0000e20b",
            "bdf": {"bus": bus, "device": 0, "function": 0},
            "luid": format!("0x0000000{bus}:0x00000002"),
            "integrated": false,
        })
    }

    fn capabilities(overclocking: bool, waiver: bool, learned_temp: Option<f64>) -> Value {
        json!({
            "pciDeviceId": "0x0000e20b",
            "aibVendor": "Intel",
            "overclockingSupported": overclocking,
            "waiverAccepted": waiver,
            "driverRanges": {
                "powerLimitW": {"units": "W", "min": 60.0, "max": 250.0, "step": 1.0},
                "tempLimitC": {"units": "C", "min": 50.0, "max": 90.0, "step": 1.0}
            },
            "ranges": {
                "powerLimitW": {"units": "W", "min": 60.0, "max": 250.0, "step": 1.0},
                "tempLimitC": {"units": "C", "min": 50.0, "max": 90.0, "step": 1.0},
                "gpuFreqOffsetMhz": {"units": "MHz", "min": -100.0, "max": 100.0, "step": 1.0},
                "gpuVoltOffsetV": {"units": "V", "min": -0.2, "max": 0.0, "step": 0.001},
            },
            "learnedCeilings": learned_temp.map(|value| json!({"tempLimitC": value})),
        })
    }

    fn target() -> HostTarget {
        resolve_host_target(
            &[row(4, 0), row(3, 1)],
            &json!({"deviceKey": key(3)}),
            &json!({"settings": {}}),
            None,
        )
        .unwrap()
    }

    #[test]
    fn profile_resolution_reports_missing_and_malformed_documents() {
        let temp = Temp::new();
        let store = temp.store();
        store
            .save_profile(&json!({"id": "p1", "deviceKey": key(3), "settings": {"powerLimitW": 200}}))
            .unwrap();

        let profile = resolve_profile(&store, "p1").unwrap();
        assert_eq!(profile["settings"]["powerLimitW"], json!(200));

        let missing = resolve_profile(&store, "missing").unwrap_err();
        assert_eq!(missing.reason(), "profile 'missing' not found");
        assert!(matches!(missing, HostApplyFailure::ProfileNotFound { .. }));

        store.save_profile(&json!({"id": "bad", "settings": "nope"})).unwrap();
        let invalid = resolve_profile(&store, "bad").unwrap_err();
        assert!(matches!(invalid, HostApplyFailure::ProfileInvalid { .. }));

        fs::write(temp.0.join("profiles.json"), b"corrupt").unwrap();
        let broken = resolve_profile(&store, "p1").unwrap_err();
        assert!(matches!(broken, HostApplyFailure::ProfileStore { .. }));
    }

    #[test]
    fn profile_resolution_uses_the_last_duplicate_id() {
        let profiles = vec![
            json!({"id":"same","deviceKey":"gpu-a","settings":null}),
            json!({"id":"same","deviceKey":"gpu-b","settings":{"powerLimitW":220}}),
        ];
        let resolved = resolve_profile_in(&profiles, "same").unwrap();
        assert_eq!(resolved["deviceKey"], "gpu-b");
        assert_eq!(resolved["settings"]["powerLimitW"], 220);
    }

    #[test]
    fn host_target_resolution_pins_the_persisted_key_without_ordinal_fallback() {
        let inventory = vec![row(4, 0), row(3, 1)];
        // The profile's per-GPU key wins over the persisted selection.
        let target = resolve_host_target(
            &inventory,
            &json!({"deviceId": 1, "deviceKey": key(3)}),
            &json!({"deviceKey": key(4), "settings": {}}),
            None,
        )
        .unwrap();
        assert_eq!(target.device_id, 0);
        assert_eq!(target.device_key, key(4));
        assert_eq!(target.physical_target["deviceKey"], json!(key(4)));
        assert_eq!(target.physical_target["bdf"], json!({"bus": 4, "device": 0, "function": 0}));
        assert_eq!(target.physical_target["luid"], json!("0x00000004:0x00000002"));

        let stale = resolve_host_target(
            &inventory,
            &json!({"deviceId": 1, "deviceKey": key(7)}),
            &json!({"settings": {}}),
            None,
        )
        .unwrap_err();
        assert_eq!(
            stale.reason(),
            "GPU target key is not present in the current native inventory"
        );
        assert!(matches!(stale, HostApplyFailure::DeviceNotEnumerated { .. }));

        let ambiguous = vec![row(3, 0), row(3, 1)];
        let ambiguous = resolve_host_target(
            &ambiguous,
            &json!({"deviceKey": key(3)}),
            &json!({}),
            None,
        ).unwrap_err();
        assert_eq!(
            ambiguous.reason(),
            "GPU target key matches multiple native inventory rows"
        );
        assert!(matches!(ambiguous, HostApplyFailure::DeviceAmbiguous { .. }));

        let mut os = row(3, 0);
        os["synthetic"] = json!(true);
        os["backendKind"] = json!("os");
        let not_writable = resolve_host_target(
            &[os],
            &json!({"deviceKey": key(3)}),
            &json!({}),
            None,
        ).unwrap_err();
        assert_eq!(
            not_writable.reason(),
            "GPU target matches a read-only or identity-ambiguous inventory row"
        );
        assert!(matches!(not_writable, HostApplyFailure::DeviceNotWritable { .. }));

        assert!(matches!(
            resolve_host_target(&inventory, &json!({}), &json!({}), None).unwrap_err(),
            HostApplyFailure::NoPersistedDevice
        ));
    }

    #[test]
    fn request_device_key_selects_the_active_profile_gpu_before_the_global_selection() {
        // B1 regression: boot/tray apply one profile per physical GPU and pass
        // the `activeProfileIds` map key when the profile has no own key
        // (apply-on-boot.js:357-364). The global selection points at GPU B, so
        // dropping the middle source applies this profile to the wrong GPU.
        let inventory = vec![row(4, 0), row(3, 1)];
        let app_settings = json!({"deviceKey": key(3)});
        let target = resolve_host_target(
            &inventory,
            &app_settings,
            &json!({"id": "p", "settings": {"powerLimitW": 200}}),
            Some(&key(4)),
        )
        .unwrap();
        assert_eq!(target.device_id, 0, "ordinal comes from the matched row");
        assert_eq!(target.device_key, key(4));
        assert_eq!(target.physical_target["bdf"], json!({"bus": 4, "device": 0, "function": 0}));

        // The profile's own key still outranks the request key.
        let bound = resolve_host_target(
            &inventory,
            &app_settings,
            &json!({"deviceKey": key(3), "settings": {}}),
            Some(&key(4)),
        )
        .unwrap();
        assert_eq!(bound.device_key, key(3));
        assert_eq!(bound.device_id, 1);

        // No request key: the old two-source path is unchanged.
        let legacy = resolve_host_target(
            &inventory,
            &app_settings,
            &json!({"settings": {}}),
            None,
        )
        .unwrap();
        assert_eq!(legacy.device_key, key(3));
        assert_eq!(legacy.device_id, 1);

        // A request key that no row matches is a stale target, never a
        // fallback to the global selection.
        let stale = resolve_host_target(
            &inventory,
            &app_settings,
            &json!({"settings": {}}),
            Some(&key(7)),
        )
        .unwrap_err();
        assert!(matches!(stale, HostApplyFailure::DeviceNotEnumerated { .. }));
    }

    #[test]
    fn an_empty_request_device_key_falls_through_to_the_global_selection() {
        let inventory = vec![row(4, 0), row(3, 1)];
        let app_settings = json!({"deviceKey": key(3)});
        let profile = json!({"settings": {"powerLimitW": 200}});
        let target = resolve_host_target(&inventory, &app_settings, &profile, Some("")).unwrap();
        assert_eq!(target.device_key, key(3));
        assert_eq!(target.device_id, 1);

        // An empty global key is still "no persisted selection".
        assert!(matches!(
            resolve_host_target(&inventory, &json!({"deviceKey": ""}), &profile, Some("")).unwrap_err(),
            HostApplyFailure::NoPersistedDevice
        ));
    }

    #[test]
    fn payload_carries_a_consistent_expected_target_and_the_profile_settings() {
        let settings = json!({"powerLimitW": 200, "gpuFreqOffsetMhz": 50});
        let profile = json!({"id": "p", "deviceKey": key(3), "settings": settings});
        let target = target();
        let app_settings = json!({"waiverAccepted": true});
        let caps = capabilities(true, true, None);
        let outcome = plan_host_profile_apply(
            &profile,
            &target,
            &HostApplyInputs {
                app_settings: &app_settings,
                caps: &caps,
                extended_capable: true,
                sysman_power_limits: false,
            },
        );
        let HostApplyOutcome::Planned(plan) = outcome else {
            panic!("clean profile must plan a payload: {outcome:?}");
        };
        assert_eq!(plan.routed_settings, settings);
        assert_eq!(plan.refused_per_control, json!({}));

        let args = wire::decode(&plan.payload).unwrap().into_json().unwrap();
        let args = args.as_array().unwrap();
        assert_eq!(args[0], json!(1));
        assert_eq!(args[1], settings, "profile settings are sent verbatim");
        let options = args[2].as_object().unwrap();
        assert_eq!(options["profileApply"], json!(true));
        let expected = &options["expectedTarget"];
        assert_eq!(expected["deviceKey"], json!(key(3)));
        assert_eq!(expected["physicalTarget"]["deviceKey"], expected["deviceKey"]);
        assert_eq!(expected["physicalTarget"]["pciVendorId"], json!("0x00008086"));
        assert_eq!(expected["physicalTarget"]["pciDeviceId"], json!("0x0000e20b"));
        assert_eq!(
            expected["physicalTarget"]["bdf"],
            json!({"bus": 3, "device": 0, "function": 0})
        );
        let identity = identity_from_row(&expected["physicalTarget"]).unwrap();
        assert_eq!(identity.device_key, key(3));
    }

    #[test]
    fn ceiling_and_waiver_gates_refuse_without_a_payload() {
        let profile = json!({"id": "p", "settings": {"powerLimitW": 350}});
        let target = target();
        let caps = capabilities(true, true, None);
        let accepted = json!({"waiverAccepted": true});
        let outcome = plan_host_profile_apply(
            &profile,
            &target,
            &HostApplyInputs {
                app_settings: &accepted,
                caps: &caps,
                extended_capable: true,
                sysman_power_limits: false,
            },
        );
        let HostApplyOutcome::Refused { reason, per_control, kind } = outcome else {
            panic!("above-ceiling profile must refuse: {outcome:?}");
        };
        assert_eq!(kind, HostRefusalKind::Ceiling);
        assert_eq!(reason, crate::backend::apply_gates::OC_CEILING_REFUSAL_MSG);
        assert_eq!(per_control["powerLimitW"]["ok"], json!(false));
        assert_eq!(kind.flags()["ocModeRefused"], json!(true));

        let not_accepted = json!({});
        let outcome = plan_host_profile_apply(
            &profile,
            &target,
            &HostApplyInputs {
                app_settings: &not_accepted,
                caps: &caps,
                extended_capable: true,
                sysman_power_limits: false,
            },
        );
        assert!(matches!(
            outcome,
            HostApplyOutcome::Refused { kind: HostRefusalKind::Waiver, ref reason, .. }
                if reason == "Waiver not accepted"
        ));

        let device_not_accepted = capabilities(true, false, None);
        let outcome = plan_host_profile_apply(
            &profile,
            &target,
            &HostApplyInputs {
                app_settings: &accepted,
                caps: &device_not_accepted,
                extended_capable: true,
                sysman_power_limits: false,
            },
        );
        assert!(matches!(
            outcome,
            HostApplyOutcome::Refused { kind: HostRefusalKind::Waiver, ref reason, .. }
                if reason == "waiver not accepted on the device"
        ));
    }

    #[test]
    fn oc_locked_devices_skip_both_waiver_gates_before_delegating() {
        // An OC-locked device (`overclockingSupported: false`) must not be
        // stopped by either waiver gate: Electron skips both there and lets the
        // driver's per-control `unsupported` answers own the floor.
        let target = target();
        let locked = capabilities(false, false, None);
        let not_accepted = json!({"waiverAccepted": false});

        let above = json!({"id": "p", "settings": {"powerLimitW": 350}});
        let outcome = plan_host_profile_apply(
            &above,
            &target,
            &HostApplyInputs {
                app_settings: &not_accepted,
                caps: &locked,
                extended_capable: true,
                sysman_power_limits: false,
            },
        );
        let HostApplyOutcome::Refused { kind, .. } = outcome else {
            panic!("OC-locked above-ceiling profile must reach the ceiling gate: {outcome:?}");
        };
        assert_eq!(kind, HostRefusalKind::Ceiling);

        let clean = json!({"id": "p", "settings": {"powerLimitW": 200}});
        let outcome = plan_host_profile_apply(
            &clean,
            &target,
            &HostApplyInputs {
                app_settings: &not_accepted,
                caps: &locked,
                extended_capable: true,
                sysman_power_limits: false,
            },
        );
        assert!(
            matches!(
                outcome,
                HostApplyOutcome::Delegate { ref reason }
                    if reason.contains("overclocking is not supported")
            ),
            "OC-locked in-limits profile must delegate, not refuse a waiver: {outcome:?}"
        );
    }

    #[test]
    fn refusal_cache_probe_runs_after_the_waiver_and_ceiling_gates() {
        // O1 (deliberate divergence): Electron probes the refusal-cache latch
        // before device/caps/waiver/ceiling (apply-on-boot.js:342-356). Native
        // has no device-independent session probe, so the gate lives in the
        // planner and runs last. Pin the order so a poisoned cache never masks
        // the waiver or ceiling reason by accident.
        let target = target();
        let mut cache = ProfileTempCeilings::default();
        cache.poison_session("cache unavailable");
        let caps = capabilities(true, true, None);
        let calls = std::cell::Cell::new(0u32);

        let not_accepted = json!({});
        let profile = json!({"id": "p", "settings": {"tempLimitC": 100}});
        let outcome = plan_host_profile_apply_with(
            |device_key: &str, settings: &Value, caps: &Value| {
                calls.set(calls.get() + 1);
                Ok(cache.plan_profile_apply(device_key, settings, caps))
            },
            &profile,
            &target,
            &HostApplyInputs {
                app_settings: &not_accepted,
                caps: &caps,
                extended_capable: true,
                sysman_power_limits: false,
            },
        );
        assert!(
            matches!(
                outcome,
                HostApplyOutcome::Refused { kind: HostRefusalKind::Waiver, ref reason, .. }
                    if reason == "Waiver not accepted"
            ),
            "the waiver gate must run before the refusal-cache probe: {outcome:?}"
        );
        assert_eq!(calls.get(), 0, "the planner must not run before the waiver gate");

        let accepted = json!({"waiverAccepted": true});
        let above = json!({"id": "p", "settings": {"tempLimitC": 100, "powerLimitW": 350}});
        let outcome = plan_host_profile_apply_with(
            |device_key: &str, settings: &Value, caps: &Value| {
                calls.set(calls.get() + 1);
                Ok(cache.plan_profile_apply(device_key, settings, caps))
            },
            &above,
            &target,
            &HostApplyInputs {
                app_settings: &accepted,
                caps: &caps,
                extended_capable: true,
                sysman_power_limits: false,
            },
        );
        assert!(
            matches!(outcome, HostApplyOutcome::Refused { kind: HostRefusalKind::Ceiling, .. }),
            "the ceiling gate must run before the refusal-cache probe: {outcome:?}"
        );
        assert_eq!(calls.get(), 0, "the planner must not run before the ceiling gate");
    }

    #[test]
    fn capability_and_cache_refusals_come_from_the_shared_planner() {
        let target = target();
        let accepted = json!({"waiverAccepted": true});
        let temp_only = json!({"id": "p", "settings": {"tempLimitC": 100}});
        let learned = capabilities(true, true, Some(90.0));
        let outcome = plan_host_profile_apply(
            &temp_only,
            &target,
            &HostApplyInputs {
                app_settings: &accepted,
                caps: &learned,
                extended_capable: true,
                sysman_power_limits: false,
            },
        );
        let HostApplyOutcome::Refused { reason, per_control, kind } = outcome else {
            panic!("learned ceiling must refuse a hotter profile: {outcome:?}");
        };
        assert_eq!(kind, HostRefusalKind::CapabilityCeiling);
        assert_eq!(per_control["tempLimitC"]["ok"], json!(false));
        assert_eq!(per_control["tempLimitC"]["capabilityCeiling"], json!(90.0));
        assert!(reason.contains("90"), "{reason}");
        assert_eq!(kind.flags()["capabilityCeilingRefused"], json!(true));

        // A refusal-cache-unavailable session produces the same per-control
        // map a renderer apply gets, because both go through the planner.
        let mut cache = ProfileTempCeilings::default();
        cache.poison_session("cache unavailable");
        let profile = json!({"id": "p", "settings": {"tempLimitC": 100, "powerLimitW": 200}});
        let clean_caps = capabilities(true, true, None);
        let outcome = plan_host_profile_apply_with(
            |device_key, settings, caps| Ok(cache.plan_profile_apply(device_key, settings, caps)),
            &profile,
            &target,
            &HostApplyInputs {
                app_settings: &accepted,
                caps: &clean_caps,
                extended_capable: true,
                sysman_power_limits: false,
            },
        );
        let HostApplyOutcome::Refused { per_control, kind, .. } = outcome else {
            panic!("an unavailable refusal cache must refuse: {outcome:?}");
        };
        assert_eq!(kind, HostRefusalKind::RefusalCacheUnavailable);
        assert_eq!(
            per_control["tempLimitC"]["errorCode"],
            json!("refusal-cache-unavailable")
        );
        assert_eq!(
            per_control["powerLimitW"]["errorCode"],
            json!("refusal-cache-unavailable")
        );
        let renderer = cache.plan_profile_apply(&target.device_key, &profile["settings"], &clean_caps);
        assert_eq!(per_control, renderer.refused_per_control);
        assert_eq!(kind.flags()["temperatureRefusalCacheUnavailable"], json!(true));
    }

    #[test]
    fn mock_and_unelevated_hosts_delegate_without_a_payload() {
        let temp = Temp::new();
        let store = temp.store();
        for (host, expected) in [
            (HostApplyHost::Mock, "mock"),
            (HostApplyHost::Unelevated, "unelevated"),
        ] {
            let request = HostApplyRequest {
                profile_id: "p",
                host,
                device_key: None,
                app_settings: &json!({}),
                inventory: &[],
                caps: None,
                extended_capable: false,
                sysman_power_limits: false,
            };
            let outcome = prepare_host_profile_apply(&store, &request);
            assert!(matches!(
                outcome,
                HostApplyOutcome::Delegate { ref reason } if reason.contains(expected)
            ));
            assert!(outcome.reason().is_some_and(|reason| reason.contains(expected)));
        }
    }

    #[test]
    fn host_sysman_power_and_in_range_temperature_do_not_require_legacy_runtime() {
        let target = target();
        let accepted = json!({"waiverAccepted":true});
        let mut caps = capabilities(true, true, None);
        caps["pciDeviceId"] = json!("0x000056a0");
        caps["extendedControls"] = json!({"powerLimitW":false,"tempLimitC":false});
        let profile = json!({"id":"p","settings":{"powerLimitW":320,"tempLimitC":90,"gpuVoltOffsetV":-0.05}});
        let outcome = plan_host_profile_apply_with(
            |key, settings, caps| Ok(ProfileTempCeilings::default().plan_profile_apply(key, settings, caps)),
            &profile, &target, &HostApplyInputs { app_settings: &accepted, caps: &caps,
                extended_capable: false, sysman_power_limits: true },
        );
        let HostApplyOutcome::Planned(plan) = outcome else { panic!("Sysman profile must be planned: {outcome:?}"); };
        let args = wire::decode(&plan.payload).unwrap().into_json().unwrap();
        assert_eq!(args[1], profile["settings"]);
        caps["driverRanges"] = Value::Null;
        let outcome = plan_host_profile_apply_with(
            |key, settings, caps| Ok(ProfileTempCeilings::default().plan_profile_apply(key, settings, caps)),
            &profile, &target, &HostApplyInputs { app_settings: &accepted, caps: &caps,
                extended_capable: false, sysman_power_limits: true },
        );
        assert!(matches!(outcome, HostApplyOutcome::Delegate { .. }), "missing limit witness must not plan a write");
    }

    #[test]
    fn elevated_host_resolves_a_profile_end_to_end() {
        let temp = Temp::new();
        let store = temp.store();
        store
            .save_profile(&json!({"id": "p", "deviceKey": key(3), "settings": {"powerLimitW": 200}}))
            .unwrap();
        let inventory = vec![row(3, 1)];
        let app_settings = json!({"waiverAccepted": true});
        let caps = capabilities(true, true, None);
        let request = HostApplyRequest {
            profile_id: "p",
            host: HostApplyHost::ElevatedNative,
            device_key: None,
            app_settings: &app_settings,
            inventory: &inventory,
            caps: Some(&caps),
            extended_capable: true,
            sysman_power_limits: false,
        };
        let HostApplyOutcome::Planned(plan) = prepare_host_profile_apply(&store, &request) else {
            panic!("elevated host must plan the persisted profile");
        };
        assert_eq!(plan.target.device_id, 1);
        assert_eq!(plan.target.device_key, key(3));
    }

    fn applying_profile() -> Value {
        json!({"id": "p", "deviceKey": key(3), "settings": {"powerLimitW": 200}})
    }

    fn reads<'a>(
        settings: &'a Value,
        caps: &'a Value,
        counters: &'a std::cell::Cell<u32>,
    ) -> (
        Box<dyn Fn() -> Result<Value, String> + 'a>,
        Box<dyn Fn() -> Result<Vec<Value>, String> + 'a>,
        Box<dyn Fn() -> Vec<Value> + 'a>,
        Box<dyn Fn(&HostTarget) -> Option<Value> + 'a>,
    ) {
        // The counter makes "mock/unelevated never read the device" observable.
        let profiles = vec![applying_profile()];
        let inventory = vec![row(3, 1)];
        let read_settings = Box::new(move || {
            counters.set(counters.get() + 1);
            Ok(settings.clone())
        });
        let read_profiles = Box::new(move || Ok(profiles.clone()));
        let read_inventory = Box::new(move || inventory.clone());
        let read_caps = Box::new(move |_target: &HostTarget| Some(caps.clone()));
        (read_settings, read_profiles, read_inventory, read_caps)
    }

    #[test]
    fn a_planned_payload_executes_exactly_once_and_applies_the_reply() {
        let settings = json!({"waiverAccepted": true, "deviceKey": key(3)});
        let caps = capabilities(true, true, None);
        let reads_counter = std::cell::Cell::new(0u32);
        let executions = std::cell::Cell::new(0u32);
        let (read_settings, read_profiles, read_inventory, read_caps) =
            reads(&settings, &caps, &reads_counter);
        let outcome = apply_host_profile(
            HostApplyHost::ElevatedNative,
            "p",
            None,
            &HostApplyReads {
                settings: &*read_settings,
                profiles: &*read_profiles,
                inventory: &*read_inventory,
                caps: &*read_caps,
                capabilities: HostCapabilities { extended: true, sysman_power_limits: false },
            },
            |plan| {
                executions.set(executions.get() + 1);
                // The executed payload is the proven `apply-settings` array.
                let args = wire::decode(&plan.payload).unwrap().into_json().unwrap();
                assert_eq!(args.as_array().unwrap().len(), 3);
                assert_eq!(args[2]["profileApply"], json!(true));
                Ok(HostApplyExecution::Replied(json!({
                    "result": {"ok": true, "perControl": {}},
                    "state": {"powerLimitW": 200},
                })))
            },
        );
        assert_eq!(executions.get(), 1, "one call, one execution");
        assert_eq!(reads_counter.get(), 1);
        let HostApplyOutcome::Applied { result, state } = outcome else {
            panic!("a successful native reply must report Applied: {outcome:?}");
        };
        assert_eq!(result["ok"], json!(true));
        assert_eq!(state["powerLimitW"], json!(200));
    }

    #[test]
    fn a380_profile_v1_exception_is_policy_bounded_and_requires_persisted_advanced_waiver() {
        let key = "pci:0x00008086:0x000056a5@3:0.0";
        let target = HostTarget {
            device_id: 1,
            device_key: key.to_owned(),
            physical_target: json!({
                "deviceKey":key, "pciVendorId":"0x00008086", "pciDeviceId":"0x000056a5",
                "bdf":{"bus":3,"device":0,"function":0},
            }),
        };
        let raw = json!({"powerLimitW":{"units":"W","min":21,"max":43,"step":1,"default":31}});
        let caps = json!({
            "overclockingSupported":true, "waiverAccepted":true,
            "pciDeviceId":"0x000056a5", "deviceKey":key, "aibVendor":null,
            "ranges":{"powerLimitW":{"units":"W","min":21,"max":75,"step":1,"default":31}},
            "driverRanges":raw,
            "extendedControls":{"powerLimitW":true,"tempLimitC":false},
        });
        let accepted = json!({"ocModes":{(key):"advanced"},"waiverAccepted":true});
        let profile = |watts| json!({"id":"a380","deviceKey":key,"settings":{"powerLimitW":watts}});
        fn inputs<'a>(settings: &'a Value, caps: &'a Value) -> HostApplyInputs<'a> {
            HostApplyInputs { app_settings: settings, caps, extended_capable: true, sysman_power_limits: false }
        }
        let HostApplyOutcome::Planned(plan) = plan_host_profile_apply(&profile(75.0), &target, &inputs(&accepted, &caps)) else {
            panic!("the maximum anchored A380 exception is a valid V1 request");
        };
        assert_eq!(plan.routed_settings["powerLimitW"], 75.0);
        assert_eq!(wire::decode(&plan.payload).unwrap().into_json().unwrap()[1]["powerLimitW"], 75.0);

        for (requested, settings, expected, code) in [
            (76.0, accepted.clone(), "75", "out-of-range"),
            (44.5, accepted.clone(), "grid", "out-of-range"),
            (44.0, json!({"ocModes":{(key):"stock"},"waiverAccepted":true}), "Advanced", "waiver-required"),
            (44.0, json!({"ocModes":{(key):"advanced"},"waiverAccepted":false}), "waiver", "waiver-required"),
        ] {
            let outcome = plan_host_profile_apply(&profile(requested), &target, &inputs(&settings, &caps));
            let HostApplyOutcome::Refused { reason, per_control, .. } = outcome else {
                panic!("A380 request {requested} must be preflight-refused: {outcome:?}");
            };
            assert!(reason.contains(expected) || per_control["powerLimitW"]["message"].as_str().is_some_and(|message| message.contains(expected)),
                "rejection should explain {expected}: {reason} {per_control}");
            assert_eq!(per_control["powerLimitW"]["ok"], false);
            assert_eq!(per_control["powerLimitW"]["errorCode"], code,
                "the machine-readable error stays truthful per refusal kind");
        }

        let mut wrong_identity = target.clone();
        wrong_identity.device_key = "pci:0x00008086:0x000056a5@4:0.0".into();
        let identity = plan_host_profile_apply(&profile(50.0), &wrong_identity, &inputs(&accepted, &caps));
        let HostApplyOutcome::Refused { per_control, kind, .. } = identity else {
            panic!("a mismatched A380 identity must refuse");
        };
        assert_eq!(kind, HostRefusalKind::Identity);
        assert_eq!(per_control["powerLimitW"]["errorCode"], "identity-unavailable");

        let mut no_witness = caps.clone();
        no_witness.as_object_mut().unwrap().remove("driverRanges");
        let witness = plan_host_profile_apply(&profile(50.0), &target, &inputs(&accepted, &no_witness));
        let HostApplyOutcome::Refused { per_control, .. } = witness else {
            panic!("a missing raw witness must refuse");
        };
        assert_eq!(per_control["powerLimitW"]["errorCode"], "driver-witness-unavailable");

        // The rejected plan is terminal before execution: even a success-shaped
        // executor cannot turn a refusal into a setter call or a fallback.
        let refused = plan_host_profile_apply(&profile(76.0), &target, &inputs(&accepted, &caps));
        let executions = std::cell::Cell::new(0);
        let outcome = execute_host_profile_apply(refused, |_| {
            executions.set(executions.get() + 1);
            Ok(HostApplyExecution::Replied(json!({"result":{"ok":true,"perControl":{}},"state":{}})))
        });
        assert_eq!(executions.get(), 0);
        assert!(matches!(outcome, HostApplyOutcome::Refused { .. }));
    }

    #[test]
    fn a380_unavailable_v1_is_a_planned_partial_for_mixed_profiles_and_zero_write_when_all_refused() {
        let key = "pci:0x00008086:0x000056a5@3:0.0";
        let target = HostTarget { device_id: 1, device_key: key.to_owned(), physical_target: json!({
            "deviceKey":key, "pciVendorId":"0x00008086", "pciDeviceId":"0x000056a5",
            "bdf":{"bus":3,"device":0,"function":0},
        }) };
        let raw = json!({"powerLimitW":{"units":"W","min":21,"max":43,"step":1,"default":31}});
        let caps = json!({"overclockingSupported":true,"waiverAccepted":true,"deviceKey":key,
            "pciDeviceId":"0x000056a5","ranges":{"powerLimitW":{"units":"W","min":21,"max":75,"step":1,"default":31},
                "gpuVoltOffsetV":{"units":"V","min":-0.2,"max":0.234,"step":0.001}},
            "driverRanges":raw,"extendedControls":{"powerLimitW":false,"tempLimitC":false}});
        let accepted = json!({"ocModes":{(key):"advanced"},"waiverAccepted":true});
        let inputs = HostApplyInputs { app_settings:&accepted, caps:&caps, extended_capable:false, sysman_power_limits:false };
        let mixed = json!({"id":"a380-mixed","deviceKey":key,"settings":{"powerLimitW":75,"gpuVoltOffsetV":-0.075}});
        let HostApplyOutcome::Planned(plan) = plan_host_profile_apply(&mixed, &target, &inputs) else {
            panic!("the voltage sibling remains executable while unavailable A380 V1 power is recorded as a planned refusal");
        };
        assert_eq!(plan.routed_settings, json!({"gpuVoltOffsetV":-0.075}));
        assert_eq!(plan.refused_per_control["powerLimitW"]["ok"], false);
        let prepared = HostApplyBatchPrepared { profile_id:"a380-mixed".into(), outcome:HostApplyOutcome::Planned(plan.clone()) };
        let outcome = execute_host_profile_apply(HostApplyOutcome::Planned(plan), |plan| {
            let args = wire::decode(&plan.payload).unwrap().into_json().unwrap();
            assert_eq!(args[1], json!({"gpuVoltOffsetV":-0.075}));
            Ok(HostApplyExecution::Replied(json!({"result":{"ok":true,"perControl":{}},"state":{"gpuVoltOffsetV":-0.075}})))
        });
        let report = boot_apply_entry_report(&prepared, &outcome);
        assert_eq!(report.status, BootApplyEntryStatus::Partial);
        assert_eq!(report.category.as_deref(), Some("partial-apply"));
        assert_eq!(report.refused_controls.as_deref(), Some(&["powerLimitW".to_owned()][..]));

        let power_only = json!({"id":"a380-only","deviceKey":key,"settings":{"powerLimitW":75}});
        let refused = plan_host_profile_apply(&power_only, &target, &inputs);
        let executions = std::cell::Cell::new(0);
        let outcome = execute_host_profile_apply(refused, |_| {
            executions.set(executions.get()+1);
            Ok(HostApplyExecution::Replied(json!({"result":{"ok":true,"perControl":{}},"state":{}})))
        });
        assert_eq!(executions.get(),0,"an all-refused profile never reaches the shared executor");
        assert!(matches!(outcome,HostApplyOutcome::Refused{..}));
    }

    #[test]
    fn planning_is_side_effect_free_and_a_delegate_never_reaches_the_setter() {
        let settings = json!({"waiverAccepted": true, "deviceKey": key(3)});
        let caps = capabilities(true, true, None);
        let reads_counter = std::cell::Cell::new(0u32);
        let executions = std::cell::Cell::new(0u32);
        let (read_settings, read_profiles, read_inventory, read_caps) =
            reads(&settings, &caps, &reads_counter);
        let host_reads = HostApplyReads {
            settings: &*read_settings,
            profiles: &*read_profiles,
            inventory: &*read_inventory,
            caps: &*read_caps,
            capabilities: HostCapabilities { extended: true, sysman_power_limits: false },
        };
        let planned = plan_host_profile(HostApplyHost::ElevatedNative, "p", None, &host_reads);
        assert!(matches!(planned, HostApplyOutcome::Planned(_)), "{planned:?}");
        assert_eq!(executions.get(), 0, "planning must not execute");

        let outcome = execute_host_profile_apply(planned, |_plan| {
            executions.set(executions.get() + 1);
            Ok(HostApplyExecution::Replied(json!({
                "result": {"ok": true, "perControl": {}},
                "state": {"powerLimitW": 200},
            })))
        });
        assert!(matches!(outcome, HostApplyOutcome::Applied { .. }), "{outcome:?}");
        assert_eq!(executions.get(), 1, "one prepared plan, one execution");

        // A profile that cannot be proved produces no plan and reaches no setter.
        let delegated = plan_host_profile(HostApplyHost::ElevatedNative, "missing", None, &host_reads);
        let after = execute_host_profile_apply(delegated, |_plan| {
            executions.set(executions.get() + 1);
            Ok(HostApplyExecution::Replied(json!({"result": {"ok": true}})))
        });
        assert!(matches!(after, HostApplyOutcome::Delegate { .. }), "{after:?}");
        assert_eq!(executions.get(), 1, "a delegate must not run a setter");
    }

    #[test]
    fn driver_refusals_map_to_refused_and_after_setter_errors_fail_closed() {
        let settings = json!({"waiverAccepted": true, "deviceKey": key(3)});
        let caps = capabilities(true, true, None);
        let reads_counter = std::cell::Cell::new(0u32);
        let (read_settings, read_profiles, read_inventory, read_caps) =
            reads(&settings, &caps, &reads_counter);
        let host_reads = HostApplyReads {
            settings: &*read_settings,
            profiles: &*read_profiles,
            inventory: &*read_inventory,
            caps: &*read_caps,
            capabilities: HostCapabilities { extended: true, sysman_power_limits: false },
        };

        // A per-control refusal is never reported as applied.
        let refused = apply_host_profile(
            HostApplyHost::ElevatedNative,
            "p",
            None,
            &host_reads,
            |_| {
                Ok(HostApplyExecution::Replied(json!({
                    "result": {"ok": false, "perControl": {"powerLimitW": {
                        "ok": false, "errorCode": "out-of-range", "message": "above ceiling",
                    }}},
                    "state": {"powerLimitW": 150},
                })))
            },
        );
        let HostApplyOutcome::Refused { ref reason, ref per_control, kind } = refused else {
            panic!("a driver refusal must map to Refused: {refused:?}");
        };
        assert_eq!(kind, HostRefusalKind::Driver);
        assert_eq!(reason, "above ceiling");
        assert_eq!(per_control["powerLimitW"]["ok"], json!(false));

        // An error after a setter may have run fails closed: terminal, and
        // never a fallback signal the caller could re-apply through.
        let failed = apply_host_profile(
            HostApplyHost::ElevatedNative,
            "p",
            None,
            &host_reads,
            |_| Err("setter failed".into()),
        );
        let HostApplyOutcome::Refused { reason, kind, .. } = &failed else {
            panic!("an after-setter error must fail closed: {failed:?}");
        };
        assert_eq!(*kind, HostRefusalKind::ExecutionFailed);
        assert!(reason.contains("setter failed"), "{reason}");
        assert_eq!(kind.flags()["applyFailed"], json!(true));
        assert!(
            !matches!(failed, HostApplyOutcome::Delegate { .. }),
            "an executed apply must never also signal a broker fallback"
        );
        assert!(!matches!(failed, HostApplyOutcome::Applied { .. }));

        // A reply without its per-control result is unverifiable: fail closed.
        let malformed = apply_host_profile(
            HostApplyHost::ElevatedNative,
            "p",
            None,
            &host_reads,
            |_| Ok(HostApplyExecution::Replied(json!({"state": {}}))),
        );
        assert!(matches!(
            malformed,
            HostApplyOutcome::Refused { kind: HostRefusalKind::ExecutionFailed, .. }
        ));
    }

    #[test]
    fn a_native_pre_setter_decline_delegates_without_a_second_execution() {
        let settings = json!({"waiverAccepted": true, "deviceKey": key(3)});
        let caps = capabilities(true, true, None);
        let reads_counter = std::cell::Cell::new(0u32);
        let executions = std::cell::Cell::new(0u32);
        let (read_settings, read_profiles, read_inventory, read_caps) =
            reads(&settings, &caps, &reads_counter);
        let outcome = apply_host_profile(
            HostApplyHost::ElevatedNative,
            "p",
            None,
            &HostApplyReads {
                settings: &*read_settings,
                profiles: &*read_profiles,
                inventory: &*read_inventory,
                caps: &*read_caps,
                capabilities: HostCapabilities { extended: true, sysman_power_limits: false },
            },
            |_| {
                executions.set(executions.get() + 1);
                Ok(HostApplyExecution::Declined)
            },
        );
        assert_eq!(executions.get(), 1, "the decline is one execution, not two");
        assert!(
            matches!(outcome, HostApplyOutcome::Delegate { .. }),
            "a pre-setter decline is the caller's fallback: {outcome:?}"
        );
    }

    #[test]
    fn mock_and_unelevated_hosts_read_nothing_and_never_execute() {
        let settings = json!({"waiverAccepted": true, "deviceKey": key(3)});
        let caps = capabilities(true, true, None);
        for (host, expected) in [
            (HostApplyHost::Mock, "mock"),
            (HostApplyHost::Unelevated, "unelevated"),
        ] {
            let reads_counter = std::cell::Cell::new(0u32);
            let executions = std::cell::Cell::new(0u32);
            let (read_settings, read_profiles, read_inventory, read_caps) =
                reads(&settings, &caps, &reads_counter);
            let outcome = apply_host_profile(
                host,
                "p",
                None,
                &HostApplyReads {
                    settings: &*read_settings,
                    profiles: &*read_profiles,
                    inventory: &*read_inventory,
                    caps: &*read_caps,
                    capabilities: HostCapabilities { extended: true, sysman_power_limits: false },
                },
                |_| {
                    executions.set(executions.get() + 1);
                    Ok(HostApplyExecution::Replied(json!({"result": {"ok": true}})))
                },
            );
            assert_eq!(executions.get(), 0, "{expected}: no execution");
            assert_eq!(reads_counter.get(), 0, "{expected}: no device read");
            assert!(
                matches!(outcome, HostApplyOutcome::Delegate { ref reason } if reason.contains(expected)),
                "{expected}: {outcome:?}"
            );
        }
    }

    #[test]
    fn a_refused_plan_never_reaches_the_executor() {
        let settings = json!({"deviceKey": key(3)}); // no waiver accepted
        let caps = capabilities(true, true, None);
        let reads_counter = std::cell::Cell::new(0u32);
        let executions = std::cell::Cell::new(0u32);
        let (read_settings, read_profiles, read_inventory, read_caps) =
            reads(&settings, &caps, &reads_counter);
        let outcome = apply_host_profile(
            HostApplyHost::ElevatedNative,
            "p",
            None,
            &HostApplyReads {
                settings: &*read_settings,
                profiles: &*read_profiles,
                inventory: &*read_inventory,
                caps: &*read_caps,
                capabilities: HostCapabilities { extended: true, sysman_power_limits: false },
            },
            |_| {
                executions.set(executions.get() + 1);
                Ok(HostApplyExecution::Declined)
            },
        );
        assert_eq!(executions.get(), 0, "a refused plan performs zero executions");
        assert!(matches!(
            outcome,
            HostApplyOutcome::Refused { kind: HostRefusalKind::Waiver, .. }
        ));
        // A delegate handed straight to the executor also performs zero work.
        let executions = std::cell::Cell::new(0u32);
        let outcome = execute_host_profile_apply(
            HostApplyOutcome::delegate("nothing to do"),
            |_| {
                executions.set(executions.get() + 1);
                Ok(HostApplyExecution::Declined)
            },
        );
        assert_eq!(executions.get(), 0, "Delegate performs zero executions");
        assert!(matches!(outcome, HostApplyOutcome::Delegate { .. }));
    }

    fn batch_request(profile_id: &str) -> HostApplyBatchRequest {
        HostApplyBatchRequest {
            profile_id: profile_id.to_owned(),
            device_key: None,
        }
    }

    #[test]
    fn boot_inventory_retries_are_bounded_and_stop_on_first_available_snapshot() {
        let calls = std::cell::Cell::new(0);
        let sleeps = std::cell::Cell::new(0);
        let result = boot_inventory_with_retry(3, || {
            calls.set(calls.get() + 1);
            if calls.get() == 1 { json!([]) } else { json!([{"id": 1}]) }
        }, || sleeps.set(sleeps.get() + 1), || false);
        assert_eq!(result, Ok(vec![json!({"id": 1})]));
        assert_eq!((calls.get(), sleeps.get()), (2, 1));

        calls.set(0);
        sleeps.set(0);
        let exhausted = boot_inventory_with_retry(3, || {
            calls.set(calls.get() + 1);
            Value::Null
        }, || sleeps.set(sleeps.get() + 1), || false);
        assert_eq!(exhausted, Err(BootInventoryFailure::Unavailable));
        assert_eq!((calls.get(), sleeps.get()), (3, 2));
    }

    #[test]
    fn boot_shutdown_during_retry_sleep_stops_before_preflight_and_apply() {
        let closing = std::cell::Cell::new(false);
        let reads = std::cell::Cell::new(0);
        let capability_reads = std::cell::Cell::new(0);
        let writes = std::cell::Cell::new(0);
        let result = boot_inventory_with_retry(3, || {
            reads.set(reads.get() + 1);
            json!([])
        }, || closing.set(true), || closing.get());
        let report = match result {
            Err(BootInventoryFailure::Cancelled) => BootApplyReport::cancelled(),
            Ok(_) => {
                capability_reads.set(capability_reads.get() + 1);
                writes.set(writes.get() + 1);
                panic!("cancelled inventory must not reach preflight")
            }
            Err(_) => panic!("expected cancellation"),
        };
        assert_eq!((reads.get(), capability_reads.get(), writes.get()), (1, 0, 0));
        assert!(report.is_terminal());
        assert!(!report.ok);
        assert!(report.detail.contains("cancelled"));
    }

    #[test]
    fn boot_target_readiness_waits_for_all_writable_targets() {
        let profiles = vec![json!({"id":"a","deviceKey":key(3),"settings":{}}), json!({"id":"b","settings":{}})];
        let requests = vec![batch_request("a"), HostApplyBatchRequest { profile_id: "b".into(), device_key: Some(key(4)) }];
        let mut os = row(3, 0);
        os["synthetic"] = json!(true);
        let snapshots = [json!([os]), json!([row(3, 0)]), json!([row(3, 0),row(4, 1)])];
        let calls = std::cell::Cell::new(0);
        let result = boot_targets_with_retry(&requests, &json!({"deviceKey":key(9)}), &profiles, 3, || {
            let i = calls.get(); calls.set(i + 1); snapshots[i].clone()
        }, || {}, || false);
        assert_eq!(result.unwrap().len(), 2);
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn boot_readiness_keeps_actual_target_failure_and_requires_proven_alias() {
        let requests = vec![HostApplyBatchRequest { profile_id: "a".into(), device_key: Some("pnp:gpu".into()) }];
        let profiles = vec![json!({"id":"a","settings":{}})];
        let settings = json!({"deviceKey":key(9)});
        let calls = std::cell::Cell::new(0);
        let mut os = row(3, 1); os["deviceKey"] = json!("pnp:gpu"); os["backendKind"] = json!("os");
        let snapshots = [json!([row(3, 0), os]), json!([row(3, 0)])];
        let result = boot_targets_with_retry(&requests, &settings, &profiles, 2, || {
            let n = calls.get(); calls.set(n + 1); snapshots[n].clone()
        }, || {}, || false);
        assert!(matches!(result, Err(BootTargetReadinessFailure::Target { failure: HostApplyFailure::DeviceNotEnumerated { .. }, .. })));
        let mut proven = row(3, 0); proven["deviceKeys"] = json!(["pnp:gpu"]);
        let mut duplicate = row(4, 1); duplicate["deviceKeys"] = json!(["pnp:gpu"]);
        let failure = boot_targets_with_retry(&requests, &settings, &profiles, 1, || json!([proven.clone(), duplicate.clone()]), || {}, || false).unwrap_err();
        match failure {
            BootTargetReadinessFailure::Target { index, failure } => {
                assert!(matches!(failure, HostApplyFailure::DeviceAmbiguous { .. }));
                let report = boot_target_failure_report(&requests, index, &failure);
                assert_eq!(report.status, BootApplyStatus::PreflightBlocked);
                assert!(report.detail.contains("multiple"));
            }
            _ => panic!("expected ambiguous target"),
        }
        assert!(boot_targets_with_retry(&requests, &settings, &profiles, 1, || json!([proven.clone()]), || {}, || false).is_ok());
    }

    #[test]
    fn boot_readiness_rejects_snapshots_changed_during_wait() {
        let settings = json!({"ocOnBoot":true,"activeProfileIds":{key(3):"a"}});
        let profiles = vec![json!({"id":"a","deviceKey":key(3),"settings":{"powerLimitW":100},"note":"original"})];
        let requests = vec![HostApplyBatchRequest { profile_id: "a".into(), device_key: Some(key(3)) }];
        for change in 0..5 {
            let current = std::cell::RefCell::new((settings.clone(), profiles.clone()));
            let calls = std::cell::Cell::new(0);
            let ready = boot_targets_with_retry(&requests, &settings, &profiles, 2, || {
                let n = calls.get(); calls.set(n + 1);
                if n == 0 { json!([]) } else { json!([row(3, 0)]) }
            }, || {
                let mut data = current.borrow_mut();
                match change {
                    0 => data.0["ocOnBoot"] = json!(false),
                    1 => data.0["activeProfileIds"] = json!({}),
                    2 => data.1.clear(),
                    3 => data.1[0]["settings"]["powerLimitW"] = json!(120),
                    _ => data.1[0]["note"] = json!("edited"),
                }
            }, || false);
            assert!(ready.is_ok());
            let data = current.borrow();
            assert!(!boot_snapshot_unchanged(&settings, &profiles, &data.0, &data.1));
        }
        assert!(boot_snapshot_unchanged(&settings, &profiles, &settings, &profiles));
    }

    #[test]
    fn boot_target_readiness_cancelled_during_sleep_does_not_read_again() {
        let requests = vec![batch_request("a")];
        let profiles = vec![json!({"id":"a","deviceKey":key(3),"settings":{}})];
        let closing = std::cell::Cell::new(false);
        let reads = std::cell::Cell::new(0);
        let result = boot_targets_with_retry(&requests, &json!({}), &profiles, 3, || {
            reads.set(reads.get() + 1); json!([row(4, 0)])
        }, || closing.set(true), || closing.get());
        assert_eq!(result, Err(BootTargetReadinessFailure::Cancelled));
        assert_eq!(reads.get(), 1);
        assert!(BootApplyReport::cancelled().is_terminal());
    }

    fn fake_planned_outcome() -> HostApplyOutcome {
        HostApplyOutcome::Planned(HostApplyPlan {
            payload: json!([]),
            target: target(),
            routed_settings: json!({}),
            refused_per_control: json!({}),
        })
    }

    fn fake_partially_planned_outcome() -> HostApplyOutcome {
        HostApplyOutcome::Planned(HostApplyPlan {
            payload: json!([]),
            target: target(),
            routed_settings: json!({"powerLimitW": 200}),
            refused_per_control: json!({
                "gpuVoltOffsetV": {"ok": false, "message": "voltage gate"}
            }),
        })
    }

    #[test]
    fn routed_subset_with_preflight_refusals_is_reported_partial_not_successful() {
        let requests = [batch_request("mixed")];
        let batch = plan_host_apply_batch(&requests, |_| fake_partially_planned_outcome());
        assert_eq!(batch.report.status, BootApplyStatus::Applying);
        assert_eq!(
            batch.report.entries[0].refused_controls.as_deref(),
            Some(&["gpuVoltOffsetV".to_owned()][..])
        );
        let mut report = batch.report.clone();
        let executions = std::cell::Cell::new(0u32);
        let routed = execute_host_apply_batch(
            &batch,
            |_, entry| execute_host_profile_apply(entry.outcome.clone(), |_plan| {
                executions.set(executions.get() + 1);
                Ok(HostApplyExecution::Replied(json!({
                    "result": {"ok": true, "perControl": {}},
                    "state": {"powerLimitW": 200},
                })))
            }),
            |index, entry, outcome| {
                report.entries[index] = boot_apply_entry_report(entry, outcome);
            },
        );
        report.finish_execution(routed);

        assert_eq!(executions.get(), 1, "the routed subset still uses one shared execution");
        assert_eq!(report.status, BootApplyStatus::Partial);
        assert!(!report.ok);
        assert!(report.detail.contains("Partially applied"));
        assert_eq!(report.entries[0].status, BootApplyEntryStatus::Partial);
        assert_eq!(
            report.entries[0].category.as_deref(),
            Some("partial-apply")
        );
        assert!(report.entries[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("routed controls may have applied")));
        assert_eq!(
            report.entries[0].refused_controls.as_deref(),
            Some(&["gpuVoltOffsetV".to_owned()][..])
        );
        let serialized = serde_json::to_value(&report).unwrap();
        assert_eq!(serialized["status"], json!("partial"));
        assert_eq!(serialized["ok"], json!(false));
        assert_eq!(
            serialized["entries"][0]["refusedControls"],
            json!(["gpuVoltOffsetV"])
        );
    }

    #[test]
    fn empty_active_batch_is_a_terminal_no_active_entries_report() {
        let batch = plan_host_apply_batch(&[], |_| {
            panic!("an empty active batch must not invoke the planner")
        });
        assert_eq!(batch.report.status, BootApplyStatus::NoActiveEntries);
        assert!(batch.report.ok);
        assert!(batch.report.is_terminal());
        assert!(batch.report.entries.is_empty());
    }

    #[test]
    fn blocked_batch_reports_first_blocker_and_never_plans_or_executes_later_entries() {
        let requests = [
            batch_request("first"),
            batch_request("blocked"),
            batch_request("not-attempted"),
        ];
        let planned_ids = std::cell::RefCell::new(Vec::new());
        let batch = plan_host_apply_batch(&requests, |request| {
            planned_ids.borrow_mut().push(request.profile_id.clone());
            if request.profile_id == "blocked" {
                HostApplyOutcome::Refused {
                    reason: "waiver not accepted".into(),
                    per_control: json!({}),
                    kind: HostRefusalKind::Waiver,
                }
            } else {
                fake_planned_outcome()
            }
        });

        assert_eq!(*planned_ids.borrow(), ["first", "blocked"]);
        assert_eq!(batch.report.status, BootApplyStatus::PreflightBlocked);
        assert_eq!(
            batch.report.blocker,
            Some(BootApplyBlocker {
                profile_id: "blocked".into(),
                category: "waiver-refused".into(),
                reason: "waiver not accepted".into(),
            })
        );
        assert_eq!(
            batch.report.entries.iter().map(|entry| entry.status).collect::<Vec<_>>(),
            [
                BootApplyEntryStatus::Planned,
                BootApplyEntryStatus::Blocked,
                BootApplyEntryStatus::NotAttempted,
            ]
        );
        assert_eq!(
            batch.report.entries[0].target_key.as_deref(),
            Some(target().device_key.as_str()),
            "only a resolved target is eligible for a report key"
        );
        assert!(batch.report.entries[1].target_key.is_none());

        let executions = std::cell::Cell::new(0u32);
        let routed = execute_host_apply_batch(
            &batch,
            |_, entry| execute_host_profile_apply(entry.outcome.clone(), |_| {
                executions.set(executions.get() + 1);
                Ok(HostApplyExecution::Replied(json!({
                    "result": {"ok": true, "perControl": {}},
                    "state": {},
                })))
            }),
            |_, _, _| {},
        );
        assert!(!routed, "a blocked batch must not enter the native executor");
        assert_eq!(executions.get(), 0);
    }

    #[test]
    fn all_planned_batch_uses_the_existing_exactly_once_execution_route() {
        let requests = [batch_request("one"), batch_request("two")];
        let batch = plan_host_apply_batch(&requests, |_| fake_planned_outcome());
        assert_eq!(batch.report.status, BootApplyStatus::Applying);
        assert_eq!(batch.prepared.len(), 2);

        let executions = std::cell::Cell::new(0u32);
        let applied = std::cell::Cell::new(0u32);
        let routed = execute_host_apply_batch(
            &batch,
            |_, entry| execute_host_profile_apply(entry.outcome.clone(), |_| {
                executions.set(executions.get() + 1);
                Ok(HostApplyExecution::Replied(json!({
                    "result": {"ok": true, "perControl": {}},
                    "state": {},
                })))
            }),
            |_, _, outcome| {
                if matches!(outcome, HostApplyOutcome::Applied { .. }) {
                    applied.set(applied.get() + 1);
                }
            },
        );

        assert!(routed);
        assert_eq!(executions.get(), 2);
        assert_eq!(applied.get(), 2);
    }

    #[test]
    fn execution_failure_after_inventory_read_is_not_retried() {
        let reads = std::cell::Cell::new(0);
        let writes = std::cell::Cell::new(0);
        let inventory = boot_inventory_with_retry(3, || {
            reads.set(reads.get() + 1);
            json!([{"id": 1}])
        }, || panic!("available inventory must not sleep"), || false);
        assert!(inventory.is_ok());
        let batch = plan_host_apply_batch(&[batch_request("one")], |_| fake_planned_outcome());
        let mut report = batch.report.clone();
        let executed = execute_host_apply_batch(&batch, |_, entry| {
            execute_host_profile_apply(entry.outcome.clone(), |_| {
                writes.set(writes.get() + 1);
                Err("setter failed".into())
            })
        }, |index, entry, outcome| {
            report.entries[index] = boot_apply_entry_report(entry, outcome);
        });
        report.finish_execution(executed);
        assert_eq!((reads.get(), writes.get()), (1, 1));
        assert!(report.is_terminal());
        assert!(!report.ok);
    }

    #[test]
    fn boot_apply_report_keeps_legacy_fields_and_serializes_only_diagnostic_metadata() {
        let mut report = BootApplyReport::new(
            BootApplyStatus::PreflightBlocked,
            false,
            "Native boot apply was blocked",
        );
        report.blocker = Some(BootApplyBlocker {
            profile_id: "p1".into(),
            category: "delegate".into(),
            reason: "GPU capabilities are unavailable".into(),
        });
        report.entries.push(BootApplyEntryReport {
            profile_id: "p1".into(),
            status: BootApplyEntryStatus::Blocked,
            category: Some("delegate".into()),
            reason: Some("GPU capabilities are unavailable".into()),
            target_key: None,
            refused_controls: None,
        });

        let serialized = serde_json::to_value(report).unwrap();
        assert_eq!(serialized["ok"], json!(false));
        assert_eq!(serialized["detail"], json!("Native boot apply was blocked"));
        assert!(serialized["at"].as_u64().is_some());
        assert_eq!(serialized["status"], json!("preflight-blocked"));
        assert_eq!(serialized["blocker"]["profileId"], json!("p1"));
        assert_eq!(serialized["blocker"]["category"], json!("delegate"));
        assert_eq!(serialized["entries"][0]["status"], json!("blocked"));
        assert!(serialized.get("settings").is_none());
        assert!(serialized.get("caps").is_none());
        assert!(serialized.get("telemetry").is_none());
        assert!(serialized.get("gpuState").is_none());
        assert!(serialized["entries"][0].get("targetKey").is_none());

        let encoded = wire::encode_json(&serialized).unwrap();
        let decoded = wire::decode(&encoded).unwrap().into_json().unwrap();
        assert_eq!(decoded["ok"], json!(false));
        assert_eq!(decoded["detail"], json!("Native boot apply was blocked"));
        assert_eq!(decoded["at"], serialized["at"]);
        assert_eq!(decoded["blocker"], serialized["blocker"]);
    }

    #[test]
    fn boot_recovery_evidence_serializes_as_camel_case_and_is_omitted_when_absent() {
        let plain = BootApplyReport::new(BootApplyStatus::Disabled, true, "disabled");
        let serialized = serde_json::to_value(&plain).unwrap();
        assert!(serialized.get("recovery").is_none(),
            "a host that ran no recovery must not publish an evidence block");

        let mut report = BootApplyReport::new(BootApplyStatus::Completed, true, "applied");
        report.recovery = Some(BootRecoveryEvidence {
            kind: "tuning-restored".into(),
            target: Some("pci:0x8086:0xe20b".into()),
            outcome: "restored".into(),
            error: None,
            unclean: true,
        });
        let serialized = serde_json::to_value(&report).unwrap();
        assert_eq!(serialized["recovery"]["kind"], json!("tuning-restored"));
        assert_eq!(serialized["recovery"]["target"], json!("pci:0x8086:0xe20b"));
        assert_eq!(serialized["recovery"]["outcome"], json!("restored"));
        assert_eq!(serialized["recovery"]["unclean"], json!(true));
        assert!(serialized["recovery"].get("error").is_none());
        let encoded = wire::encode_json(&serialized).unwrap();
        let decoded = wire::decode(&encoded).unwrap().into_json().unwrap();
        assert_eq!(decoded["recovery"], serialized["recovery"]);
    }

    #[test]
    fn boot_apply_report_query_returns_the_terminal_snapshot() {
        let store = std::sync::Arc::new(BootApplyReportStore::default());
        store.begin();
        assert_eq!(
            store.snapshot().unwrap().status,
            BootApplyStatus::Starting,
            "a begun report must be observable before command handling begins"
        );

        let waiting_store = store.clone();
        let (sent, received) = std::sync::mpsc::sync_channel(1);
        let waiter = std::thread::spawn(move || {
            sent.send(waiting_store.wait_for_terminal()).unwrap();
        });

        store.set(BootApplyReport::new(
            BootApplyStatus::Completed,
            true,
            "Applied 1 active profile(s)",
        ));
        let report = received.recv().unwrap().unwrap();
        waiter.join().unwrap();
        assert_eq!(report.status, BootApplyStatus::Completed);
        assert_eq!(report.detail, "Applied 1 active profile(s)");
    }

    /// TWIN: `test/voltage-not-restored.test.js` pins this same literal on the
    /// JS side. Packaged builds are Electron-free, so the native `detail` is
    /// the only boot surface in the product; it must say exactly what the
    /// renderer toast says. Change one, change both.
    const NOT_RESTORED_STRONG: &str = "Voltage offset is currently 0 mV (stock); the profile's -100 mV was not restored. The driver did not accept the write. Refresh, then apply again.";

    #[test]
    fn the_native_boot_detail_carries_the_identical_not_restored_clause() {
        let entry = json!({
            "ok": false, "stateMayHaveChanged": true, "igclOffsetCleared": true,
            "sysmanContext": {"requestedOffsetV": -0.1, "scale": 1000.0, "baselineOffsetNative": 0.0},
        });
        assert_eq!(voltage_not_restored_clause(&entry).as_deref(), Some(NOT_RESTORED_STRONG));
        // The clause reaches the persisted detail through the entry reason.
        let outcome = HostApplyOutcome::Refused {
            reason: "zesFrequencyOcSetVoltageTarget failed".into(),
            per_control: json!({"gpuVoltOffsetV": entry}),
            kind: HostRefusalKind::Driver,
        };
        let prepared = HostApplyBatchPrepared { profile_id: "p1".into(), outcome };
        let mut report = BootApplyReport::new(BootApplyStatus::Applying, false, "");
        report.entries.push(boot_apply_entry_report(&prepared, &prepared.outcome));
        report.finish_execution(true);
        assert_eq!(report.status, BootApplyStatus::Failed);
        assert_eq!(report.detail.matches(NOT_RESTORED_STRONG).count(), 1, "detail: {}", report.detail);
        assert!(report.detail.ends_with(NOT_RESTORED_STRONG), "detail: {}", report.detail);
        // IGCL cleared alone stays the weak sentence here too: the JS rule and
        // this helper must never drift apart.
        let weak = json!({"ok": false, "stateMayHaveChanged": true,
            "igclOffsetCleared": true, "sysmanContext": {"requestedOffsetV": -0.1}});
        assert_eq!(voltage_not_restored_clause(&weak).as_deref(), Some(
            "The voltage offset may now be 0 mV instead of the profile's -100 mV. Refresh before another apply."));
        // No sentence without voltage evidence.
        assert_eq!(voltage_not_restored_clause(&json!({"ok": false})), None);
    }
}
