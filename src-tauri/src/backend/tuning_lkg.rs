//! Last-known-good (LKG) tuning store for the Stability Lab's `restore-lkg`.
//!
//! Why this exists: a supervised tuning apply is only trustworthy after a
//! validation run classified `passed`. A later run that fails must be
//! able to return the card to THAT tuple - not to the driver's stock defaults,
//! which would throw away the tuning the user already proved stable. The tuple
//! is therefore recorded once per passing validation run and read back only
//! inside the SAME host session: a tuple that survived a restart is not
//! evidence that the card is still running it, so `restore-lkg` outside that
//! session falls back to stock (the runtime does that; see
//! `docs/tuning-safety-model.md`).
//!
//! The store is a fixed sidecar (`%APPDATA%\ArcPower\tuning-lkg.json`) written
//! through `SidecarFile::transaction`, so a replacement is one atomic
//! `store_file::atomic_replace` and a corrupt or future-schema document is
//! reported, never overwritten: losing the LKG costs a stock fallback, but
//! destroying the document would also lose every other adapter's tuple.
//!
//! Every value is the RAW, identity-bound control reading the recovery path
//! already uses (`services::recovery_state_for_target` -> `map_state`), which
//! is exactly what `apply-settings` consumes, so a restore needs no unit
//! conversion and no second interpretation of the card's state.

use super::{
    auto_oc,
    platform_context,
    sidecar_file::{Sidecar, SidecarFile},
    tdr_policy::{SystemTdrClock, TdrClock},
    vf_curve::VfCurvePoint,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::PathBuf, sync::OnceLock};

/// The sidecar schema. A future version is refused (and never overwritten).
pub const LKG_SCHEMA_VERSION: u64 = 1;

/// How many adapters one store remembers. A tuning rig has one or two; the
/// bound keeps the document small and the LRU keeps the most recently verified
/// tuple of each adapter a user actually runs.
pub const LKG_MAX_DEVICES: usize = 8;

/// The only verdict a record may carry. Only a passing validation run is
/// trusted enough to be restored.
pub const LKG_OUTCOME_PASSED: &str = "passed";

/// One adapter's last-known-good tuning tuple.
///
/// Every field is optional because an unreadable control at record time is
/// absent, never invented as zero: a restore must not write a value the card
/// never reported.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LkgEntry {
    pub run_id: String,
    /// The host session that verified the tuple. A restore is allowed only in
    /// this same session.
    pub session_id: String,
    pub verified_at: String,
    pub outcome: String,
    #[serde(default)]
    pub core_offset_mhz: Option<f64>,
    /// RAW power-limit control value (percent-shaped on Battlemage), the same
    /// unit the journal and `apply-settings` use.
    #[serde(default)]
    pub power_limit_raw: Option<f64>,
    #[serde(default)]
    pub volt_offset_raw: Option<f64>,
    #[serde(default)]
    pub vram_freq_raw: Option<f64>,
    #[serde(default)]
    pub fan_mode: Option<String>,
    /// The live VF curve, in the canonical `{voltageV, freqMhz}` shape.
    #[serde(default)]
    pub vf_curve: Option<Vec<VfCurvePoint>>,
}

impl LkgEntry {
    /// The tuple this record restores, without the bookkeeping fields.
    pub fn tuple(&self) -> LkgTuple {
        LkgTuple {
            core_offset_mhz: self.core_offset_mhz,
            power_limit_raw: self.power_limit_raw,
            volt_offset_raw: self.volt_offset_raw,
            vram_freq_raw: self.vram_freq_raw,
            fan_mode: self.fan_mode.clone(),
            vf_curve: self.vf_curve.clone(),
        }
    }

    /// The record as the seam hands it to the runtime (`session_lkg`).
    pub fn to_value(&self) -> Value { serde_json::to_value(self).unwrap_or(Value::Null) }

    fn is_passed(&self) -> bool { self.outcome == LKG_OUTCOME_PASSED }
}

/// The restore tuple: the control values to write back, in `apply-settings`
/// units. Split from the record so the apply path never has to know the
/// bookkeeping fields.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LkgTuple {
    pub core_offset_mhz: Option<f64>,
    pub power_limit_raw: Option<f64>,
    pub volt_offset_raw: Option<f64>,
    pub vram_freq_raw: Option<f64>,
    pub fan_mode: Option<String>,
    pub vf_curve: Option<Vec<VfCurvePoint>>,
}

impl LkgTuple {
    /// Decode one RAW state read (`map_state`, the same decode
    /// `recovery_state_for_target` returns) into the restore tuple.
    ///
    /// A curve the journal's own curve validator would refuse is dropped
    /// rather than carried: the lease could not record it, so a restore would
    /// fail after the scalars had already been written.
    pub fn from_state(state: &Value) -> Self {
        let number = |key: &str| state.get(key).and_then(Value::as_f64).filter(|value| value.is_finite());
        let curve = state.get("vfCurve")
            .and_then(|value| serde_json::from_value::<Vec<VfCurvePoint>>(value.clone()).ok())
            .filter(|curve| auto_oc::validate_journal_vf_curve(curve, "last-known-good").is_ok());
        Self {
            core_offset_mhz: number("gpuFreqOffsetMhz"),
            power_limit_raw: number("powerLimitW"),
            volt_offset_raw: number("gpuVoltOffsetV"),
            vram_freq_raw: number("vramFreqOffsetGts"),
            fan_mode: state.get("fanMode").and_then(Value::as_str).map(str::to_owned),
            vf_curve: curve,
        }
    }

    /// True when nothing at all could be read: there is nothing to remember.
    pub fn is_empty(&self) -> bool {
        self.core_offset_mhz.is_none() && self.power_limit_raw.is_none()
            && self.volt_offset_raw.is_none() && self.vram_freq_raw.is_none()
            && self.fan_mode.is_none() && self.vf_curve.is_none()
    }

