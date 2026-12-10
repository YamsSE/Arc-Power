//! Durable Auto-OC sweep journal. The journal is written before every live
//! apply so a crash can never leave an unrecorded offset on the GPU. A
//! malformed journal fails closed (reported as pending) and is never
//! overwritten by validation.

use super::{
    auto_oc::{
        journal_pending, manual_zero_stock_lease, recovery_action, validate_journal,
        validate_journal_vf_curve, Journal, LiveRecoveryState, RecoveryAction,
    },
    platform_context,
    sidecar_file::{Sidecar, SidecarFile},
    tuning_recovery::{self, RecoveryHardware, RecoveryTarget, StockVerdict},
    vf_curve::VfCurvePoint,
};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{Mutex, MutexGuard},
};

/// Durable journal with one in-process mutex around every read/decide/write.
///
/// The sidecar has its own file lock, but a decision such as "is a manual
/// lease pending?" must be atomic with the write that depends on it. Holding
/// this store mutex across the read and the write makes claim/validate/clear
/// single-transaction operations for every writer in this process (the
/// renderer sweep and the revert finalizer share the one store).
pub struct AutoOcJournalStore { file: SidecarFile, lock: Mutex<()> }

/// Which pending manual record a revert plan (or a sweep start) may adopt.
///
/// Every variant adopts ONLY a pending same-device `stage:"manual"` record
/// whose tuple is the zero/None manual-apply shape: the record a Tuning-page
/// apply writes before its setter. A pending sweep, another device or a
/// manual record that records a real tuple is never adopted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManualLeaseAdoption {
    /// Never adopt; any pending record refuses the claim.
    None,
    /// A stock revert (or a sweep-start stock resolution) adopts the
    /// same device's zero/None manual-apply lease.
    Stock,
    /// An LKG revert adopts the same device's zero/None manual-apply
    /// lease: the finalizer writes the LKG tuple and completes the
    /// adopted record afterwards.
    Lkg,
}

impl AutoOcJournalStore {
    pub fn new(root: PathBuf) -> Result<Self, String> {
        Ok(Self { file: SidecarFile::new(root, Sidecar::AutoOc)?, lock: Mutex::new(()) })
    }

    fn guard(&self) -> Result<MutexGuard<'_, ()>, String> {
        self.lock.lock().map_err(|_| "Auto-OC journal lock was poisoned".into())
    }

    fn parse(value: Value) -> Result<Journal, String> {
        let journal: Journal = serde_json::from_value(value)
            .map_err(|error| format!("Invalid Auto-OC journal: {error}"))?;
        validate_journal(&journal)?;
        Ok(journal)
    }

    fn read_locked(&self) -> Result<Option<Journal>, String> {
        #[cfg(test)]
        if FAIL_NEXT_JOURNAL_READ.with(|fail| fail.replace(false)) {
            return Err("the Auto-OC journal could not be read (injected)".into());
        }
        let Some(value) = self.file.read()? else { return Ok(None); };
        Self::parse(value).map(Some)
    }

    fn write_locked(&self, journal: &Journal) -> Result<Value, String> {
        let written = serde_json::to_value(journal).map_err(|error| error.to_string())?;
        self.file.transaction(|_| Ok((written.clone(), ())))?;
        Ok(written)
    }

    pub fn read(&self) -> Result<Option<Journal>, String> {
        let _guard = self.guard()?;
        self.read_locked()
    }

    pub fn get(&self) -> Result<Value, String> {
        let _guard = self.guard()?;
        match self.read_locked()? {
            Some(journal) => serde_json::to_value(journal).map_err(|error| error.to_string()),
            None => Ok(Value::Null),
        }
    }

    /// Write a journal record. A pending MANUAL lease is owned by the revert
    /// finalizer: an unrelated writer (a sweep) is refused instead of
    /// overwriting the only evidence that a stock reset is pending.
    pub fn write(&self, value: &Value) -> Result<Value, String> {
        let _guard = self.guard()?;
        let incoming = Self::parse(value.clone())?;
        // Manual leases are HOST-OWNED: creation and transitions use
        // `write_manual_lease` / `complete_manual_lease`. The generic path is
        // safe for sweeps only; matching identifiers do not prove ownership.
        if incoming.stage.as_deref() == Some("manual") {
            return Err("manual tuning-revert leases can only be written by the host lease API".into());
        }
        if let Some(current) = self.read_locked()? {
            if current.stage.as_deref() == Some("manual") && journal_pending(&current) {
                return Err("the manual tuning-revert lease is pending; an unrelated journal write was refused".into());
            }
        }
        self.write_locked(&incoming)
    }

    /// Atomically claim the manual lease. Returns `Err` when ANY pending
    /// record already exists, so a sweep's crash evidence is never replaced.
    pub fn write_manual_lease(&self, value: &Value) -> Result<Value, String> {
        let _guard = self.guard()?;
        let incoming = Self::parse(value.clone())?;
        if incoming.stage.as_deref() != Some("manual") {
            return Err("the tuning-revert lease must use the manual stage".into());
        }
        if let Some(current) = self.read_locked()? {
            if journal_pending(&current) {
                return Err("an Auto-OC journal is already pending; the revert lease was not written".into());
            }
        }
        self.write_locked(&incoming)
    }

    /// Claim the manual lease for a revert, ADOPTING an already-pending
    /// manual-apply lease that already targets the same device instead of
    /// refusing it.
    ///
    /// A Tuning-page apply writes the same zero/None stock lease the revert
    /// finalizer wants. Replacing it (clear-then-write) would open a crash
    /// window with no durable evidence, so the read and the decision happen
    /// under the SAME store lock: a matching record is adopted without a
    /// write, and anything else is refused. Adoption is allowed only for a
    /// same-device zero/None manual-apply record; the device match is the
    /// caller's CANONICAL identity proof, so an alias spelling of one adapter
    /// is the same device.
    ///
    /// Returns the identity of the record this caller now owns, which may be
    /// an older run id than the caller's plan.
    pub fn adopt_or_claim_manual_lease(
        &self,
        value: &Value,
        device_key: &str,
        adoption: ManualLeaseAdoption,
        same_device: &dyn Fn(&str, &str) -> bool,
    ) -> Result<(String, String), String> {
        let _guard = self.guard()?;
        let incoming = Self::parse(value.clone())?;
        if incoming.stage.as_deref() != Some("manual") {
            return Err("the tuning-revert lease must use the manual stage".into());
        }
        if incoming.device_key != device_key {
            return Err("the tuning-revert lease must target the plan's device".into());
        }
        if let Some(current) = self.read_locked()? {
            if journal_pending(&current) {
                let adoptable = adoption != ManualLeaseAdoption::None
                    && current.stage.as_deref() == Some("manual")
                    && manual_zero_stock_lease(&current)
                    && same_device(device_key, &current.device_key);
                if !adoptable {
                    return Err("an Auto-OC journal is already pending; the revert lease was not written".into());
                }
                // Adopt the durable record exactly as it is: no write, so no
                // moment exists where the pending evidence is gone.
                return Ok((current.run_id, current.device_key));
            }
        }
        self.write_locked(&incoming)?;
        Ok((incoming.run_id, incoming.device_key))
    }

    /// Claim the manual-apply lease for a supervised Tuning-page write,
    /// SUPERSEDING a leftover same-device manual lease.
    ///
    /// A finished revert that could not be verified keeps its lease for boot
    /// recovery - that evidence is correct - but it also used to refuse the NEXT
    /// supervised apply forever ("an Auto-OC journal is already pending"), so a
    /// user who re-applied tuning after a failed revert was silently left
    /// unsupervised. The replacement is safe because the incoming record is the
    /// same device's zero/None stock lease: the durable evidence never
    /// disappears (one atomic write, never clear-then-write), the end state a
    /// crash would restore is the safe one, and a pending sweep or another
    /// adapter still refuses outright. A revert that is still writing is
    /// refused before this call by the write fence, so no mid-revert lease is
    /// replaced under its owner.
    pub fn supersede_manual_lease(&self, value: &Value, device_key: &str,
        same_device: &dyn Fn(&str, &str) -> bool) -> Result<(String, String), String> {
        let _guard = self.guard()?;
        let incoming = Self::parse(value.clone())?;
        if incoming.stage.as_deref() != Some("manual") {
            return Err("the manual-apply lease must use the manual stage".into());
        }
        if incoming.device_key != device_key {
            return Err("the manual-apply lease must target the applying device".into());
        }
        if let Some(current) = self.read_locked()? {
            if journal_pending(&current)
                && !(current.stage.as_deref() == Some("manual")
                    && same_device(device_key, &current.device_key)) {
                return Err(
                    "an Auto-OC journal is already pending; the manual-apply lease was not written"
                        .into());
            }
        }
        self.write_locked(&incoming)?;
        Ok((incoming.run_id, incoming.device_key))
    }

    /// Mark the SAME manual lease completed, then remove it. Identity is
    /// revalidated under the store lock so a competing lease cannot be
    /// completed or removed by this caller.
    pub fn complete_manual_lease(&self, run_id: &str, device_key: &str) -> Result<(), String> {
        let _guard = self.guard()?;
        let Some(mut journal) = self.read_locked()? else { return Ok(()); };
        if journal.stage.as_deref() != Some("manual")
            || journal.run_id != run_id || journal.device_key != device_key {
            return Err("the manual tuning-revert lease belongs to another run or device".into());
        }
        match journal.phase.as_str() {
            // Only the unchanged pending lease may transition to completed.
            "applying" => {
                journal.phase = "completed".into();
                journal.updated_at = platform_context::clock_snapshot()
                    .map(|clock| clock.now_iso)
                    .unwrap_or_else(|_| "1970-01-01T00:00:00.000Z".into());
                self.write_locked(&journal)?;
            }
            // A previous complete whose removal failed may be removed again.
            "completed" => {}
            _ => return Err("the manual tuning-revert lease is not pending".into()),
        }
        #[cfg(test)]
        if FAIL_NEXT_MANUAL_REMOVE.with(|fail| fail.replace(false)) {
            return Err("the manual tuning-revert lease could not be removed (injected)".into());
        }
        self.file.remove()
    }

    /// Remove the exact journal the caller recovered. A sweep replaced by a
    /// different record between the read and this call is left alone.
    pub fn clear_if_matches(&self, expected: &Journal) -> Result<(), String> {
        let _guard = self.guard()?;
        let Some(current) = self.read_locked()? else { return Ok(()); };
        if current.stage.as_deref() == Some("manual") && journal_pending(&current) {
            return Err("the manual tuning-revert lease is pending; it can only be completed by its owner".into());
        }
        if !same_journal_record(expected, &current) {
            return Err("the journal changed before it could be cleared".into());
        }
        self.file.remove()
    }

    /// Remove a journal that is not a pending manual lease. A pending manual
    /// lease belongs to the revert finalizer and can only be completed by
    /// `complete_manual_lease`.
    pub fn clear(&self) -> Result<(), String> {
        let _guard = self.guard()?;
        if let Some(current) = self.read_locked()? {
            if current.stage.as_deref() == Some("manual") && journal_pending(&current) {
                return Err("the manual tuning-revert lease is pending; it can only be completed by its owner".into());
            }
        }
        self.file.remove()
    }

    /// Fail closed: an unreadable document is treated as pending so the boot
    /// profile apply is skipped.
    pub fn pending(&self) -> bool {
        let Ok(_guard) = self.guard() else { return true; };
        match self.read_locked() {
            Ok(Some(journal)) => journal_pending(&journal),
            Ok(None) => false,
            Err(_) => true,
        }
    }
}

