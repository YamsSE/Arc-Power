//! Durable Auto-OC sweep journal. The journal is written before every live
//! apply so a crash can never leave an unrecorded offset on the GPU. A
//! malformed journal fails closed (reported as pending) and is never
//! overwritten by validation.

use super::{
    auto_oc::{
        journal_pending, recovery_action, validate_journal, Journal, LiveRecoveryState, RecoveryAction,
    },
    sidecar_file::{Sidecar, SidecarFile},
    vf_curve::VfCurvePoint,
};
use serde_json::{json, Value};
use std::path::PathBuf;

pub struct AutoOcJournalStore { file: SidecarFile }

impl AutoOcJournalStore {
    pub fn new(root: PathBuf) -> Result<Self, String> {
        Ok(Self { file: SidecarFile::new(root, Sidecar::AutoOc)? })
    }

    pub fn read(&self) -> Result<Option<Journal>, String> {
        let Some(value) = self.file.read()? else { return Ok(None); };
        let journal: Journal = serde_json::from_value(value)
            .map_err(|error| format!("Invalid Auto-OC journal: {error}"))?;
        validate_journal(&journal)?;
        Ok(Some(journal))
    }

    pub fn get(&self) -> Result<Value, String> {
        match self.read()? {
            Some(journal) => serde_json::to_value(journal).map_err(|error| error.to_string()),
            None => Ok(Value::Null),
        }
    }

    pub fn write(&self, value: &Value) -> Result<Value, String> {
        let journal: Journal = serde_json::from_value(value.clone())
            .map_err(|error| format!("Invalid Auto-OC journal: {error}"))?;
        validate_journal(&journal)?;
        let written = serde_json::to_value(&journal).map_err(|error| error.to_string())?;
        self.file.transaction(|_| Ok((written.clone(), ())))?;
        Ok(written)
    }

    pub fn clear(&self) -> Result<(), String> { self.file.remove() }

    /// Fail closed: an unreadable document is treated as pending so the boot
    /// profile apply is skipped.
    pub fn pending(&self) -> bool {
        self.read().map(|journal| journal.is_some_and(|journal| journal_pending(&journal))).unwrap_or(true)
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
    fn clear(&self) -> Result<(), String>;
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
    if let Some(vf) = journal.vf.as_ref() {
        settings.insert("vfCurve".into(), serde_json::to_value(&vf.restore_curve).unwrap_or(Value::Null));
    }
    Value::Object(settings)
}

/// Decide and perform a pending-journal recovery: verify the live tuple, apply
/// the pre-sweep tuple when it differs, verify the read-back, then clear. A
/// failed restore keeps the journal so the boot gate stays closed.
pub fn reconcile_pending_journal(
    store: &AutoOcJournalStore,
    io: &dyn JournalRecoveryIo,
) -> JournalRecoveryOutcome {
    let journal = match store.read() {
        Ok(Some(journal)) => journal,
        Ok(None) => return JournalRecoveryOutcome::NoJournal,
        Err(error) => return JournalRecoveryOutcome::Failed(format!("the journal is unreadable: {error}")),
    };
    if !journal_pending(&journal) { return JournalRecoveryOutcome::NoJournal; }
    let live = match io.read_live(&journal) {
        Ok(live) => live,
        Err(error) => return JournalRecoveryOutcome::Failed(error),
    };
    match recovery_action(Some(&journal), &live.view()) {
        RecoveryAction::Clear => match io.clear() {
            Ok(()) => JournalRecoveryOutcome::AlreadyStock,
            Err(error) => JournalRecoveryOutcome::Failed(format!("the journal could not be cleared: {error}")),
        },
        RecoveryAction::RestoreStock => {
            if let Err(error) = io.apply_restore(&journal) {
                return JournalRecoveryOutcome::Failed(error);
            }
            let after = match io.read_live(&journal) {
                Ok(after) => after,
                Err(error) => return JournalRecoveryOutcome::Failed(format!("the restore could not be verified: {error}")),
            };
            if recovery_action(Some(&journal), &after.view()) != RecoveryAction::Clear {
                return JournalRecoveryOutcome::Failed(
                    "the restore read-back does not match the pre-sweep tuple".into());
            }
            match io.clear() {
                Ok(()) => JournalRecoveryOutcome::Restored,
                Err(error) => JournalRecoveryOutcome::Failed(format!("the restored journal could not be cleared: {error}")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, path::PathBuf};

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
        applies: std::cell::Cell<usize>,
        clears: std::cell::Cell<usize>,
        /// The real store, so "cleared" means the journal is actually gone.
        store: Option<&'a AutoOcJournalStore>,
    }

    impl<'a> FakeIo<'a> {
        fn new(live: OwnedLiveRecovery) -> Self {
            Self { live: std::cell::RefCell::new(live), apply_fails: false, verify_matches: true,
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
            if self.verify_matches {
                *self.live.borrow_mut() = OwnedLiveRecovery {
                    core_offset_mhz: journal.stock_freq_offset_mhz.map(|value| value as i64),
                    power_limit_raw: journal.stock_power_limit,
                    volt_offset_raw: journal.stock_volt_offset_raw,
                    vram_freq_offset_mhz: journal.stock_vram_freq_offset,
                    vf_curve: journal.vf.as_ref().map(|vf| vf.restore_curve.clone()),
                };
            }
            Ok(())
        }
        fn clear(&self) -> Result<(), String> {
            self.clears.set(self.clears.get() + 1);
            match self.store { Some(store) => store.clear(), None => Ok(()) }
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

    #[test]
    fn a_pending_journal_is_restored_verified_and_cleared() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        staged(&store);
        let io = FakeIo::for_store(changed_live(), &store);
        assert_eq!(reconcile_pending_journal(&store, &io), JournalRecoveryOutcome::Restored);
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
        match reconcile_pending_journal(&store, &io) {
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
        match reconcile_pending_journal(&store, &io) {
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
        let io = FakeIo::new(changed_live());
        assert_eq!(reconcile_pending_journal(&store, &io), JournalRecoveryOutcome::NoJournal);
        assert_eq!(io.applies.get(), 0);
        assert_eq!(io.clears.get(), 0);
    }

    #[test]
    fn an_already_stock_tuple_clears_without_a_write() {
        let temp = Temp::new();
        let store = AutoOcJournalStore::new(temp.0.clone()).unwrap();
        staged(&store);
        let io = FakeIo::for_store(stock_live(), &store);
        assert_eq!(reconcile_pending_journal(&store, &io), JournalRecoveryOutcome::AlreadyStock);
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
}