    /// The first apply write: every scalar control (and the fan mode) in one
    /// `apply-settings` call. `None` when nothing scalar was
    /// recorded, so a curve-only LKG is one write instead of an empty one.
    pub fn settings(&self) -> Option<Value> {
        let mut settings = serde_json::Map::new();
        if let Some(value) = self.power_limit_raw { settings.insert("powerLimitW".into(), json!(value)); }
        if let Some(value) = self.volt_offset_raw { settings.insert("gpuVoltOffsetV".into(), json!(value)); }
        if let Some(value) = self.core_offset_mhz { settings.insert("gpuFreqOffsetMhz".into(), json!(value)); }
        if let Some(value) = self.vram_freq_raw { settings.insert("vramFreqOffsetGts".into(), json!(value)); }
        if let Some(mode) = self.fan_mode.as_deref() { settings.insert("fanMode".into(), json!(mode)); }
        (!settings.is_empty()).then_some(Value::Object(settings))
    }

    /// The second (and last) apply write: the curve alone, so a curve failure
    /// cannot roll back or re-write the scalars that already landed.
    ///
    /// The curve is NEVER written as an absolute, origin-bound tuple. A
    /// recorded LKG curve is one the card already ran, and the driver may have
    /// re-solved the simplified table's voltage origin since: writing the
    /// recorded points verbatim is exactly the shape the apply path refuses as
    /// off-reference, and recovery then reported a card it had in fact restored
    /// as a failed revert. So the write is one of exactly two documented
    /// reference forms:
    /// - reset intent - `{vfCurve: <driver stock>, vfCurveResetToDefault: true}`
    ///   when the recorded curve is stock-equivalent within the recovery
    ///   tolerances: the driver's own defaults are the same end state and the
    ///   flag says which write it is;
    /// - a reference write - `{vfCurve, vfCurveBaseline: <fresh LIVE read>,
    ///   vfCurveSearchAdmission: true}` - the same shape the working apply path
    ///   uses, so the driver rebases the recorded curve onto the live origin.
    ///
    /// `live` and `stock` are the fresh identity-bound read taken immediately
    /// before this write. A missing or mismatched live curve is an error: a
    /// baseline that no longer matches LIVE would be refused by the driver, and
    /// there is no absolute write to fall back to.
    pub fn curve_settings(&self, live: Option<&[VfCurvePoint]>, stock: Option<&[VfCurvePoint]>)
        -> Result<Option<Value>, String> {
        let Some(curve) = self.vf_curve.as_deref() else { return Ok(None); };
        if let Some(stock) = stock {
            if auto_oc::vf_restore_curve_matches(stock, curve) {
                return Ok(Some(json!({
                    "vfCurve": stock,
                    "vfCurveResetToDefault": true,
                })));
            }
        }
        let Some(live) = live else {
            return Err(
                "the last-known-good VF curve has no live baseline; no curve was written".into());
        };
        if live.len() != curve.len() {
            return Err(format!(
                "the live VF curve ({} points) does not match the recorded {}-point curve; no curve was written",
                live.len(), curve.len()));
        }
        Ok(Some(json!({
            "vfCurve": curve,
            "vfCurveBaseline": live,
            "vfCurveSearchAdmission": true,
        })))
    }
}

/// The whole sidecar document: one entry per adapter, bounded and ordered by
/// the adapter key so the file has one stable shape.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LkgDocument {
    pub schema_version: u64,
    pub devices: BTreeMap<String, LkgEntry>,
}

impl LkgDocument {
    fn empty() -> Self { Self { schema_version: LKG_SCHEMA_VERSION, devices: BTreeMap::new() } }
}

fn document(previous: Option<Value>) -> Result<LkgDocument, String> {
    let Some(previous) = previous else { return Ok(LkgDocument::empty()); };
    let document: LkgDocument = serde_json::from_value(previous)
        .map_err(|error| format!("{} has an invalid format: {error}", Sidecar::TuningLkg.filename()))?;
    if document.schema_version != LKG_SCHEMA_VERSION {
        return Err(format!("{} has unsupported schemaVersion {}",
            Sidecar::TuningLkg.filename(), document.schema_version));
    }
    Ok(document)
}

/// The fixed-root, atomically replaced LKG store. One writer at a time comes
/// from `SidecarFile`'s lock, so two run finalizers cannot interleave a
/// read-modify-write.
pub struct TuningLkgStore { file: SidecarFile }

impl TuningLkgStore {
    pub fn new(root: PathBuf) -> Result<Self, String> {
        Ok(Self { file: SidecarFile::new(root, Sidecar::TuningLkg)? })
    }

    /// The fixed file this store owns (tests and diagnostics only).
    pub fn path(&self) -> PathBuf { self.file.path() }

    /// The parsed document. `Err` when the file exists but cannot be read:
    /// the caller reports it and never rewrites the file.
    pub fn document(&self) -> Result<LkgDocument, String> { document(self.file.read()?) }

    /// The raw record for one adapter, whatever session wrote it.
    pub fn entry(&self, device_key: &str) -> Result<Option<LkgEntry>, String> {
        Ok(self.document()?.devices.get(device_key).cloned())
    }
}

static SESSION_ID: OnceLock<String> = OnceLock::new();

/// One host process is one session: `"<wall-clock ms>-<pid>"`. The clock is a
/// parameter so a test can prove the shape without waiting for time.
pub fn session_id_from(clock: &dyn TdrClock) -> String {
    format!("{}-{}", clock.wall_ms(), std::process::id())
}

/// This process's session id, computed once.
pub fn session_id() -> &'static str {
    SESSION_ID.get_or_init(|| session_id_from(&SystemTdrClock))
}

fn verified_at() -> String {
    platform_context::clock_snapshot().map(|clock| clock.now_iso)
        .unwrap_or_else(|_| "1970-01-01T00:00:00.000Z".into())
}

fn session_entry_of(document: &LkgDocument, device_key: &str) -> Option<LkgEntry> {
    document.devices.get(device_key)
        .filter(|entry| entry.is_passed() && entry.session_id == session_id())
        .cloned()
}