#[cfg(test)]
thread_local! {
    static FAIL_NEXT_MANUAL_REMOVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FAIL_NEXT_JOURNAL_READ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn fail_next_manual_lease_remove() {
    FAIL_NEXT_MANUAL_REMOVE.with(|fail| fail.set(true));
}

/// Make the next store read fail, so the fail-closed path can be proven to
/// take no GPU IO.
#[cfg(test)]
pub(crate) fn fail_next_journal_read() {
    FAIL_NEXT_JOURNAL_READ.with(|fail| fail.set(true));
}

/// What the store currently holds, inspected ONCE before any recovery.
///
/// An unreadable document carries its own error so the caller reports why it
/// refused, and the record itself is never guessed at. `Exact` is the record
/// the caller must later hand back to `reconcile_pending_journal_checked`;
/// whether it is pending is a separate question (`journal_pending`).
#[derive(Clone, Debug, PartialEq)]
pub enum PendingJournal {
    None,
    Exact(Journal),
    Unreadable(String),
}

/// Read the journal once and classify it. Never writes and never touches the
/// GPU: a caller may report the result without any recovery IO.
pub fn inspect_pending(store: &AutoOcJournalStore) -> PendingJournal {
    match store.read() {
        Ok(Some(journal)) => PendingJournal::Exact(journal),
        Ok(None) => PendingJournal::None,
        Err(error) => PendingJournal::Unreadable(error),
    }
}

/// Who is allowed to consume a pending record. A manual tuning-revert lease is
/// owned by the revert finalizer while the process is alive, so only a clean
/// BOOT or SHUTDOWN may consume it; a renderer-fault recovery, an interactive
/// reset and a run revert leave it for the owner that can still act on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryAuthority { Boot, Shutdown, NonBoot }

impl RecoveryAuthority {
    /// Boot and a clean shutdown may consume any record; any other recovery
    /// must never touch a manual lease.
    pub fn may_consume(&self, journal: &Journal) -> bool {
        matches!(self, RecoveryAuthority::Boot | RecoveryAuthority::Shutdown)
            || journal.stage.as_deref() != Some("manual")
    }
}

/// The live tuple a recovery decision is made against, owned so it can cross
/// a read/apply/read sequence without borrowing the driver.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OwnedLiveRecovery {
    pub core_offset_mhz: Option<i64>,
    pub power_limit_raw: Option<f64>,
    pub volt_offset_raw: Option<f64>,
    pub vram_freq_offset_mhz: Option<f64>,
    pub vf_curve: Option<Vec<VfCurvePoint>>,
}

impl OwnedLiveRecovery {
    pub fn view(&self) -> LiveRecoveryState<'_> {
        LiveRecoveryState {
            core_offset_mhz: self.core_offset_mhz,
            power_limit_raw: self.power_limit_raw,
            volt_offset_raw: self.volt_offset_raw,
            vram_freq_offset_mhz: self.vram_freq_offset_mhz,
            vf_curve: self.vf_curve.as_deref(),
        }
    }
}