/// The current session's verified record for one adapter, or `None`.
pub fn session_entry(store: &TuningLkgStore, device_key: &str) -> Result<Option<LkgEntry>, String> {
    Ok(session_entry_of(&store.document()?, device_key))
}

/// The seam's `session_lkg`: the recorded tuple as JSON, only when THIS
/// session verified it. A corrupt store is `None` (the revert falls back
/// to stock) and is never written by this read.
pub fn session_lkg(store: &TuningLkgStore, device_key: &str) -> Option<Value> {
    session_entry(store, device_key).ok().flatten().map(|entry| entry.to_value())
}

/// Why `restore-lkg` must fall back to stock, when the owner can explain it.
/// The runtime records this as the plan's decision note; it is never a
/// failure on its own.
pub fn unavailable_note(store: &TuningLkgStore, device_key: &str) -> Option<String> {
    match store.document() {
        Err(error) => Some(format!("the last-known-good tuning is unavailable: {error}")),
        Ok(document) => match document.devices.get(device_key) {
            Some(entry) if entry.is_passed() => Some(format!(
                "the last-known-good tuning was verified in session {} (run {}), not this session",
                entry.session_id, entry.run_id)),
            Some(entry) => Some(format!(
                "the last-known-good record is not a validation pass ({})", entry.outcome)),
            None => Some("no last-known-good tuning has been recorded for this adapter".into()),
        },
    }
}

/// Claim a slot for a new entry and evict the least recently verified adapter
/// while the store is over its bound. The entry being written is never the
/// victim, so a write can never erase itself.
fn bound(document: &mut LkgDocument, keep: &str) {
    while document.devices.len() > LKG_MAX_DEVICES {
        let oldest = document.devices.iter()
            .filter(|(key, _)| key.as_str() != keep)
            .min_by(|(left_key, left), (right_key, right)|
                left.verified_at.cmp(&right.verified_at).then_with(|| left_key.cmp(right_key)))
            .map(|(key, _)| key.clone());
        let Some(oldest) = oldest else { return; };
        document.devices.remove(&oldest);
    }
}

/// Replace one adapter's record (per-device replace, bounded LRU). A corrupt or
/// future-schema document is refused by the transaction, so the original bytes
/// survive.
pub fn record_lkg(store: &TuningLkgStore, device_key: &str, run_id: &str, tuple: &LkgTuple)
    -> Result<Option<Value>, String> {
    let entry = LkgEntry {
        run_id: run_id.trim().to_owned(),
        session_id: session_id().to_owned(),
        verified_at: verified_at(),
        outcome: LKG_OUTCOME_PASSED.to_owned(),
        core_offset_mhz: tuple.core_offset_mhz,
        power_limit_raw: tuple.power_limit_raw,
        volt_offset_raw: tuple.volt_offset_raw,
        vram_freq_raw: tuple.vram_freq_raw,
        fan_mode: tuple.fan_mode.clone(),
        vf_curve: tuple.vf_curve.clone(),
    };
    write_entry(store, device_key, &entry)
}

/// The one write path: validate the device key, replace that adapter's record
/// and bound the document in the same transaction.
pub fn write_entry(store: &TuningLkgStore, device_key: &str, entry: &LkgEntry)
    -> Result<Option<Value>, String> {
    let device_key = device_key.trim();
    if device_key.is_empty() {
        return Err("a last-known-good record needs an adapter key".into());
    }
    if entry.run_id.trim().is_empty() {
        return Err("a last-known-good record needs a run id".into());
    }
    if !entry.is_passed() {
        return Err("only a passed validation can be recorded as last-known-good".into());
    }
    let written = entry.to_value();
    let document_key = device_key.to_owned();
    let entry = entry.clone();
    store.file.transaction(move |previous| {
        let mut document = document(previous)?;
        document.devices.insert(document_key.clone(), entry.clone());
        bound(&mut document, &document_key);
        let updated = serde_json::to_value(&document).map_err(|error| error.to_string())?;
        Ok((updated, written.clone()))
    }).map(Some)
}

/// The device VF frequency step the live state carries, when it carries one.
///
/// The recovery state read does not include the capability range, so the
/// documented adoption floor (50 MHz) governs; a caller that merged the range
/// into the state widens the LKG allowance to the card's own step.
fn lkg_device_step_mhz(live: &Value) -> f64 {
    live.get("vfCurveRange").and_then(|range| range.get("frequencyStepMhz"))
        .and_then(Value::as_f64).unwrap_or(0.0)
}