/// The IO a journal recovery needs. Split from the driver so the decision and
/// the verify-then-clear order are testable without hardware.
pub trait JournalRecoveryIo {
    fn read_live(&self, journal: &Journal) -> Result<OwnedLiveRecovery, String>;
    fn apply_restore(&self, journal: &Journal) -> Result<(), String>;
    /// The identity-conditional removal. A manual lease must be completed by
    /// its own run/device identity, never by whichever record happens to be
    /// on disk when a clear arrives.
    fn clear(&self, journal: &Journal) -> Result<(), String>;
    /// For the zero/None manual-stock lease, whether the FULL supported
    /// default set (core, PL, voltage, VRAM, curve, fan/temp) is live.
    /// `Ok(None)` means this host cannot prove it and must restore.
    fn whole_stock_matches(&self, _journal: &Journal) -> Result<Option<bool>, String> { Ok(None) }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalRecoveryOutcome {
    NoJournal,
    AlreadyStock,
    Restored,
    Failed(String),
}

impl JournalRecoveryOutcome {
    /// The one-line code written to `exit.log`/the boot report.
    pub fn code(&self) -> String {
        match self {
            JournalRecoveryOutcome::NoJournal => "no-journal".into(),
            JournalRecoveryOutcome::AlreadyStock => "already-stock".into(),
            JournalRecoveryOutcome::Restored => "restored".into(),
            JournalRecoveryOutcome::Failed(error) => format!("failed: {error}"),
        }
    }
}

/// Restore the pre-sweep tuple the journal carries, in the control units the
/// apply channel uses (the journal stores the values the same reads returned).
/// The voltage is the RAW control value, which is exactly what `apply-settings`
/// takes for `gpuVoltOffsetV` — never convert it here.
pub fn journal_restore_settings(journal: &Journal) -> Value {
    let mut settings = serde_json::Map::new();
    if let Some(value) = journal.stock_power_limit { settings.insert("powerLimitW".into(), json!(value)); }
    if let Some(value) = journal.stock_temp_limit { settings.insert("tempLimitC".into(), json!(value)); }
    if let Some(value) = journal.stock_fan_mode.as_ref() { settings.insert("fanMode".into(), json!(value)); }
    if let Some(value) = journal.stock_freq_offset_mhz { settings.insert("gpuFreqOffsetMhz".into(), json!(value)); }
    if let Some(value) = journal.stock_volt_offset_raw { settings.insert("gpuVoltOffsetV".into(), json!(value)); }
    if let Some(value) = journal.stock_vram_freq_offset { settings.insert("vramFreqOffsetGts".into(), json!(value)); }
    // A sweep record restores its verified target; a manual lease restores
    // the curve it recorded (and falls back to it when no sweep block exists).
    let curve = journal.vf.as_ref().map(|vf| &vf.restore_curve)
        .or(journal.stock_vf_curve.as_ref());
    if let Some(curve) = curve {
        settings.insert("vfCurve".into(), serde_json::to_value(curve).unwrap_or(Value::Null));
    }
    Value::Object(settings)
}

/// The durable zero/None manual-apply lease a Tuning-page apply writes
/// before its setter and a sweep-start resolution adopts.
pub fn stock_manual_lease_document(run_id: &str, device_key: &str) -> Value {
    let now = platform_context::clock_snapshot()
        .map(|clock| clock.now_iso)
        .unwrap_or_else(|_| "1970-01-01T00:00:00.000Z".into());
    json!({
        "schemaVersion": 2,
        "runId": run_id,
        "deviceKey": device_key,
        "phase": "applying",
        "attempt": 0,
        "targetMhz": 0,
        "lastVerifiedMhz": 0,
        "stage": "manual",
        "stockFreqOffsetMhz": 0.0,
        "startedAt": now,
        "updatedAt": now,
    })
}

/// Replace a sweep record's pre-sweep restore target with the STOCK tuple read
/// after a stale manual lease was resolved.
///
/// The renderer builds its record from the tuning that was live before its
/// capture; after a recovery owner returned the card to stock that tuple may
/// be the unverified manual tuning. A crash during the sweep must restore
/// stock, so only the restore fields are replaced - the sweep's own progress
/// fields (stage/phase/target/attempt/VF point) stay untouched.
pub fn retarget_sweep_restore_to_stock(record: &mut Value, stock: &Value) -> Result<(), String> {
    let map = record.as_object_mut()
        .ok_or("the Auto-OC sweep journal must be an object")?;
    let number = |key: &str| stock.get(key).and_then(Value::as_f64).filter(|value| value.is_finite());
    let put = |map: &mut serde_json::Map<String, Value>, key: &str, value: Option<f64>| {
        map.insert(key.into(), value.map_or(Value::Null, |number| json!(number)));
    };
    put(map, "stockPowerLimit", number("powerLimitW"));
    put(map, "stockVoltOffsetRaw", number("gpuVoltOffsetV"));
    put(map, "stockFreqOffsetMhz", number("gpuFreqOffsetMhz"));
    put(map, "stockVramFreqOffset", number("vramFreqOffsetGts"));
    put(map, "stockTempLimit", number("tempLimitC"));
    let fan = stock.get("fanMode").and_then(Value::as_str)
        .map_or(Value::Null, |mode| json!(mode));
    map.insert("stockFanMode".into(), fan);
    // A schema-v2 sweep carries the curve a crash restores inside its VF
    // block. It must be the post-revert stock curve, never the unverified one.
    if map.get("schemaVersion").and_then(Value::as_u64) == Some(2) {
        if let Some(vf) = map.get_mut("vf").and_then(Value::as_object_mut) {
            let curve = stock.get("vfCurve").filter(|value| !value.is_null())
                .ok_or("the stock VF curve could not be read for the sweep journal")?;
            let points: Vec<VfCurvePoint> = serde_json::from_value(curve.clone())
                .map_err(|error| format!("invalid stock VF curve: {error}"))?;
            validate_journal_vf_curve(&points, "stock")?;
            vf.insert("stockCurve".into(), curve.clone());
            vf.insert("restoreCurve".into(), curve.clone());
        }
    }
    Ok(())
}

/// Write a sweep journal record, first resolving a stale SAME-DEVICE manual
/// apply lease that would otherwise refuse the write forever.
///
/// Only the pending zero/None `stage:"manual"` manual-apply record is
/// resolved. The card is returned to stock through the identity-bound
/// hardware seam, the adopted record is completed, and the sweep's restore
/// target is rewritten to THAT stock tuple before the journal is written. Any
/// other pending record (another device, a sweep, a manual lease that records
/// a tuple) is left for the store's existing loud refusal.
pub fn write_sweep_journal(
    store: &AutoOcJournalStore,
    hardware: &dyn RecoveryHardware,
    record: &Value,
    resolution_run_id: &str,
) -> Result<Value, String> {
    let stage = record.get("stage").and_then(Value::as_str).unwrap_or("");
    let device_key = record.get("deviceKey").and_then(Value::as_str).unwrap_or("");
    if stage == "manual" || device_key.is_empty() {
        return store.write(record);
    }
    match resolve_manual_lease_for_sweep(store, hardware, device_key, resolution_run_id)? {
        Some(stock) => {
            let mut retargeted = record.clone();
            retarget_sweep_restore_to_stock(&mut retargeted, &stock)?;
            store.write(&retargeted)
        }
        None => store.write(record),
    }
}

/// Adopt + verify + complete a stale same-device manual-apply lease, returning
/// the stock tuple read after the proven restore.
fn resolve_manual_lease_for_sweep(
    store: &AutoOcJournalStore,
    hardware: &dyn RecoveryHardware,
    device_key: &str,
    resolution_run_id: &str,
) -> Result<Option<Value>, String> {
    let Some(current) = store.read()? else { return Ok(None); };
    if !journal_pending(&current)
        || current.stage.as_deref() != Some("manual")
        || !manual_zero_stock_lease(&current) {
        return Ok(None);
    }
    let rows = hardware.inventory()?;
    if !tuning_recovery::same_physical_device_in(&rows, &current.device_key, device_key) {
        return Ok(None);
    }
    let target = RecoveryTarget::resolve_in(&rows, device_key)
        .map_err(|error| format!("the sweep's GPU cannot be bound: {error}"))?;
    // Adopt the pending record's identity. Nothing is rewritten, so a crash
    // here still leaves the manual stock lease as the boot target.
    let document = stock_manual_lease_document(resolution_run_id, target.device_key());
    let same_device = |plan: &str, record: &str| {
        tuning_recovery::same_physical_device_in(&rows, plan, record)
    };
    let claim = store.adopt_or_claim_manual_lease(
        &document, target.device_key(), ManualLeaseAdoption::Stock, &same_device)?;
    // Identity-bound, driver-proven stock restore. A failure keeps the adopted
    // record pending (adoption wrote nothing), so boot still restores stock.
    if tuning_recovery::restore_stock(hardware, &target)? != StockVerdict::Stock {
        return Err("the manual tuning could not be proven stock; the sweep was not started".into());
    }
    let stock = hardware.read_state(&target)?;
    store.complete_manual_lease(&claim.0, &claim.1)?;
    Ok(Some(stock))
}

fn same_journal_record(expected: &Journal, current: &Journal) -> bool {
    expected.run_id == current.run_id
        && expected.device_key == current.device_key
        && expected.stage == current.stage
        && expected.phase == current.phase
}

/// Reconcile ONLY the exact record the caller inspected, and only when the
/// caller's authority owns it.
///
/// The order is the safety contract, and it is why a failed first read performs
/// zero GPU IO:
/// 1. re-read the store; unreadable fails closed and absent is `NoJournal`;
/// 2. the record must still be the SAME identity the caller inspected, so a
///    sweep replaced by a newly claimed manual lease is never consumed by the
///    wrong path;
/// 3. only an authority that owns the record may consume it, so a renderer
///    fault, an interactive reset and a run revert leave a manual lease for
///    boot or clean shutdown;
/// 4. only then is any `io.*` call made.
///
/// A failed restore keeps the journal so the boot gate stays closed.
pub fn reconcile_pending_journal_checked(
    store: &AutoOcJournalStore,
    io: &dyn JournalRecoveryIo,
    expected: &Journal,
    authority: RecoveryAuthority,
) -> JournalRecoveryOutcome {
    let journal = match store.read() {
        Ok(Some(journal)) => journal,
        Ok(None) => return JournalRecoveryOutcome::NoJournal,
        Err(error) => return JournalRecoveryOutcome::Failed(format!("the journal is unreadable: {error}")),
    };
    if !journal_pending(&journal) { return JournalRecoveryOutcome::NoJournal; }
    if !same_journal_record(expected, &journal) {
        return JournalRecoveryOutcome::Failed(
            "the journal changed before recovery; no action was taken".into());
    }
    if !authority.may_consume(&journal) {
        return JournalRecoveryOutcome::Failed(
            "the manual tuning-revert lease belongs to the boot recovery".into());
    }
    let stock_lease = manual_zero_stock_lease(&journal);
    let action = if stock_lease {
        // The zero/None lease cannot prove PL/VRAM/curve/fan from its scalar
        // tuple. Ask the host for the full supported default set; an
        // unprovable host restores rather than clearing evidence.
        match io.whole_stock_matches(&journal) {
            Ok(Some(true)) => RecoveryAction::Clear,
            Ok(Some(false)) | Ok(None) => RecoveryAction::RestoreStock,
            Err(error) => return JournalRecoveryOutcome::Failed(
                format!("the stock tuple could not be verified: {error}")),
        }
    } else {
        let live = match io.read_live(&journal) {
            Ok(live) => live,
            Err(error) => return JournalRecoveryOutcome::Failed(error),
        };
        recovery_action(Some(&journal), &live.view())
    };
    match action {
        RecoveryAction::Clear => match io.clear(&journal) {
            Ok(()) => JournalRecoveryOutcome::AlreadyStock,
            Err(error) => return JournalRecoveryOutcome::Failed(format!("the journal could not be cleared: {error}")),
        },
        RecoveryAction::RestoreStock => {
            if let Err(error) = io.apply_restore(&journal) {
                return JournalRecoveryOutcome::Failed(error);
            }
            if stock_lease {
                match io.whole_stock_matches(&journal) {
                    Ok(Some(true)) => {}
                    Ok(Some(false)) => return JournalRecoveryOutcome::Failed(
                        "the stock reset read-back is not the device default".into()),
                    Ok(None) => return JournalRecoveryOutcome::Failed(
                        "the stock reset could not be verified against the device defaults".into()),
                    Err(error) => return JournalRecoveryOutcome::Failed(
                        format!("the stock reset could not be verified: {error}")),
                }
            } else {
                let after = match io.read_live(&journal) {
                    Ok(after) => after,
                    Err(error) => return JournalRecoveryOutcome::Failed(format!("the restore could not be verified: {error}")),
                };
                if recovery_action(Some(&journal), &after.view()) != RecoveryAction::Clear {
                    return JournalRecoveryOutcome::Failed(
                        "the restore read-back does not match the pre-sweep tuple".into());
                }
            }
            match io.clear(&journal) {
                Ok(()) => JournalRecoveryOutcome::Restored,
                Err(error) => return JournalRecoveryOutcome::Failed(format!("the restored journal could not be cleared: {error}")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, path::PathBuf, sync::{Arc, Barrier}};

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("arc-auto-oc-journal-{:032x}", rand::random::<u128>()));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            if self.0.parent() == Some(std::env::temp_dir().as_path()) { let _ = fs::remove_dir_all(&self.0); }
        }
    }

    fn record(phase: &str) -> Value {
        json!({
            "schemaVersion": 1, "runId": "auto-oc-1", "deviceKey": "pci:0x8086:0xe20b",
            "phase": phase, "attempt": 2, "targetMhz": 50, "lastVerifiedMhz": 25,
            "stockPowerLimit": 100.0, "stockTempLimit": 90.0, "stockFanMode": "auto",
            "startedAt": "2026-11-30T00:00:00Z", "updatedAt": "2026-11-30T00:01:00Z"
        })
    }

    fn vf_record(phase: &str) -> Value {
        let curve = || json!([
            {"voltageV": 0.7, "freqMhz": 1200},
            {"voltageV": 0.9, "freqMhz": 2800},
            {"voltageV": 1.0, "freqMhz": 2800}
        ]);
        json!({
            "schemaVersion": 2, "runId": "auto-oc-vf", "deviceKey": "pci:0x8086:0xe20b",
            "phase": phase, "attempt": 1, "targetMhz": 0, "lastVerifiedMhz": 0,
            "stockPowerLimit": 100.0, "stockTempLimit": 90.0, "stockFanMode": "auto",
            "startedAt": "2026-12-01T00:00:00Z", "updatedAt": "2026-12-01T00:01:00Z",
            "stage": "vf", "target": 0.9,
            "stockVoltOffsetRaw": 0.0, "stockFreqOffsetMhz": 0.0,
            "vf": {
                "pointIndex": 1, "pointVoltageV": 0.9, "targetFreqMhz": 2800.0,
                "voltageTrialMv": 10, "step": 2,
                "stockCurve": curve(),
                "restoreCurve": curve(),
                "verifiedCurve": [
                    {"voltageV": 0.71, "freqMhz": 1200},
                    {"voltageV": 0.91, "freqMhz": 2800},
                    {"voltageV": 1.01, "freqMhz": 2800}
                ]
            }
        })
    }

    struct FakeIo<'a> {
        live: std::cell::RefCell<OwnedLiveRecovery>,
        apply_fails: bool,
        verify_matches: bool,
        whole_stock: std::cell::Cell<Option<bool>>,
        applies: std::cell::Cell<usize>,
        clears: std::cell::Cell<usize>,
        /// The real store, so "cleared" means the journal is actually gone.
        store: Option<&'a AutoOcJournalStore>,
    }

    impl<'a> FakeIo<'a> {
        fn new(live: OwnedLiveRecovery) -> Self {
            Self { live: std::cell::RefCell::new(live), apply_fails: false, verify_matches: true,
                whole_stock: std::cell::Cell::new(Some(true)),
                applies: std::cell::Cell::new(0), clears: std::cell::Cell::new(0), store: None }
        }
        fn for_store(live: OwnedLiveRecovery, store: &'a AutoOcJournalStore) -> Self {
            Self { store: Some(store), ..Self::new(live) }
        }
    }

    impl JournalRecoveryIo for FakeIo<'_> {
        fn read_live(&self, _journal: &Journal) -> Result<OwnedLiveRecovery, String> {
            Ok(self.live.borrow().clone())
        }
        fn apply_restore(&self, journal: &Journal) -> Result<(), String> {
            self.applies.set(self.applies.get() + 1);
            if self.apply_fails { return Err("the driver refused the restore".into()); }
            self.whole_stock.set(Some(self.verify_matches));
            if self.verify_matches {
                *self.live.borrow_mut() = OwnedLiveRecovery {
                    core_offset_mhz: journal.stock_freq_offset_mhz.map(|value| value as i64),
                    power_limit_raw: journal.stock_power_limit,
                    volt_offset_raw: journal.stock_volt_offset_raw,
                    vram_freq_offset_mhz: journal.stock_vram_freq_offset,
                    vf_curve: journal.vf.as_ref().map(|vf| vf.restore_curve.clone())
                        .or(journal.stock_vf_curve.clone()),
                };
            }
            Ok(())
        }
        fn clear(&self, journal: &Journal) -> Result<(), String> {
            self.clears.set(self.clears.get() + 1);
            match self.store {
                Some(store) if journal.stage.as_deref() == Some("manual") =>
                    store.complete_manual_lease(&journal.run_id, &journal.device_key),
                Some(store) => store.clear(),
                None => Ok(()),
            }
        }
        fn whole_stock_matches(&self, _journal: &Journal) -> Result<Option<bool>, String> {
            Ok(self.whole_stock.get())
        }
    }

    fn staged(store: &AutoOcJournalStore) {
        let mut value = record("applying");
        value["stage"] = json!("core");
        value["stockVoltOffsetRaw"] = json!(0.0);
        value["stockFreqOffsetMhz"] = json!(0.0);
        store.write(&value).unwrap();
    }

    fn changed_live() -> OwnedLiveRecovery {
        OwnedLiveRecovery {
            core_offset_mhz: Some(25), power_limit_raw: Some(100.0),
            volt_offset_raw: Some(0.0), vram_freq_offset_mhz: None, vf_curve: None,
        }
    }

    fn stock_live() -> OwnedLiveRecovery {
        OwnedLiveRecovery { core_offset_mhz: Some(0), ..changed_live() }
    }

    /// Reconcile the exact record on disk as BOOT recovery (the only authority
    /// that may consume a manual lease).
    fn checked_boot(store: &AutoOcJournalStore, io: &dyn JournalRecoveryIo) -> JournalRecoveryOutcome {
        let expected = store.read().unwrap().unwrap();
        reconcile_pending_journal_checked(store, io, &expected, RecoveryAuthority::Boot)
    }

    /// Counts every IO call, so "zero GPU IO" is observable.
    struct RecordingIo { calls: std::cell::Cell<usize> }

    impl RecordingIo {
        fn new() -> Self { Self { calls: std::cell::Cell::new(0) } }
        fn note(&self) { self.calls.set(self.calls.get() + 1); }
    }

    impl JournalRecoveryIo for RecordingIo {
        fn read_live(&self, _journal: &Journal) -> Result<OwnedLiveRecovery, String> {
            self.note();
            Ok(changed_live())
        }
        fn apply_restore(&self, _journal: &Journal) -> Result<(), String> {
            self.note();
            Ok(())
        }
        fn clear(&self, _journal: &Journal) -> Result<(), String> {
            self.note();
            Ok(())
        }
        fn whole_stock_matches(&self, _journal: &Journal) -> Result<Option<bool>, String> {
            self.note();
            Ok(Some(true))
        }
    }

    #[test]
    fn the_renderer_tdr_override_evidence_round_trips_and_stays_optional() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        // The EXACT payload shape the modal writes after "Proceed anyway":
        // the additive TDR evidence rides the existing journal write.
        let mut payload = record("applying");
        payload["stage"] = json!("core");
        payload["tdrPolicyOverride"] = json!(true);
        payload["tdrPolicy"] = json!({
            "state": "unsafe",
            "code": "tdr-policy-unsafe",
            "rebootPending": false,
            "effective": {"level": 3, "delaySec": 60, "ddiDelaySec": 60},
            "observed": {"level": 3, "delaySec": 60, "ddiDelaySec": 60},
            "reasons": ["TdrDelay=60s (> 5s)"],
            "detail": "TDR policy is unsafe: TdrDelay=60s (> 5s)."
        });
        let written = store.write(&payload).unwrap();
        assert_eq!(written["tdrPolicyOverride"], json!(true));
        assert_eq!(written["tdrPolicy"]["code"], json!("tdr-policy-unsafe"));

        let persisted = store.get().unwrap();
        assert_eq!(persisted["tdrPolicyOverride"], json!(true), "write then read keeps the flag");
        assert_eq!(persisted["tdrPolicy"], payload["tdrPolicy"], "the verdict is persisted verbatim");
        let Journal { tdr_policy_override, tdr_policy, .. } = store.read().unwrap().unwrap();
        assert!(tdr_policy_override);
        assert_eq!(tdr_policy, Some(payload["tdrPolicy"].clone()));

        // A journal written before the gate carries neither field: it still
        // parses, and serializing it back keeps its exact old shape.
        let legacy = record("applying");
        let written = store.write(&legacy).unwrap();
        assert!(written.get("tdrPolicyOverride").is_none(), "a false flag is omitted");
        assert!(written.get("tdrPolicy").is_none(), "an absent verdict is omitted");
        assert_eq!(store.get().unwrap(), written);
    }

    #[test]
    fn a_pending_journal_is_restored_verified_and_cleared() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        staged(&store);
        let io = FakeIo::for_store(changed_live(), &store);
        assert_eq!(checked_boot(&store, &io), JournalRecoveryOutcome::Restored);
        assert_eq!(io.applies.get(), 1, "exactly one restore write");
        assert_eq!(io.clears.get(), 1);
        assert_eq!(store.read().unwrap(), None, "a verified restore clears the journal");
        assert!(!store.pending());
    }

    #[test]
    fn a_failed_restore_keeps_the_journal_and_reports_it() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        staged(&store);
        let mut io = FakeIo::new(changed_live());
        io.apply_fails = true;
        match checked_boot(&store, &io) {
            JournalRecoveryOutcome::Failed(detail) => assert!(detail.contains("refused"), "{detail}"),
            other => panic!("expected a reported failure, got {other:?}"),
        }
        assert_eq!(io.clears.get(), 0, "a failed restore must not clear the journal");
        assert!(store.pending());
    }

    #[test]
    fn a_restore_that_does_not_verify_keeps_the_journal() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        staged(&store);
        let mut io = FakeIo::new(changed_live());
        io.verify_matches = false;
        match checked_boot(&store, &io) {
            JournalRecoveryOutcome::Failed(detail) => assert!(detail.contains("does not match"), "{detail}"),
            other => panic!("expected an unverified restore to fail, got {other:?}"),
        }
        assert_eq!(io.clears.get(), 0);
        assert!(store.pending());
    }

    #[test]
    fn no_journal_takes_no_action() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        // The expectation is required, but an empty store has nothing to
        // reconcile: the exact-record check never falls back to the disk.
        let expected: Journal = serde_json::from_value(record("applying")).unwrap();
        let io = RecordingIo::new();
        assert_eq!(
            reconcile_pending_journal_checked(&store, &io, &expected, RecoveryAuthority::Boot),
            JournalRecoveryOutcome::NoJournal);
        assert_eq!(io.calls.get(), 0);
    }

    #[test]
    fn an_already_stock_tuple_clears_without_a_write() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        staged(&store);
        let io = FakeIo::for_store(stock_live(), &store);
        assert_eq!(checked_boot(&store, &io), JournalRecoveryOutcome::AlreadyStock);
        assert_eq!(io.applies.get(), 0, "a matching tuple is never rewritten");
        assert_eq!(io.clears.get(), 1);
        assert_eq!(store.read().unwrap(), None);
    }

    #[test]
    fn the_restore_patch_round_trips_raw_control_units() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        let mut value = vf_record("applying");
        value["stockVoltOffsetRaw"] = json!(-50.0);
        value["stockFreqOffsetMhz"] = json!(25.0);
        value["stockVramFreqOffset"] = json!(2375.0);
        let journal = store.write(&value).and_then(|_| store.read()).unwrap().unwrap();
        let patch = journal_restore_settings(&journal);
        assert_eq!(patch["powerLimitW"], json!(100.0));
        assert_eq!(patch["gpuVoltOffsetV"], json!(-50.0), "raw millivolts are never converted");
        assert_eq!(patch["gpuFreqOffsetMhz"], json!(25.0));
        assert_eq!(patch["vramFreqOffsetGts"], json!(2375.0));
        assert_eq!(patch["fanMode"], json!("auto"));
        assert_eq!(patch["vfCurve"], serde_json::to_value(&journal.vf.as_ref().unwrap().restore_curve).unwrap());
    }

    #[test]
    fn roundtrip_pending_and_clear() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        assert_eq!(store.get().unwrap(), Value::Null);
        assert!(!store.pending());
        let written = store.write(&record("applying")).unwrap();
        assert_eq!(written["phase"], "applying");
        assert!(store.pending());
        assert_eq!(store.read().unwrap().unwrap().target_mhz, 50);
        store.write(&record("completed")).unwrap();
        assert!(!store.pending());
        store.clear().unwrap();
        assert_eq!(store.get().unwrap(), Value::Null);
        assert!(!temp.0.join("auto-oc-journal.json").exists());
    }

    #[test]
    fn staged_records_persist_the_stage_and_target() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        let mut staged = record("applying");
        staged["stage"] = json!("voltage");
        staged["target"] = json!(-0.05);
        staged["stockVoltOffsetRaw"] = json!(-50.0);
        staged["stockFreqOffsetMhz"] = json!(0.0);
        let written = store.write(&staged).unwrap();
        assert_eq!(written["stage"], "voltage");
        assert_eq!(written["target"], json!(-0.05));
        assert_eq!(written["stockVoltOffsetRaw"], json!(-50.0));
        assert_eq!(written["stockFreqOffsetMhz"], json!(0.0));
        let read = store.read().unwrap().unwrap();
        assert_eq!(read.stage.as_deref(), Some("voltage"));
        assert_eq!(read.target, Some(-0.05));
        assert_eq!(read.stock_volt_offset_raw, Some(-50.0));
        assert_eq!(read.stock_freq_offset_mhz, Some(0.0));
        // The pre-rename spelling (same uncommitted change) still parses.
        let mut legacy = record("applying");
        legacy["stockVoltOffsetV"] = json!(-0.02);
        let legacy_read = store.write(&legacy).and_then(|_| store.read()).unwrap().unwrap();
        assert_eq!(legacy_read.stock_volt_offset_raw, Some(-0.02));
        // Legacy records (no stage fields) keep working and validate.
        store.write(&record("completed")).unwrap();
        assert!(!store.pending());
        let legacy = store.read().unwrap().unwrap();
        assert_eq!(legacy.stage, None);
        assert_eq!(legacy.target, None);
    }

    #[test]
    fn v2_records_round_trip_and_corrupt_v2_fails_closed() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        let written = store.write(&vf_record("soaking")).unwrap();
        assert_eq!(written["schemaVersion"], json!(2));
        assert_eq!(written["vf"]["pointIndex"], json!(1));
        assert_eq!(written["vf"]["stockCurve"][1]["freqMhz"], json!(2800.0));
        assert!(store.pending());
        let read = store.read().unwrap().unwrap();
        assert_eq!(read.schema_version, 2);
        let vf = read.vf.as_ref().unwrap();
        assert_eq!(vf.point_index, 1);
        assert_eq!(vf.restore_curve.len(), 3);
        assert_eq!(vf.verified_curve[2].voltage_v, 1.01);

        store.write(&vf_record("completed")).unwrap();
        assert!(!store.pending());
        store.clear().unwrap();
        assert!(!store.pending());
        assert!(!temp.0.join("auto-oc-journal.json").exists());

        // A future schema is refused and writes nothing.
        let mut future = vf_record("soaking");
        future["schemaVersion"] = json!(3);
        assert!(store.write(&future).is_err());
        assert!(!store.pending());

        // A corrupt v2 curve is pending/fail-closed and is not overwritten by a
        // refused write.
        let path = temp.0.join("auto-oc-journal.json");
        let mut corrupt = vf_record("soaking");
        corrupt["vf"]["restoreCurve"] = json!([{"voltageV": 0.7, "freqMhz": 1200}]);
        fs::write(&path, serde_json::to_vec(&corrupt).unwrap()).unwrap();
        assert!(store.read().is_err());
        assert!(store.pending());
        assert!(store.write(&corrupt).is_err());
        assert!(store.read().is_err());
    }

    #[test]
    fn a_manual_lease_restores_its_stock_curve_without_a_vf_block() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        let curve = json!([
            {"voltageV": 0.7, "freqMhz": 1200.0},
            {"voltageV": 0.9, "freqMhz": 2800.0},
            {"voltageV": 1.0, "freqMhz": 2800.0}
        ]);
        let written = store.write_manual_lease(&json!({
            "schemaVersion": 2, "runId": "run-1", "deviceKey": "pci:0x8086:0xe20b",
            "phase": "applying", "attempt": 0, "targetMhz": 0, "lastVerifiedMhz": 0,
            "stage": "manual", "stockFreqOffsetMhz": 0.0, "stockVfCurve": curve,
            "startedAt": "2026-12-08T00:00:00Z", "updatedAt": "2026-12-08T00:00:01Z"
        })).unwrap();
        assert_eq!(written["stage"], json!("manual"));
        assert!(written.get("vf").is_none());
        let journal = store.read().unwrap().unwrap();
        assert_eq!(journal.stock_vf_curve.as_ref().unwrap().len(), 3);
        let patch = journal_restore_settings(&journal);
        assert_eq!(patch["vfCurve"], json!(curve), "the manual lease's curve is restored");
        assert_eq!(patch["gpuFreqOffsetMhz"], json!(0.0));
        // A lingering applying record is pending; clearing it is the only way
        // to drop the lease, and the store never silently clears it.
        assert!(store.pending());
    }

    #[test]
    fn invalid_or_corrupt_documents_fail_closed_without_overwriting() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        assert!(store.write(&json!({"schemaVersion": 1})).is_err());
        assert!(!temp.0.join("auto-oc-journal.json").exists());
        let path = temp.0.join("auto-oc-journal.json");
        fs::write(&path, b"not json").unwrap();
        assert!(store.get().is_err());
        assert!(store.pending(), "an unreadable journal must block the boot apply");
        assert!(store.write(&record("applying")).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"not json");
    }

    fn manual_stock_record(run_id: &str) -> Value {
        json!({
            "schemaVersion": 2, "runId": run_id, "deviceKey": "pci:0x8086:0xe20b",
            "phase": "applying", "attempt": 0, "targetMhz": 0, "lastVerifiedMhz": 0,
            "stage": "manual", "stockFreqOffsetMhz": 0.0,
            "startedAt": "2026-12-08T00:00:00Z", "updatedAt": "2026-12-08T00:00:01Z"
        })
    }

    #[test]
    fn a_zero_core_non_stock_gpu_restores_instead_of_clearing() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_stock_record("run-1")).unwrap();
        // Core is zero, but the full default set is not: the scalar lease
        // cannot prove PL/VRAM/curve/fan, so boot must restore.
        let io = FakeIo::for_store(stock_live(), &store);
        io.whole_stock.set(Some(false));
        assert_eq!(checked_boot(&store, &io), JournalRecoveryOutcome::Restored);
        assert_eq!(io.applies.get(), 1, "the whole-stock reset ran");
        assert_eq!(io.clears.get(), 1);
        assert!(store.read().unwrap().is_none());
    }

    #[test]
    fn a_zero_core_already_stock_gpu_clears_without_a_write() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_stock_record("run-1")).unwrap();
        let io = FakeIo::for_store(stock_live(), &store);
        assert_eq!(checked_boot(&store, &io), JournalRecoveryOutcome::AlreadyStock);
        assert_eq!(io.applies.get(), 0, "a proven stock tuple is not rewritten");
        assert!(store.read().unwrap().is_none());
    }

    #[test]
    fn an_unverified_whole_stock_restore_keeps_the_manual_lease() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_stock_record("run-1")).unwrap();
        let mut io = FakeIo::for_store(stock_live(), &store);
        io.whole_stock.set(Some(false));
        io.verify_matches = false;
        match checked_boot(&store, &io) {
            JournalRecoveryOutcome::Failed(detail) => assert!(detail.contains("default"), "{detail}"),
            other => panic!("expected a failed full-stock verification, got {other:?}"),
        }
        assert_eq!(io.clears.get(), 0);
        assert!(store.pending());
    }

    #[test]
    fn competing_writers_cannot_replace_or_clear_a_manual_lease() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_stock_record("run-1")).unwrap();
        // A sweep write and a generic clear are refused while the manual lease
        // is pending; another identity cannot complete it.
        assert!(store.write(&record("applying")).is_err());
        assert!(store.clear().is_err());
        assert!(store.complete_manual_lease("run-2", "pci:0x8086:0xe20b").is_err());
        assert!(store.complete_manual_lease("run-1", "pci:0x0000:0x0000").is_err());
        let current = store.read().unwrap().unwrap();
        assert_eq!(current.run_id, "run-1");
        assert_eq!(current.stage.as_deref(), Some("manual"));

        // Concurrent claims: exactly one writer wins the atomic check+write.
        let temp = Temp::new();
        let store = Arc::new(AutoOcJournalStore::new(temp.0.clone()).unwrap());
        let barrier = Arc::new(Barrier::new(2));
        let threads: Vec<_> = ["run-a", "run-b"].into_iter().map(|run_id| {
            let store = store.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                store.write_manual_lease(&manual_stock_record(run_id))
            })
        }).collect();
        let results: Vec<_> = threads.into_iter().map(|thread| thread.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1, "{results:?}");
        let winner = store.read().unwrap().unwrap();
        assert!(winner.run_id == "run-a" || winner.run_id == "run-b");
    }

    #[test]
    fn a_manual_lease_removal_failure_is_surfaced_and_retryable() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_stock_record("run-1")).unwrap();
        fail_next_manual_lease_remove();
        let error = store.complete_manual_lease("run-1", "pci:0x8086:0xe20b").unwrap_err();
        assert!(error.contains("injected"), "{error}");
        let completed = store.read().unwrap().unwrap();
        assert_eq!(completed.phase, "completed", "the lease is marked completed before removal");
        assert!(!store.pending(), "the completed lease no longer blocks the boot gate");
        // A retry completes the removal; no new write is needed.
        store.complete_manual_lease("run-1", "pci:0x8086:0xe20b").unwrap();
        assert!(store.read().unwrap().is_none());
    }

    use super::super::tuning_lkg::{live_matches, LkgEntry};

    const LEGACY_ALIAS: &str = "pci:0x8086:0xe20b";
    const CANONICAL_DEVICE: &str = "pci:0x00008086:0x0000e20b@3:0.0";
    const OTHER_DEVICE: &str = "pci:0x00008086:0x0000e20c@4:0.0";

    fn device_row(id: u64, device: &str, bus: u32, luid: &str) -> Value {
        json!({
            "id": id,
            "name": "Intel Arc B580",
            "deviceKey": format!("pci:0x00008086:{device}@{bus}:0.0"),
            "pciVendorId": "0x00008086",
            "pciDeviceId": device,
            "bdf": {"bus": bus, "device": 0, "function": 0},
            "luid": luid,
        })
    }

    fn device_rows() -> Vec<Value> {
        vec![
            device_row(0, "0x0000e20b", 3, "0x00000000:0x00000001"),
            device_row(1, "0x0000e20c", 4, "0x00000000:0x00000002"),
        ]
    }

    /// The production identity proof: two durable spellings of one adapter
    /// resolve to the same canonical vendor/device/BDF/LUID fingerprint.
    fn canonical_same_device(left: &str, right: &str) -> bool {
        tuning_recovery::same_physical_device_in(&device_rows(), left, right)
    }

    fn same_text(left: &str, right: &str) -> bool { left == right }

    fn manual_stock_record_for(run_id: &str, device_key: &str) -> Value {
        let mut record = manual_stock_record(run_id);
        record["deviceKey"] = json!(device_key);
        record
    }

    fn lkg_tuple() -> Value {
        json!({
            "gpuFreqOffsetMhz": 125.0,
            "powerLimitW": 130.0,
            "gpuVoltOffsetV": -0.05,
            "vramFreqOffsetGts": 0.0,
            "vfCurve": [
                {"voltageV": 0.7, "freqMhz": 1200},
                {"voltageV": 0.9, "freqMhz": 2800},
                {"voltageV": 1.0, "freqMhz": 2800}
            ]
        })
    }

    fn lkg_lease_record(run_id: &str, device_key: &str, tuple: &Value) -> Value {
        json!({
            "schemaVersion": 2, "runId": run_id, "deviceKey": device_key,
            "phase": "applying", "attempt": 0, "targetMhz": 0, "lastVerifiedMhz": 0,
            "stage": "manual",
            "stockPowerLimit": tuple["powerLimitW"],
            "stockVoltOffsetRaw": tuple["gpuVoltOffsetV"],
            "stockFreqOffsetMhz": tuple["gpuFreqOffsetMhz"],
            "stockVramFreqOffset": tuple["vramFreqOffsetGts"],
            "stockTempLimit": Value::Null, "stockFanMode": Value::Null,
            "stockVfCurve": tuple["vfCurve"],
            "startedAt": "2026-12-08T00:00:00Z", "updatedAt": "2026-12-08T00:00:01Z",
        })
    }

    fn lkg_entry(tuple: &Value) -> LkgEntry {
        LkgEntry {
            run_id: "auto-oc-lkg".into(),
            session_id: "session-1".into(),
            verified_at: "2026-12-08T00:00:00Z".into(),
            outcome: "passed".into(),
            core_offset_mhz: tuple["gpuFreqOffsetMhz"].as_f64(),
            power_limit_raw: tuple["powerLimitW"].as_f64(),
            volt_offset_raw: tuple["gpuVoltOffsetV"].as_f64(),
            vram_freq_raw: tuple["vramFreqOffsetGts"].as_f64(),
            fan_mode: tuple["fanMode"].as_str().map(str::to_owned),
            vf_curve: tuple.get("vfCurve")
                .and_then(|curve| serde_json::from_value(curve.clone()).ok()),
        }
    }

    fn stock_tuple() -> Value {
        json!({
            "powerLimitW": 100.0,
            "gpuVoltOffsetV": -0.05,
            "gpuFreqOffsetMhz": 0.0,
            "vramFreqOffsetGts": 0.0,
            "tempLimitC": 90.0,
            "fanMode": "auto",
            "vfCurve": [
                {"voltageV": 0.68, "freqMhz": 1100.0},
                {"voltageV": 0.88, "freqMhz": 2600.0},
                {"voltageV": 0.98, "freqMhz": 2600.0}
            ]
        })
    }

    /// Fake identity-bound hardware. The witness declares no OC surface, so
    /// restore_stock proves the supplied tuple is stock with no write; an
    /// injected evidence failure models a driver that refuses the recovery.
    struct FakeSweepHardware {
        stock: Value,
        evidence_fails: bool,
        writes: std::sync::atomic::AtomicUsize,
    }

    impl FakeSweepHardware {
        fn stock() -> Self {
            Self { stock: stock_tuple(), evidence_fails: false,
                writes: std::sync::atomic::AtomicUsize::new(0) }
        }
        fn failing() -> Self { Self { evidence_fails: true, ..Self::stock() } }
    }

    impl RecoveryHardware for FakeSweepHardware {
        fn inventory(&self) -> Result<Vec<Value>, String> { Ok(device_rows()) }
        fn evidence(&self, target: &RecoveryTarget)
            -> Result<tuning_recovery::RecoveryEvidence, String> {
            if self.evidence_fails {
                return Err("the driver refused the recovery read".into());
            }
            Ok(tuning_recovery::RecoveryEvidence {
                witness: tuning_recovery::RecoveryWitness {
                    device_key: target.device_key().to_owned(),
                    controls: Default::default(),
                    fan: tuning_recovery::FanSupport::Unsupported,
                    vf: tuning_recovery::VfDefault::Unsupported,
                    oc_supported: false,
                },
                state: self.stock.clone(),
            })
        }
        fn read_state(&self, _target: &RecoveryTarget) -> Result<Value, String> {
            Ok(self.stock.clone())
        }
        fn driver_reset(&self, _target: &RecoveryTarget)
            -> Result<super::super::gpu_capabilities::DriverReset, String> {
            Ok(super::super::gpu_capabilities::DriverReset::Reset)
        }
        fn patch_reset(&self, _target: &RecoveryTarget, _settings: &Value) -> Result<Value, String> {
            self.writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(self.stock.clone())
        }
        fn wait_idle(&self, _deadline: std::time::Duration) -> bool { true }
        fn write_in_flight(&self) -> bool { false }
    }

    fn sweep_pl_record() -> Value {
        json!({
            "schemaVersion": 1, "runId": "auto-oc-1", "deviceKey": LEGACY_ALIAS,
            "phase": "applying", "attempt": 0, "targetMhz": 50, "lastVerifiedMhz": 0,
            "stage": "pl",
            "stockPowerLimit": 140.0, "stockTempLimit": 85.0, "stockFanMode": "fixed",
            "stockVoltOffsetRaw": 0.05, "stockFreqOffsetMhz": 25.0, "stockVramFreqOffset": 100.0,
            "startedAt": "2026-12-08T00:00:00Z", "updatedAt": "2026-12-08T00:00:01Z",
        })
    }

    fn sweep_vf_record() -> Value {
        let mut record = vf_record("applying");
        record["stockPowerLimit"] = json!(140.0);
        record["stockVoltOffsetRaw"] = json!(0.05);
        record["stockFreqOffsetMhz"] = json!(25.0);
        record["stockVramFreqOffset"] = json!(100.0);
        record
    }

    /// R6: a revert that could not be verified keeps its lease - correct
    /// evidence, but it used to refuse the NEXT supervised apply forever ("an
    /// Auto-OC journal is already pending"), so a user who re-applied tuning
    /// after a failed revert was silently left unsupervised.
    ///
    /// The supervised apply now SUPERSEDES a pending same-device manual lease in
    /// one atomic write: the durable evidence is replaced rather than dropped
    /// (no clear-then-write window), the crash end state is the safe stock lease,
    /// and another device still refuses.
    #[test]
    fn a_supervised_apply_supersedes_a_leftover_manual_lease_for_the_same_device() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        // What a failed LKG revert leaves behind: a tuple-bearing manual lease.
        store.write_manual_lease(&lkg_lease_record(
            "stability-run-1", CANONICAL_DEVICE, &lkg_tuple())).unwrap();
        assert!(store.pending(), "the failed revert's lease is pending");
        assert!(store.write_manual_lease(
            &manual_stock_record_for("manual-apply-2", CANONICAL_DEVICE)).is_err(),
            "the old path refused the next supervised apply");

        // Another card cannot take it over.
        let error = store.supersede_manual_lease(
            &manual_stock_record_for("manual-apply-2", OTHER_DEVICE), OTHER_DEVICE,
            &canonical_same_device).unwrap_err();
        assert!(error.contains("already pending"), "{error}");
        assert_eq!(store.read().unwrap().unwrap().run_id, "stability-run-1");

        // The same card's supervised apply claims it.
        let claim = store.supersede_manual_lease(
            &manual_stock_record_for("manual-apply-2", CANONICAL_DEVICE), CANONICAL_DEVICE,
            &canonical_same_device).unwrap();
        assert_eq!(claim, ("manual-apply-2".to_owned(), CANONICAL_DEVICE.to_owned()));
        let current = store.read().unwrap().unwrap();
        assert_eq!(current.run_id, "manual-apply-2");
        assert_eq!(current.device_key, CANONICAL_DEVICE);
        assert_eq!(current.phase, "applying");
        assert_eq!(current.stage.as_deref(), Some("manual"));
        // The replacement is the zero/None stock lease: a crash mid-write still
        // restores the safe end state, and the record never disappeared.
        assert_eq!(current.stock_freq_offset_mhz, Some(0.0));
        assert!(current.stock_power_limit.is_none());
        assert!(current.stock_vf_curve.is_none());
        // The claimed record completes like any other supervised lease.
        store.complete_manual_lease(&claim.0, &claim.1).unwrap();
        assert!(store.read().unwrap().is_none());
    }

    /// R6: the supersede is for a SAME-DEVICE manual record only. A pending
    /// sweep (or an unreadable document) still refuses the supervised lease, so
    /// a crash-recovery target is never replaced by a Tuning-page apply.
    #[test]
    fn a_supervised_apply_never_supersedes_a_pending_sweep() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write(&record("applying")).unwrap();
        let error = store.supersede_manual_lease(
            &manual_stock_record_for("manual-apply-2", CANONICAL_DEVICE), CANONICAL_DEVICE,
            &canonical_same_device).unwrap_err();
        assert!(error.contains("already pending"), "{error}");
        assert_eq!(store.read().unwrap().unwrap().run_id, "auto-oc-1",
            "the sweep's restore target is untouched");
    }
    #[test]
    fn a_stock_revert_adopts_the_pending_manual_apply_lease_without_rewriting() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_stock_record("manual-apply-1")).unwrap();
        let path = temp.0.join("auto-oc-journal.json");
        let before = fs::read(&path).unwrap();
        let claim = store.adopt_or_claim_manual_lease(
            &manual_stock_record("stability-run-1"), LEGACY_ALIAS,
            ManualLeaseAdoption::Stock, &same_text).unwrap();
        assert_eq!(claim, ("manual-apply-1".to_owned(), LEGACY_ALIAS.to_owned()),
            "the caller now owns the pending record, not its own plan id");
        assert_eq!(fs::read(&path).unwrap(), before,
            "adoption must not rewrite: there is no window without durable evidence");
        assert_eq!(store.read().unwrap().unwrap().run_id, "manual-apply-1");
        // The adopted identity completes the record.
        store.complete_manual_lease("manual-apply-1", LEGACY_ALIAS).unwrap();
        assert!(store.read().unwrap().is_none());
    }

    #[test]
    fn a_supervised_lkg_revert_adopts_the_pending_manual_apply_lease_and_completes_it() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        // The supervised Tuning apply wrote its same-device manual-apply lease.
        store.write_manual_lease(&manual_stock_record_for("manual-apply-1", CANONICAL_DEVICE))
            .unwrap();
        let tuple = lkg_tuple();
        let plan = lkg_lease_record("stability-run-1", CANONICAL_DEVICE, &tuple);
        // onAbort:'restore-lkg': the finalizer adopts the pending record.
        let claim = store.adopt_or_claim_manual_lease(
            &plan, CANONICAL_DEVICE, ManualLeaseAdoption::Lkg, &canonical_same_device).unwrap();
        assert_eq!(claim, ("manual-apply-1".to_owned(), CANONICAL_DEVICE.to_owned()));
        // apply_revert writes the LKG tuple; verify_revert compares the live
        // tuple to this session's record. The fake card now holds the tuple.
        let live = tuple.clone();
        assert!(live_matches(&lkg_entry(&tuple), &live));
        // complete_manual_lease completes the ADOPTED record.
        store.complete_manual_lease(&claim.0, &claim.1).unwrap();
        assert!(store.read().unwrap().is_none(),
            "the adopted manual lease is completed after the verified LKG revert");
    }

    #[test]
    fn lkg_adoption_accepts_an_alias_spelling_of_the_plan_device() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        // The Tuning apply recorded the legacy model-only spelling.
        store.write_manual_lease(&manual_stock_record("manual-apply-1")).unwrap();
        let plan = lkg_lease_record("stability-run-1", CANONICAL_DEVICE, &lkg_tuple());
        // Raw string equality would refuse; canonical identity adopts.
        assert!(!same_text(CANONICAL_DEVICE, LEGACY_ALIAS));
        let claim = store.adopt_or_claim_manual_lease(
            &plan, CANONICAL_DEVICE, ManualLeaseAdoption::Lkg, &canonical_same_device).unwrap();
        assert_eq!(claim, ("manual-apply-1".to_owned(), LEGACY_ALIAS.to_owned()));
        assert_eq!(store.read().unwrap().unwrap().device_key, LEGACY_ALIAS,
            "the adopted record keeps its own durable spelling");
    }

    #[test]
    fn adoption_refuses_a_different_device_and_leaves_the_record_pending() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_stock_record_for("manual-apply-1", OTHER_DEVICE))
            .unwrap();
        let plan = lkg_lease_record("stability-run-1", CANONICAL_DEVICE, &lkg_tuple());
        let error = store.adopt_or_claim_manual_lease(
            &plan, CANONICAL_DEVICE, ManualLeaseAdoption::Lkg, &canonical_same_device).unwrap_err();
        assert!(error.contains("already pending"), "{error}");
        let held = store.read().unwrap().unwrap();
        assert_eq!(held.run_id, "manual-apply-1");
        assert_eq!(held.device_key, OTHER_DEVICE);
    }

    #[test]
    fn lkg_adoption_refuses_a_manual_record_that_is_not_the_manual_apply_lease() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        // A tuple-bearing manual record belongs to another decision.
        store.write_manual_lease(&lkg_lease_record(
            "previous-lkg", CANONICAL_DEVICE, &lkg_tuple())).unwrap();
        let plan = lkg_lease_record("stability-run-1", CANONICAL_DEVICE, &lkg_tuple());
        let error = store.adopt_or_claim_manual_lease(
            &plan, CANONICAL_DEVICE, ManualLeaseAdoption::Lkg, &canonical_same_device).unwrap_err();
        assert!(error.contains("already pending"), "{error}");
        assert_eq!(store.read().unwrap().unwrap().run_id, "previous-lkg");
    }

    #[test]
    fn adoption_refuses_a_non_stock_record_and_a_non_stock_target() {
        // A pending manual record that is not the zero/None stock tuple is
        // never adopted for a stock revert either.
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        let mut non_stock = manual_stock_record("manual-apply-1");
        non_stock["stockFreqOffsetMhz"] = json!(25.0);
        store.write_manual_lease(&non_stock).unwrap();
        let error = store.adopt_or_claim_manual_lease(
            &manual_stock_record("stability-run-1"), LEGACY_ALIAS,
            ManualLeaseAdoption::Stock, &same_text).unwrap_err();
        assert!(error.contains("already pending"), "{error}");

        // No adoption policy never adopts a pending manual lease.
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_stock_record("manual-apply-1")).unwrap();
        let error = store.adopt_or_claim_manual_lease(
            &manual_stock_record("stability-run-1"), LEGACY_ALIAS,
            ManualLeaseAdoption::None, &same_text).unwrap_err();
        assert!(error.contains("already pending"), "{error}");
        assert!(store.pending());
    }

    #[test]
    fn adoption_claims_fresh_when_nothing_is_pending() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        let claim = store.adopt_or_claim_manual_lease(
            &manual_stock_record("stability-run-1"), LEGACY_ALIAS,
            ManualLeaseAdoption::Stock, &same_text).unwrap();
        assert_eq!(claim, ("stability-run-1".to_owned(), LEGACY_ALIAS.to_owned()));
        assert_eq!(store.read().unwrap().unwrap().run_id, "stability-run-1");
        assert!(store.pending());
    }

    #[test]
    fn a_core_offset_sweep_resolves_a_stale_manual_lease_and_records_stock_as_its_restore_target() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_stock_record("manual-apply-1")).unwrap();
        let hardware = FakeSweepHardware::stock();
        let written = write_sweep_journal(
            &store, &hardware, &sweep_pl_record(), "sweep-resolve-1").unwrap();
        // The renderer's unverified pre-sweep tuple was replaced by the stock
        // tuple the recovery owner just proved.
        assert_eq!(written["stockPowerLimit"], json!(100.0));
        assert_eq!(written["stockVoltOffsetRaw"], json!(-0.05));
        assert_eq!(written["stockFreqOffsetMhz"], json!(0.0));
        assert_eq!(written["stockVramFreqOffset"], json!(0.0));
        assert_eq!(written["stockTempLimit"], json!(90.0));
        assert_eq!(written["stockFanMode"], json!("auto"));
        assert_eq!(written["stage"], json!("pl"));
        // The manual lease is gone; the sweep record is the only pending
        // record, so the sweep can proceed.
        let held = store.read().unwrap().unwrap();
        assert_eq!(held.stage.as_deref(), Some("pl"));
        assert_eq!(held.run_id, "auto-oc-1");
        // A crash after the PL stage must restore STOCK, not the unverified
        // manual tuning the renderer captured.
        let crash = LiveRecoveryState {
            core_offset_mhz: Some(0), power_limit_raw: Some(140.0),
            volt_offset_raw: Some(0.05), vram_freq_offset_mhz: Some(100.0), vf_curve: None,
        };
        assert_eq!(recovery_action(Some(&held), &crash), RecoveryAction::RestoreStock);
        let restore = journal_restore_settings(&held);
        assert_eq!(restore["powerLimitW"], json!(100.0));
        assert_eq!(restore["gpuFreqOffsetMhz"], json!(0.0));
    }

    #[test]
    fn an_undervolt_sweep_resolves_a_stale_manual_lease_and_records_stock_as_its_restore_target() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_stock_record("manual-apply-1")).unwrap();
        let hardware = FakeSweepHardware::stock();
        let written = write_sweep_journal(
            &store, &hardware, &sweep_vf_record(), "sweep-resolve-1").unwrap();
        assert_eq!(written["stockPowerLimit"], json!(100.0));
        assert_eq!(written["stockFreqOffsetMhz"], json!(0.0));
        assert_eq!(written["stage"], json!("vf"));
        // The crash-restore curve is the post-revert stock curve, not the
        // unverified curve the VF sweep captured.
        assert_eq!(written["vf"]["restoreCurve"], hardware.stock["vfCurve"]);
        assert_eq!(written["vf"]["stockCurve"], hardware.stock["vfCurve"]);
        let held = store.read().unwrap().unwrap();
        assert_eq!(held.stage.as_deref(), Some("vf"));
        let restore = journal_restore_settings(&held);
        assert_eq!(restore["vfCurve"], hardware.stock["vfCurve"]);
    }

    #[test]
    fn a_failed_sweep_resolution_keeps_the_manual_lease_and_fails_the_write() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_stock_record("manual-apply-1")).unwrap();
        let error = write_sweep_journal(
            &store, &FakeSweepHardware::failing(), &sweep_pl_record(), "sweep-resolve-1")
            .unwrap_err();
        assert!(error.contains("refused the recovery read"), "{error}");
        let held = store.read().unwrap().unwrap();
        assert_eq!(held.stage.as_deref(), Some("manual"));
        assert_eq!(held.run_id, "manual-apply-1");
        assert_eq!(held.phase, "applying");
    }

    #[test]
    fn another_devices_manual_lease_is_not_touched_by_a_sweep() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_stock_record_for("manual-apply-1", OTHER_DEVICE))
            .unwrap();
        let hardware = FakeSweepHardware::stock();
        let error = write_sweep_journal(
            &store, &hardware, &sweep_pl_record(), "sweep-resolve-1").unwrap_err();
        assert!(error.contains("pending"), "{error}");
        assert_eq!(hardware.writes.load(std::sync::atomic::Ordering::SeqCst), 0,
            "no GPU write for another device");
        let held = store.read().unwrap().unwrap();
        assert_eq!(held.device_key, OTHER_DEVICE);
        assert_eq!(held.run_id, "manual-apply-1");
    }

    #[test]
    fn a_pending_sweep_record_is_never_treated_as_a_manual_lease() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write(&vf_record("soaking")).unwrap();
        let hardware = FakeSweepHardware::stock();
        let written = write_sweep_journal(
            &store, &hardware, &sweep_pl_record(), "sweep-resolve-1").unwrap();
        assert_eq!(written["stage"], json!("pl"));
        assert_eq!(hardware.writes.load(std::sync::atomic::Ordering::SeqCst), 0,
            "no resolution ran for a sweep record");
        assert_eq!(store.read().unwrap().unwrap().stage.as_deref(), Some("pl"));
    }
    #[test]
    fn a_generic_write_cannot_mutate_a_manual_lease_even_with_matching_ids() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_stock_record("run-1")).unwrap();
        let mut update = manual_stock_record("run-1");
        update["phase"] = json!("completed");
        update["stockPowerLimit"] = json!(140.0);
        assert!(store.write(&update).is_err(), "generic writes never own a manual lease");
        assert!(store.write(&manual_stock_record("run-2")).is_err());
        let current = store.read().unwrap().unwrap();
        assert_eq!(current.phase, "applying");
        assert_eq!(current.stock_power_limit, None, "the tuple was not changed");
        assert!(store.pending());
    }

    #[test]
    fn only_an_applying_manual_lease_can_be_completed() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        let mut soaking = manual_stock_record("run-1");
        soaking["phase"] = json!("soaking");
        store.write_manual_lease(&soaking).unwrap();
        let error = store.complete_manual_lease("run-1", "pci:0x8086:0xe20b").unwrap_err();
        assert!(error.contains("not pending"), "{error}");
        assert_eq!(store.read().unwrap().unwrap().phase, "soaking");
    }

    #[test]
    fn a_replaced_journal_is_not_reconciled_by_a_stale_eligibility_check() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write(&record("applying")).unwrap();
        let inspected = store.read().unwrap().unwrap();
        // The checked sweep disappears and a manual lease is claimed before
        // reconciliation. The stale check must not consume the new lease.
        store.clear().unwrap();
        store.write_manual_lease(&manual_stock_record("run-1")).unwrap();
        let io = FakeIo::for_store(stock_live(), &store);
        match reconcile_pending_journal_checked(&store, &io, &inspected, RecoveryAuthority::NonBoot) {
            JournalRecoveryOutcome::Failed(detail) => assert!(detail.contains("changed"), "{detail}"),
            other => panic!("expected a changed-journal refusal, got {other:?}"),
        }
        assert_eq!(io.applies.get(), 0);
        assert_eq!(io.clears.get(), 0);
        let current = store.read().unwrap().unwrap();
        assert_eq!(current.stage.as_deref(), Some("manual"));
        assert_eq!(current.run_id, "run-1");
    }

    #[test]
    fn a_stale_sweep_clear_is_refused_after_a_replacement() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write(&record("applying")).unwrap();
        let inspected = store.read().unwrap().unwrap();
        let mut replacement = record("applying");
        replacement["runId"] = json!("auto-oc-2");
        store.write(&replacement).unwrap();
        let error = store.clear_if_matches(&inspected).unwrap_err();
        assert!(error.contains("changed"), "{error}");
        let current = store.read().unwrap().unwrap();
        assert_eq!(current.run_id, "auto-oc-2");
    }

    #[test]
    fn a_failed_first_journal_read_is_unreadable_and_takes_no_gpu_io() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_stock_record("run-1")).unwrap();
        let expected = store.read().unwrap().unwrap();
        let io = RecordingIo::new();
        // The FIRST read fails; the record that is actually on disk is a
        // readable manual lease, so a second read would succeed.
        fail_next_journal_read();
        match inspect_pending(&store) {
            PendingJournal::Unreadable(detail) => assert!(detail.contains("injected"), "{detail}"),
            other => panic!("expected an unreadable journal, got {other:?}"),
        }
        assert_eq!(io.calls.get(), 0, "inspection never performs GPU IO");
        // A recovery whose first read fails is the same fail-closed path: it
        // reports the error and performs no `io.*` call at all.
        fail_next_journal_read();
        match reconcile_pending_journal_checked(&store, &io, &expected, RecoveryAuthority::Boot) {
            JournalRecoveryOutcome::Failed(detail) => assert!(detail.contains("unreadable"), "{detail}"),
            other => panic!("expected a fail-closed unreadable outcome, got {other:?}"),
        }
        assert_eq!(io.calls.get(), 0, "an unreadable journal takes no GPU IO");
        // The seam is one-shot: the journal is still the exact pending record.
        assert!(store.pending());
        assert_eq!(store.read().unwrap().unwrap(), expected);
        assert!(temp.0.join("auto-oc-journal.json").exists(), "the journal was never removed");
    }

    #[test]
    fn a_sweep_expectation_never_consumes_a_replaced_manual_lease() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_stock_record("run-1")).unwrap();
        // The caller inspected a sweep, but the disk now holds a manual lease:
        // the identity check refuses before any IO.
        let sweep: Journal = serde_json::from_value(record("applying")).unwrap();
        let io = RecordingIo::new();
        match reconcile_pending_journal_checked(&store, &io, &sweep, RecoveryAuthority::NonBoot) {
            JournalRecoveryOutcome::Failed(detail) => assert!(detail.contains("changed"), "{detail}"),
            other => panic!("expected a changed-journal refusal, got {other:?}"),
        }
        assert_eq!(io.calls.get(), 0);
        assert_eq!(store.read().unwrap().unwrap().run_id, "run-1");
    }

    #[test]
    fn non_boot_authority_never_consumes_a_manual_tuning_revert_lease() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_stock_record("run-1")).unwrap();
        let lease = store.read().unwrap().unwrap();
        let io = RecordingIo::new();
        assert!(!RecoveryAuthority::NonBoot.may_consume(&lease));
        // A sweep record is fair game for any authority.
        let sweep: Journal = serde_json::from_value(record("applying")).unwrap();
        assert!(RecoveryAuthority::NonBoot.may_consume(&sweep));
        match reconcile_pending_journal_checked(&store, &io, &lease, RecoveryAuthority::NonBoot) {
            JournalRecoveryOutcome::Failed(detail) => {
                assert!(detail.contains("belongs to the boot recovery"), "{detail}")
            }
            other => panic!("expected the boot-owned refusal, got {other:?}"),
        }
        assert_eq!(io.calls.get(), 0,
            "whole_stock_matches/apply_restore/clear must not run for a lease it does not own");
        assert_eq!(store.read().unwrap().unwrap(), lease, "the lease is untouched");
        assert!(store.pending());
    }

    #[test]
    fn a_clean_shutdown_restores_a_pending_manual_lease_once_and_keeps_it_on_failure() {
        // Success: the clean shutdown consumes the lease exactly once.
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_stock_record("run-1")).unwrap();
        let lease = store.read().unwrap().unwrap();
        assert!(RecoveryAuthority::Shutdown.may_consume(&lease));
        let io = FakeIo::for_store(stock_live(), &store);
        io.whole_stock.set(Some(false));
        assert_eq!(
            reconcile_pending_journal_checked(&store, &io, &lease, RecoveryAuthority::Shutdown),
            JournalRecoveryOutcome::Restored);
        assert_eq!(io.applies.get(), 1, "exactly one restore");
        assert_eq!(io.clears.get(), 1);
        assert!(store.read().unwrap().is_none(), "the shutdown decision is durable");

        // Failure: the lease stays, so the next boot owns the retry.
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_stock_record("run-2")).unwrap();
        let lease = store.read().unwrap().unwrap();
        let mut io = FakeIo::for_store(stock_live(), &store);
        io.whole_stock.set(Some(false));
        io.apply_fails = true;
        match reconcile_pending_journal_checked(&store, &io, &lease, RecoveryAuthority::Shutdown) {
            JournalRecoveryOutcome::Failed(detail) => assert!(detail.contains("refused"), "{detail}"),
            other => panic!("expected a reported shutdown failure, got {other:?}"),
        }
        assert_eq!(io.applies.get(), 1);
        assert_eq!(io.clears.get(), 0, "a failed shutdown restore must not clear");
        assert!(store.pending(), "the next boot owns the retry");
    }

    #[test]
    fn boot_authority_consumes_the_manual_lease_it_owns() {
        // Non-stock: exactly one restore, its verification, then the clear.
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_stock_record("run-1")).unwrap();
        let lease = store.read().unwrap().unwrap();
        assert!(RecoveryAuthority::Boot.may_consume(&lease));
        let io = FakeIo::for_store(stock_live(), &store);
        io.whole_stock.set(Some(false));
        assert_eq!(
            reconcile_pending_journal_checked(&store, &io, &lease, RecoveryAuthority::Boot),
            JournalRecoveryOutcome::Restored);
        assert_eq!(io.applies.get(), 1, "one restore");
        assert_eq!(io.clears.get(), 1, "verified, so cleared");
        assert!(store.read().unwrap().is_none());

        // Stock: the verified tuple alone is proof, so clear without a write.
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        store.write_manual_lease(&manual_stock_record("run-1")).unwrap();
        let lease = store.read().unwrap().unwrap();
        let io = FakeIo::for_store(stock_live(), &store);
        assert_eq!(
            reconcile_pending_journal_checked(&store, &io, &lease, RecoveryAuthority::Boot),
            JournalRecoveryOutcome::AlreadyStock);
        assert_eq!(io.applies.get(), 0, "a proven stock tuple is not rewritten");
        assert_eq!(io.clears.get(), 1);
        assert!(store.read().unwrap().is_none());
    }
}