/// Compare one identity-bound live state read to a recorded record.
///
/// `true` only when every recorded value is readable and matches: a
/// recorded control with no live counterpart can never prove the restore, and
/// a record with nothing recorded proves nothing.
///
/// The curve uses the documented LKG adoption allowance (equal count, ordered
/// native curve, at most max(50 MHz, one device step) per point, 150 mV common
/// origin), not the exact stock rule: this is a reference restore the driver
/// re-solves, so an exact-MHz requirement reported restored cards as failures.
pub fn live_matches(entry: &LkgEntry, live: &Value) -> bool {
    let scalar = |key: &str, recorded: Option<f64>| match recorded {
        None => true,
        Some(recorded) => live.get(key).and_then(Value::as_f64)
            .is_some_and(|actual| auto_oc::stock_matches(recorded, actual)),
    };
    if !scalar("gpuFreqOffsetMhz", entry.core_offset_mhz) { return false; }
    if !scalar("powerLimitW", entry.power_limit_raw) { return false; }
    if !scalar("gpuVoltOffsetV", entry.volt_offset_raw) { return false; }
    if !scalar("vramFreqOffsetGts", entry.vram_freq_raw) { return false; }
    if let Some(mode) = entry.fan_mode.as_deref() {
        if live.get("fanMode").and_then(Value::as_str) != Some(mode) { return false; }
    }
    if let Some(recorded) = entry.vf_curve.as_deref() {
        let Some(live_curve) = live.get("vfCurve")
            .and_then(|value| serde_json::from_value::<Vec<VfCurvePoint>>(value.clone()).ok())
        else { return false; };
        if !auto_oc::vf_lkg_curve_matches(recorded, &live_curve, lkg_device_step_mhz(live)) {
            return false;
        }
    }
    !entry.tuple().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{
        gpu_capabilities::DriverReset,
        tuning_recovery::{restore_lkg, RecoveryEvidence, RecoveryHardware, RecoveryTarget},
    };
    use std::sync::Mutex;

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let root = std::env::temp_dir()
                .join(format!("arc-tuning-lkg-test-{:032x}", rand::random::<u128>()));
            std::fs::create_dir(&root).unwrap();
            Self(root)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            if self.0.parent() == Some(std::env::temp_dir().as_path()) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    const DEVICE: &str = "pci:0x00008086:0x0000e20b@3:0.0";

    fn tuple() -> LkgTuple {
        LkgTuple {
            core_offset_mhz: Some(150.0),
            power_limit_raw: Some(115.0),
            volt_offset_raw: Some(-0.05),
            vram_freq_raw: Some(0.0),
            fan_mode: Some("auto".into()),
            vf_curve: Some(vec![
                VfCurvePoint { voltage_v: 0.7, freq_mhz: 1200.0 },
                VfCurvePoint { voltage_v: 0.9, freq_mhz: 2800.0 },
            ]),
        }
    }

    fn entry(run_id: &str, verified_at: &str) -> LkgEntry {
        LkgEntry {
            run_id: run_id.into(), session_id: session_id().into(),
            verified_at: verified_at.into(), outcome: "passed".into(),
            core_offset_mhz: Some(150.0), power_limit_raw: Some(115.0),
            volt_offset_raw: Some(-0.05), vram_freq_raw: Some(0.0),
            fan_mode: Some("auto".into()), vf_curve: None,
        }
    }

    fn store(temp: &Temp) -> TuningLkgStore { TuningLkgStore::new(temp.0.clone()).unwrap() }

    #[test]
    fn the_session_id_is_the_wall_clock_and_the_process_id() {
        struct FixedClock(u64);
        impl TdrClock for FixedClock {
            fn uptime_ms(&self) -> u64 { 0 }
            fn wall_ms(&self) -> u64 { self.0 }
        }
        assert_eq!(session_id_from(&FixedClock(1_766_000_000_123)),
            format!("1766000000123-{}", std::process::id()));
        // The process's own id is computed once and stays stable.
        assert_eq!(session_id(), session_id());
    }

    #[test]
    fn a_passed_validation_writes_one_entry_for_the_current_session() {
        let temp = Temp::new();
        let store = store(&temp);
        // A missing document reads as empty and is never created by a read.
        assert_eq!(store.document().unwrap(), LkgDocument::empty());
        assert!(!store.path().exists());
        assert!(session_lkg(&store, DEVICE).is_none());

        let written = record_lkg(&store, DEVICE, "stability-1", &tuple()).unwrap().unwrap();
        assert_eq!(written["outcome"], json!("passed"));
        assert_eq!(written["sessionId"], json!(session_id()));
        assert_eq!(written["runId"], json!("stability-1"));

        let document = store.document().unwrap();
        assert_eq!(document.schema_version, LKG_SCHEMA_VERSION);
        assert_eq!(document.devices.len(), 1);
        let stored = document.devices.get(DEVICE).unwrap();
        assert_eq!(stored.outcome, "passed");
        assert_eq!(stored.session_id, session_id());
        assert!(!stored.verified_at.is_empty());
        assert_eq!(stored.tuple(), tuple());
        // The seam sees exactly this session's tuple as JSON.
        let value = session_lkg(&store, DEVICE).unwrap();
        assert_eq!(value["coreOffsetMhz"], json!(150.0));
        assert_eq!(value["powerLimitRaw"], json!(115.0));
        assert_eq!(value["fanMode"], json!("auto"));
        assert_eq!(value["vfCurve"], json!([
            {"voltageV": 0.7, "freqMhz": 1200.0},
            {"voltageV": 0.9, "freqMhz": 2800.0},
        ]));
        // The schema is exactly the documented shape: no extra keys.
        let raw: Value = serde_json::from_slice(&std::fs::read(store.path()).unwrap()).unwrap();
        assert_eq!(raw.as_object().unwrap().keys().collect::<Vec<_>>(),
            vec!["schemaVersion", "devices"]);
        for key in ["runId", "sessionId", "verifiedAt", "outcome", "coreOffsetMhz",
            "powerLimitRaw", "voltOffsetRaw", "vramFreqRaw", "fanMode", "vfCurve"] {
            assert!(raw["devices"][DEVICE].get(key).is_some(), "the schema must carry {key}");
        }
    }

    #[test]
    fn a_tuple_recorded_in_a_previous_session_never_resolves_as_the_session_lkg() {
        let temp = Temp::new();
        let store = store(&temp);
        let mut previous = entry("stability-1", "2026-01-01T00:00:00.000Z");
        previous.session_id = "1-1".into();
        write_entry(&store, DEVICE, &previous).unwrap();
        assert!(store.entry(DEVICE).unwrap().is_some(), "the record itself is kept");
        assert!(session_entry(&store, DEVICE).unwrap().is_none(),
            "another session's tuple is not this session's evidence");
        assert!(session_lkg(&store, DEVICE).is_none());
        let note = unavailable_note(&store, DEVICE).unwrap();
        assert!(note.contains("session 1-1"), "{note}");

        // The same adapter, re-verified in this session, becomes usable.
        record_lkg(&store, DEVICE, "stability-2", &tuple()).unwrap();
        assert!(session_lkg(&store, DEVICE).is_some());
        assert_eq!(store.document().unwrap().devices.len(), 1, "per-device replace");
        assert_eq!(store.entry(DEVICE).unwrap().unwrap().run_id, "stability-2");
    }

    #[test]
    fn a_non_pass_record_is_never_a_session_lkg_and_cannot_be_written() {
        let temp = Temp::new();
        let store = store(&temp);
        let mut warning = entry("stability-1", "2026-01-01T00:00:00.000Z");
        warning.outcome = "warning".into();
        assert!(write_entry(&store, DEVICE, &warning).is_err());
        assert!(!store.path().exists());
        // Hand-written non-pass content is readable but never restorable.
        std::fs::write(store.path(), serde_json::to_vec(&json!({
            "schemaVersion": 1, "devices": {DEVICE: warning},
        })).unwrap()).unwrap();
        assert!(session_lkg(&store, DEVICE).is_none());
        let note = unavailable_note(&store, DEVICE).unwrap();
        assert!(note.contains("not a validation pass"), "{note}");
    }

    #[test]
    fn a_corrupt_or_future_document_is_reported_and_never_overwritten() {
        let temp = Temp::new();
        let store = store(&temp);
        for bytes in [
            b"broken".as_slice(),
            br#"{"schemaVersion":2,"devices":{}}"#.as_slice(),
            br#"{"schemaVersion":1,"devices":[],"extra":true}"#.as_slice(),
            br#"{"schemaVersion":1,"devices":{"pci:x":{"runId":"r","sessionId":"s","verifiedAt":"t","outcome":"passed","surprise":1}}}"#.as_slice(),
        ] {
            std::fs::write(store.path(), bytes).unwrap();
            assert!(store.document().is_err(), "{bytes:?}");
            assert!(session_entry(&store, DEVICE).is_err());
            assert!(session_lkg(&store, DEVICE).is_none(), "a corrupt store falls back to stock");
            assert!(record_lkg(&store, DEVICE, "stability-1", &tuple()).is_err());
            assert_eq!(std::fs::read(store.path()).unwrap(), bytes, "the document is never overwritten");
            assert!(unavailable_note(&store, DEVICE).unwrap().contains("unavailable"));
        }
    }

    #[test]
    fn the_store_is_bounded_to_eight_adapters_and_evicts_the_least_recently_verified() {
        let temp = Temp::new();
        let store = store(&temp);
        for index in 0..9 {
            let key = format!("pci:0x00008086:0x0000e20b@{index}:0.0");
            let entry = entry(&format!("run-{index}"), &format!("2026-01-01T00:00:0{index}.000Z"));
            write_entry(&store, &key, &entry).unwrap();
        }
        let document = store.document().unwrap();
        assert_eq!(document.devices.len(), LKG_MAX_DEVICES);
        assert!(!document.devices.contains_key("pci:0x00008086:0x0000e20b@0:0.0"),
            "the least recently verified adapter is evicted");
        assert!(document.devices.contains_key("pci:0x00008086:0x0000e20b@8:0.0"),
            "the just-verified adapter survives");

        // Re-verifying an adapter replaces its record in place: the store is
        // still full, nothing is evicted and the run id is the newest one.
        let refreshed = entry("run-1-new", "2026-01-01T00:01:00.000Z");
        write_entry(&store, "pci:0x00008086:0x0000e20b@1:0.0", &refreshed).unwrap();
        let document = store.document().unwrap();
        assert_eq!(document.devices.len(), LKG_MAX_DEVICES, "a replace never grows the store");
        assert_eq!(document.devices.get("pci:0x00008086:0x0000e20b@1:0.0").unwrap().run_id, "run-1-new");

        // A new adapter now evicts the least recently verified one - which is
        // not the adapter that was just refreshed.
        let newest = entry("run-9", "2026-01-01T00:02:00.000Z");
        write_entry(&store, "pci:0x00008086:0x0000e20b@9:0.0", &newest).unwrap();
        let document = store.document().unwrap();
        assert_eq!(document.devices.len(), LKG_MAX_DEVICES);
        assert!(!document.devices.contains_key("pci:0x00008086:0x0000e20b@2:0.0"),
            "the next least recently verified adapter is evicted");
        assert!(document.devices.contains_key("pci:0x00008086:0x0000e20b@1:0.0"),
            "a refreshed adapter is not the victim");
        assert!(document.devices.contains_key("pci:0x00008086:0x0000e20b@8:0.0"));
        assert!(document.devices.contains_key("pci:0x00008086:0x0000e20b@9:0.0"));
    }

    fn live_state() -> Value {
        json!({
            "powerLimitW": 100.0,
            "gpuVoltOffsetV": 0.0,
            "gpuFreqOffsetMhz": 150.0,
            "tempLimitC": 90.0,
            "vramFreqOffsetGts": 0.0,
            "vfCurve": [{"voltageV": 0.7, "freqMhz": 1200}, {"voltageV": 0.9, "freqMhz": 2800}],
            "vfCurveDefault": [{"voltageV": 0.7, "freqMhz": 1200}, {"voltageV": 0.9, "freqMhz": 2800}],
            "fanMode": "auto",
        })
    }

    fn live_entry(state: &Value) -> LkgEntry {
        let tuple = LkgTuple::from_state(state);
        LkgEntry {
            run_id: "run-1".into(), session_id: session_id().into(),
            verified_at: "2026-01-01T00:00:00.000Z".into(), outcome: "passed".into(),
            core_offset_mhz: tuple.core_offset_mhz, power_limit_raw: tuple.power_limit_raw,
            volt_offset_raw: tuple.volt_offset_raw, vram_freq_raw: tuple.vram_freq_raw,
            fan_mode: tuple.fan_mode, vf_curve: tuple.vf_curve,
        }
    }

    #[test]
    fn the_tuple_decodes_the_same_raw_state_the_recovery_read_returns() {
        let state = live_state();
        let tuple = LkgTuple::from_state(&state);
        assert_eq!(tuple.core_offset_mhz, Some(150.0));
        assert_eq!(tuple.power_limit_raw, Some(100.0));
        assert_eq!(tuple.volt_offset_raw, Some(0.0));
        assert_eq!(tuple.vram_freq_raw, Some(0.0));
        assert_eq!(tuple.fan_mode.as_deref(), Some("auto"));
        assert_eq!(tuple.vf_curve.as_ref().map(Vec::len), Some(2));
        // The two apply writes: scalars first, the curve alone second.
        assert_eq!(tuple.settings().unwrap(), json!({
            "powerLimitW": 100.0, "gpuVoltOffsetV": 0.0, "gpuFreqOffsetMhz": 150.0,
            "vramFreqOffsetGts": 0.0, "fanMode": "auto",
        }));
        // The curve write is a REFERENCE write, never the recorded points on
        // their own: the driver may have re-solved the origin since, and the
        // apply path refuses an absolute origin-bound curve.
        let live: Vec<VfCurvePoint> =
            serde_json::from_value(state["vfCurve"].clone()).unwrap();
        assert_eq!(tuple.curve_settings(Some(&live), None).unwrap().unwrap(), json!({
            "vfCurve": [
                {"voltageV": 0.7, "freqMhz": 1200.0}, {"voltageV": 0.9, "freqMhz": 2800.0},
            ],
            "vfCurveBaseline": [
                {"voltageV": 0.7, "freqMhz": 1200.0}, {"voltageV": 0.9, "freqMhz": 2800.0},
            ],
            "vfCurveSearchAdmission": true,
        }));
        // A recorded curve that IS the driver's stock curve is a reset: the
        // flag says which write it is, and no baseline is invented.
        assert_eq!(tuple.curve_settings(Some(&live), Some(&live)).unwrap().unwrap(), json!({
            "vfCurve": [
                {"voltageV": 0.7, "freqMhz": 1200.0}, {"voltageV": 0.9, "freqMhz": 2800.0},
            ],
            "vfCurveResetToDefault": true,
        }));
        // Without a live baseline a recorded curve cannot be written at all:
        // there is no safe absolute fallback.
        let error = tuple.curve_settings(None, None).unwrap_err();
        assert!(error.contains("live baseline"), "{error}");
        let shorter = vec![VfCurvePoint { voltage_v: 0.7, freq_mhz: 1200.0 }];
        let error = tuple.curve_settings(Some(&shorter), None).unwrap_err();
        assert!(error.contains("does not match"), "{error}");

        // An unreadable state records nothing rather than inventing zeros.
        let empty = LkgTuple::from_state(&json!({"powerLimitW": Value::Null}));
        assert!(empty.is_empty());
        assert!(empty.settings().is_none());
        assert!(empty.curve_settings(None, None).unwrap().is_none());
    }

    #[test]
    fn live_matches_proves_every_recorded_value_and_refuses_an_unreadable_one() {
        let state = live_state();
        let recorded = live_entry(&state);
        assert!(live_matches(&recorded, &state), "the recorded tuple must verify against itself");

        let mut changed = state.clone();
        changed["gpuFreqOffsetMhz"] = json!(125.0);
        assert!(!live_matches(&recorded, &changed));
        let mut changed = state.clone();
        changed["powerLimitW"] = json!(105.0);
        assert!(!live_matches(&recorded, &changed));
        let mut changed = state.clone();
        changed["fanMode"] = json!("fixed");
        assert!(!live_matches(&recorded, &changed));
        // An unreadable live control can never prove the restore.
        let mut unreadable = state.clone();
        unreadable["powerLimitW"] = Value::Null;
        assert!(!live_matches(&recorded, &unreadable));
        let mut no_curve = state.clone();
        no_curve["vfCurve"] = Value::Null;
        assert!(!live_matches(&recorded, &no_curve));
        // The curve keeps the documented origin tolerance: a common shift is
        // inside it, a real retune is not.
        let mut shifted = state.clone();
        shifted["vfCurve"] = json!([
            {"voltageV": 0.8, "freqMhz": 1200}, {"voltageV": 1.0, "freqMhz": 2800},
        ]);
        assert!(live_matches(&recorded, &shifted));
        let mut retuned = state.clone();
        retuned["vfCurve"] = json!([
            {"voltageV": 0.7, "freqMhz": 1200}, {"voltageV": 0.9, "freqMhz": 2900},
        ]);
        assert!(!live_matches(&recorded, &retuned), "a 100 MHz change is not an adoption");
        // A record with nothing recorded proves nothing.
        let empty = LkgEntry { core_offset_mhz: None, power_limit_raw: None, volt_offset_raw: None,
            vram_freq_raw: None, fan_mode: None, vf_curve: None, ..recorded.clone() };
        assert!(!live_matches(&empty, &state));
    }

    /// D4: the LKG read-back accepts the DOCUMENTED adoption allowance - the
    /// driver re-solves the simplified table when the recorded curve is written
    /// again - and refuses anything beyond it. The stock proof stays exact.
    #[test]
    fn the_lkg_read_back_accepts_a_driver_re_solve_within_the_adoption_allowance() {
        let state = live_state();
        let recorded = live_entry(&state);
        // A re-solve inside max(50 MHz, one device step) per point plus the
        // documented 150 mV common origin is the same tuple.
        let mut resolved = state.clone();
        resolved["vfCurve"] = json!([
            {"voltageV": 0.80, "freqMhz": 1250},
            {"voltageV": 1.00, "freqMhz": 2850},
        ]);
        assert!(live_matches(&recorded, &resolved),
            "a 50 MHz / +100 mV re-solve is the recorded tuple");
        // The origin allowance is inclusive and still bounded.
        let mut at_origin = state.clone();
        at_origin["vfCurve"] = json!([
            {"voltageV": 0.85, "freqMhz": 1200}, {"voltageV": 1.05, "freqMhz": 2800},
        ]);
        assert!(live_matches(&recorded, &at_origin), "150 mV of common drift is allowed");
        let mut past_origin = state.clone();
        past_origin["vfCurve"] = json!([
            {"voltageV": 0.90, "freqMhz": 1200}, {"voltageV": 1.10, "freqMhz": 2800},
        ]);
        assert!(!live_matches(&recorded, &past_origin), "200 mV of drift is not");
        // 700 MHz is a different curve, not a re-solve.
        let mut different = state.clone();
        different["vfCurve"] = json!([
            {"voltageV": 0.7, "freqMhz": 1900}, {"voltageV": 0.9, "freqMhz": 3500},
        ]);
        assert!(!live_matches(&recorded, &different), "700 MHz is a retune");
        // The dirty shape of the same 700 MHz curve: only the TOP point moved.
        let mut top = state.clone();
        top["vfCurve"] = json!([
            {"voltageV": 0.7, "freqMhz": 1200}, {"voltageV": 0.9, "freqMhz": 3500},
        ]);
        assert!(!live_matches(&recorded, &top), "the top point is checked too");
        // The allowance is max(50 MHz, one device step): a 100 MHz step device
        // adopts a 100 MHz re-solve, a 10 MHz step device does not.
        let wide = json!({
            "powerLimitW": 100.0, "gpuVoltOffsetV": 0.0, "gpuFreqOffsetMhz": 150.0,
            "tempLimitC": 90.0, "vramFreqOffsetGts": 0.0, "fanMode": "auto",
            "vfCurve": [{"voltageV": 0.7, "freqMhz": 1300}, {"voltageV": 0.9, "freqMhz": 2900}],
            "vfCurveRange": {"frequencyStepMhz": 100.0},
        });
        assert!(live_matches(&recorded, &wide), "one 100 MHz step is adopted");
        let narrow = json!({
            "powerLimitW": 100.0, "gpuVoltOffsetV": 0.0, "gpuFreqOffsetMhz": 150.0,
            "tempLimitC": 90.0, "vramFreqOffsetGts": 0.0, "fanMode": "auto",
            "vfCurve": [{"voltageV": 0.7, "freqMhz": 1300}, {"voltageV": 0.9, "freqMhz": 2900}],
            "vfCurveRange": {"frequencyStepMhz": 10.0},
        });
        assert!(!live_matches(&recorded, &narrow), "a 10 MHz step device gets 50 MHz");
        // A live curve that is not a valid ordered native curve is never an
        // adoption, however close its numbers are.
        let mut unordered = state.clone();
        unordered["vfCurve"] = json!([
            {"voltageV": 0.9, "freqMhz": 1200}, {"voltageV": 0.7, "freqMhz": 2800},
        ]);
        assert!(!live_matches(&recorded, &unordered), "an unordered curve proves nothing");
        // The STOCK rule is untouched: the same allowance-shaped pair that the
        // LKG proof adopts is still not stock, because stock is the driver's own
        // table and not an adopted variant of it. (tuning_recovery's own exact
        // rule is pinned by its tests.)
        let stock = vec![
            VfCurvePoint { voltage_v: 0.7, freq_mhz: 1200.0 },
            VfCurvePoint { voltage_v: 0.9, freq_mhz: 2800.0 },
        ];
        let adopted = vec![
            VfCurvePoint { voltage_v: 0.80, freq_mhz: 1250.0 },
            VfCurvePoint { voltage_v: 1.00, freq_mhz: 2850.0 },
        ];
        assert!(auto_oc::vf_lkg_curve_matches(&stock, &adopted, 0.0),
            "the LKG proof adopts it");
        assert!(!auto_oc::vf_restore_curve_matches(&stock, &adopted),
            "the stock proof stays exact");
        let one_mhz = vec![
            VfCurvePoint { voltage_v: 0.7, freq_mhz: 1200.0 },
            VfCurvePoint { voltage_v: 0.9, freq_mhz: 2801.0 },
        ];
        assert!(!auto_oc::vf_restore_curve_matches(&stock, &one_mhz),
            "a single MHz is still not the driver's stock curve");
    }

    /// Fake apply FIFO: every write is recorded; a given write index fails so
    /// the stop-at-first-failure rule is observable. `state` is the fresh live
    /// read the curve write is rebased onto.
    struct FakeApply { row: Value, writes: Mutex<Vec<Value>>, fail_on: usize, state: Value }

    impl RecoveryHardware for FakeApply {
        fn inventory(&self) -> Result<Vec<Value>, String> { Ok(vec![self.row.clone()]) }
        fn evidence(&self, _: &RecoveryTarget) -> Result<RecoveryEvidence, String> {
            Err("unused".into())
        }
        fn read_state(&self, _: &RecoveryTarget) -> Result<Value, String> {
            Ok(self.state.clone())
        }
        fn driver_reset(&self, _: &RecoveryTarget) -> Result<DriverReset, String> {
            Err("unused".into())
        }
        fn patch_reset(&self, _: &RecoveryTarget, settings: &Value) -> Result<Value, String> {
            let mut writes = self.writes.lock().unwrap();
            writes.push(settings.clone());
            if writes.len() == self.fail_on { return Err("the driver refused the write".into()); }
            Ok(json!({}))
        }
        fn wait_idle(&self, _: std::time::Duration) -> bool { true }
        fn write_in_flight(&self) -> bool { false }
    }

    fn row() -> Value {
        json!({
            "id": 1, "name": "Intel Arc B580",
            "pciVendorId": "0x00008086", "pciDeviceId": "0x0000e20b",
            "bdf": {"bus": 3, "device": 0, "function": 0},
            "luid": "0x00000001:0x00000001",
            "deviceKey": DEVICE,
        })
    }

    /// The live read a curve restore is rebased onto: the recorded tuple's curve
    /// is live, and the driver's stock table is a different (stock) curve.
    fn live_state_with_stock(stock: Value) -> Value {
        json!({
            "vfCurve": [
                {"voltageV": 0.7, "freqMhz": 1200.0}, {"voltageV": 0.9, "freqMhz": 2800.0},
            ],
            "vfCurveDefault": stock,
        })
    }

    fn stock_curve() -> Value {
        json!([
            {"voltageV": 0.65, "freqMhz": 1100.0}, {"voltageV": 0.85, "freqMhz": 2600.0},
        ])
    }

    fn apply(fail_on: usize) -> FakeApply {
        FakeApply {
            row: row(), writes: Mutex::new(Vec::new()), fail_on,
            state: live_state_with_stock(stock_curve()),
        }
    }

    #[test]
    fn restore_lkg_is_scalars_first_then_a_referenced_curve_write() {
        let target = RecoveryTarget::resolve_in(&[row()], DEVICE).unwrap();
        let hardware = apply(usize::MAX);
        restore_lkg(&hardware, &target, &tuple()).unwrap();
        let writes = hardware.writes.lock().unwrap().clone();
        assert_eq!(writes.len(), 2, "at most two applies");
        assert!(writes[0].get("vfCurve").is_none(), "the curve is its own write");
        assert_eq!(writes[0]["gpuFreqOffsetMhz"], json!(150.0));
        assert_eq!(writes[0]["powerLimitW"], json!(115.0));
        assert_eq!(writes[0]["fanMode"], json!("auto"));
        // D3: the curve write is REFERENCED, never absolute. The baseline is the
        // fresh live read and the write carries the tuner admission flag, so the
        // driver rebases the recorded curve onto the origin it actually has.
        assert_eq!(writes[1], json!({
            "vfCurve": [
                {"voltageV": 0.7, "freqMhz": 1200.0}, {"voltageV": 0.9, "freqMhz": 2800.0},
            ],
            "vfCurveBaseline": [
                {"voltageV": 0.7, "freqMhz": 1200.0}, {"voltageV": 0.9, "freqMhz": 2800.0},
            ],
            "vfCurveSearchAdmission": true,
        }));
        assert_ne!(writes[1], json!({"vfCurve": [
            {"voltageV": 0.7, "freqMhz": 1200.0}, {"voltageV": 0.9, "freqMhz": 2800.0},
        ]}), "an absolute origin-bound curve is never written");

        // Scalars only and curve only are one write each.
        let hardware = apply(usize::MAX);
        restore_lkg(&hardware, &target, &LkgTuple { vf_curve: None, ..tuple() }).unwrap();
        assert_eq!(hardware.writes.lock().unwrap().len(), 1);
        let hardware = apply(usize::MAX);
        restore_lkg(&hardware, &target, &LkgTuple { core_offset_mhz: None, power_limit_raw: None,
            volt_offset_raw: None, vram_freq_raw: None, fan_mode: None, ..tuple() }).unwrap();
        let writes = hardware.writes.lock().unwrap().clone();
        assert_eq!(writes.len(), 1);
        assert!(writes[0].get("vfCurveBaseline").is_some(),
            "a curve-only restore is the referenced write");
    }

    /// D3: a recorded curve that IS the driver's stock curve restores by reset
    /// intent. Writing it as a custom curve would be the same shape the apply
    /// path refuses, and the flag is what tells recovery which write it is.
    #[test]
    fn restore_lkg_uses_reset_intent_when_the_recorded_curve_is_stock_equivalent() {
        let target = RecoveryTarget::resolve_in(&[row()], DEVICE).unwrap();
        let recorded = json!([
            {"voltageV": 0.7, "freqMhz": 1200.0}, {"voltageV": 0.9, "freqMhz": 2800.0},
        ]);
        // The live read says the driver's own stock table IS the recorded curve.
        let hardware = FakeApply {
            row: row(), writes: Mutex::new(Vec::new()), fail_on: usize::MAX,
            state: live_state_with_stock(recorded.clone()),
        };
        restore_lkg(&hardware, &target, &tuple()).unwrap();
        let writes = hardware.writes.lock().unwrap().clone();
        assert_eq!(writes.len(), 2, "scalars, then the curve write");
        assert_eq!(writes[1], json!({
            "vfCurve": recorded,
            "vfCurveResetToDefault": true,
        }));
        assert!(writes[1].get("vfCurveBaseline").is_none(),
            "reset intent and a baseline are mutually exclusive");
        assert!(writes[1].get("vfCurveSearchAdmission").is_none());
    }

    /// D3: without a readable live curve there is no reference to rebase onto,
    /// and an absolute write is prohibited - so the restore fails loudly instead.
    #[test]
    fn restore_lkg_refuses_a_curve_write_without_a_matching_live_baseline() {
        let target = RecoveryTarget::resolve_in(&[row()], DEVICE).unwrap();
        let unreadable = FakeApply {
            row: row(), writes: Mutex::new(Vec::new()), fail_on: usize::MAX,
            state: json!({"vfCurve": Value::Null, "vfCurveDefault": null}),
        };
        let error = restore_lkg(&unreadable, &target, &tuple()).unwrap_err();
        assert!(error.contains("live baseline"), "{error}");
        let writes = unreadable.writes.lock().unwrap().clone();
        assert_eq!(writes.len(), 1, "the scalars landed; the curve was never written");
        assert!(writes.iter().all(|write| write.get("vfCurve").is_none()),
            "no absolute curve may be written when the baseline is unreadable");

        // A live curve of a different length is the same refusal: the driver
        // would reject the reference and the recorded points are not a fallback.
        let mismatched = FakeApply {
            row: row(), writes: Mutex::new(Vec::new()), fail_on: usize::MAX,
            state: json!({
                "vfCurve": [{"voltageV": 0.7, "freqMhz": 1200.0}],
                "vfCurveDefault": stock_curve(),
            }),
        };
        let error = restore_lkg(&mismatched, &target, &tuple()).unwrap_err();
        assert!(error.contains("does not match"), "{error}");
        assert_eq!(mismatched.writes.lock().unwrap().len(), 1);
    }

    #[test]
    fn restore_lkg_stops_at_the_first_failed_write() {
        let target = RecoveryTarget::resolve_in(&[row()], DEVICE).unwrap();
        let hardware = apply(1);
        let error = restore_lkg(&hardware, &target, &tuple()).unwrap_err();
        assert_eq!(error, "the driver refused the write");
        assert_eq!(hardware.writes.lock().unwrap().len(), 1,
            "the curve is never attempted after the scalars failed");

        let hardware = apply(2);
        let error = restore_lkg(&hardware, &target, &tuple()).unwrap_err();
        assert_eq!(error, "the driver refused the write");
        assert_eq!(hardware.writes.lock().unwrap().len(), 2,
            "the curve failure is reported instead of being retried");
        assert!(hardware.writes.lock().unwrap()[1].get("vfCurve").is_some(),
            "the second write is the curve");
    }
}
