//! Best-effort, privacy-filtered record of the native boot coordinator.
//! No profile, path, device identity, free-form message or settings value is stored.
use super::{host_apply::BootApplyReport, store_file, sysman_voltage::FAILURE_SITES};
use serde::Serialize;
use serde_json::{json, Value};
use std::{fs::{self, File, OpenOptions}, io::Write, path::{Path, PathBuf}};

pub const FILE_NAME: &str = "BootApplyDiagnostics.json";
const MAX_BYTES: usize = 65536;
const MAX_EVENTS: usize = 24;
const MAX_CONTROLS: usize = 16;
const MAX_SUMMARIES: usize = 128;
const MAX_SYSMAN_CONTEXTS: usize = 8;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ControlSummary {
    entry_index: usize,
    control: &'static str,
    at_ms: u64,
    ok: Option<bool>,
    error_code: Option<&'static str>,
    stage: Option<&'static str>,
    state_may_have_changed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sysman_stage: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sysman_context: Option<super::sysman_voltage::SysmanContext>,
    /// Monotonic write order. Two summaries can share one millisecond, and an
    /// in-place update keeps its vector position, so neither timestamp nor
    /// position alone can identify the pair that is oldest.
    #[serde(skip)]
    written_seq: u64,
}

// Keep this in sync with gpu_apply, VF, Sysman and preflight producers. Only
// fixed literals are emitted; arbitrary driver/user strings never cross here.
fn known_code(code: &str) -> Option<&'static str> {
    match code {
        "waiver-not-set" => Some("waiver-not-set"), "locked-mode" => Some("locked-mode"),
        "reset-required" => Some("reset-required"), "unavailable-symbol" => Some("unavailable-symbol"),
        "readback-unstable" => Some("readback-unstable"), "permission-denied" => Some("permission-denied"),
        "driver-adjustment-out-of-range" => Some("driver-adjustment-out-of-range"),
        "refusal-cache-unavailable" => Some("refusal-cache-unavailable"),
        "cleanup-pending" => Some("cleanup-pending"), "stale-state" => Some("stale-state"),
        "readback-unavailable" => Some("readback-unavailable"),
        "io-failed" => Some("io-failed"), "unsupported" => Some("unsupported"),
        "out-of-range" => Some("out-of-range"), "waiver-required" => Some("waiver-required"),
        "stale-target" => Some("stale-target"), "not-available" => Some("not-available"),
        "invalid-argument" => Some("invalid-argument"), "unknown" => Some("unknown"),
        "access-denied" => Some("access-denied"), "driver-error" => Some("driver-error"),
        "timeout" => Some("timeout"), "readback-unverified" => Some("readback-unverified"),
        "dependency-failed" => Some("dependency-failed"),
        "driver-invalid-readback" => Some("driver-invalid-readback"), "driver-noop" => Some("driver-noop"),
        _ => (0..=0x32).map(|n| super::sysman_voltage::describe_ze_result(0x7800_0000 + n))
            .chain([super::sysman_voltage::describe_ze_result(0x7000_0001),
                super::sysman_voltage::describe_ze_result(0x7001_0001),
                super::sysman_voltage::describe_ze_result(0x7fff_fffe)])
            .find(|known| *known == code),
    }
}

/// Coarse stage per fixed Sysman site, parallel to FAILURE_SITES. The
/// compile-time assertion below rejects a site added without a mapping.
const SYSMAN_COARSE: [&str; 9] = [
    "read", "preflight", "preflight", "preflight", "write", "write", "write", "readback", "verify",
];
const _: () = assert!(SYSMAN_COARSE.len() == FAILURE_SITES.len());

/// The nine fixed Sysman failure sites, allowlisted from the producer table.
/// Anything else is an arbitrary string and is dropped, exactly like an
/// unknown error code.
fn known_sysman_stage(stage: &str) -> Option<&'static str> {
    FAILURE_SITES.iter().copied().find(|site| *site == stage)
}

/// Map the promoted Sysman site into the coarse stage vocabulary the summary
/// already publishes. Sysman failures previously left it null because the
/// setter names could not be expressed by that allowlist. There is deliberately
/// no catch-all: an unmapped site is `None` and fails
/// `the_coarse_stage_table_covers_every_producer_literal` instead of being
/// silently published as `verify`.
fn coarse_stage_for_sysman(stage: &'static str) -> Option<&'static str> {
    FAILURE_SITES.iter().position(|site| *site == stage).map(|index| SYSMAN_COARSE[index])
}

fn context_number(context: &serde_json::Map<String, Value>, key: &str) -> Option<f64> {
    context.get(key).and_then(Value::as_f64).filter(|value| value.is_finite())
}

/// Read only the ten fixed numeric slots. A string (or any non-number) becomes
/// null; the hostile value itself never crosses into the summary.
fn sysman_context_from(item: &Value) -> Option<super::sysman_voltage::SysmanContext> {
    let context = item.get("sysmanContext")?.as_object()?;
    Some(super::sysman_voltage::SysmanContext {
        scale: context_number(context, "scale"),
        requested_offset_v: context_number(context, "requestedOffsetV"),
        offset_v: context_number(context, "offsetV"),
        target_v: context_number(context, "targetV"),
        target_native: context_number(context, "targetNative"),
        offset_native: context_number(context, "offsetNative"),
        frequency_target_mhz: context_number(context, "frequencyTargetMhz"),
        baseline_target_native: context_number(context, "baselineTargetNative"),
        baseline_offset_native: context_number(context, "baselineOffsetNative"),
        baseline_frequency_mhz: context_number(context, "baselineFrequencyMhz"),
    })
}

/// Who performs the boot apply in this process. The installed logon task runs
/// the host elevated; an unelevated packaged run performs no apply at all, and a
/// silent absence of evidence is exactly what made the last field report hard to
/// read. Recording the owner keeps a no-op run distinguishable from a run that
/// never reached the coordinator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Owner {
    kind: &'static str,
    reason: Option<&'static str>,
}

impl Owner {
    /// This process owns the boot apply.
    pub const NATIVE: Owner = Owner { kind: "native", reason: None };
    /// This packaged process is not elevated, so it performs no apply.
    pub const UNELEVATED: Owner = Owner { kind: "none", reason: Some("unelevated") };
}

const SKIPPED_PHASE: &str = "boot-apply-skipped";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    schema_version: u8,
    app_version: &'static str,
    build_kind: &'static str,
    owner: &'static str,
    owner_reason: Option<&'static str>,
    started_at_ms: u64,
    status: String,
    registration: &'static str,
    events_dropped: usize,
    events: Vec<Value>,
    control_summaries: Vec<ControlSummary>,
    control_summaries_truncated: usize,
    /// True when a write evicted the oldest observations to fit MAX_BYTES. The
    /// newest summary and its context always survive, so a support reader can
    /// tell a complete file from a trimmed one.
    truncated: bool,
    #[serde(skip)]
    sysman_context_ring: Vec<(usize, &'static str)>,
    /// The write counter for `ControlSummary::written_seq`.
    #[serde(skip)]
    summary_seq: u64,
    /// The summary written last. It is exempt from eviction: the failure being
    /// persisted must survive the trim, whatever its timestamp or position.
    #[serde(skip)]
    last_summary: Option<(usize, &'static str)>,
}

impl Snapshot {
    fn new(build: &str, owner: Owner, now: u64) -> Self {
        let mut snapshot = Self {
            schema_version: 3, app_version: env!("CARGO_PKG_VERSION"),
            build_kind: match build { "portable" => "portable", "installed" => "installed", "dev" => "dev", _ => "unknown" },
            owner: owner.kind, owner_reason: owner.reason,
            started_at_ms: now,
            // A process that owns no apply is not "starting": it will never
            // publish a report, and that must be readable, not ambiguous.
            status: if owner.kind == "native" { "starting" } else { "not-run" }.into(),
            registration: "not-observed",
            events_dropped: 0, events: Vec::new(), control_summaries: Vec::new(),
            control_summaries_truncated: 0, truncated: false, sysman_context_ring: Vec::new(),
            summary_seq: 0, last_summary: None,
        };
        snapshot.phase("startup-entered", now);
        if let Some(reason) = owner.reason { snapshot.skipped(reason, now); }
        snapshot
    }
    fn skipped(&mut self, reason: &'static str, at: u64) {
        self.push(json!({"phase":SKIPPED_PHASE,"atMs":at,"reason":reason}));
    }
    fn push(&mut self, event: Value) {
        // Preserve the initial startup witness and the most recent observations.
        if self.events.len() == MAX_EVENTS { self.events.remove(1); self.events_dropped += 1; }
        self.events.push(event);
    }
    fn phase(&mut self, phase: &str, at: u64) {
        let phase = match phase {
            "startup-entered" | "broker-ready" | "intent-enabled" | "intent-disabled" |
            "active-targets-found" | "targets-ready" | "targets-unavailable" |
            "target-blocked" | "preflight-started" | SKIPPED_PHASE => phase,
            _ => return,
        };
        self.push(json!({"phase":phase,"atMs":at}));
    }
    fn report(&mut self, report: &BootApplyReport, at: u64) {
        self.status = serde_json::to_value(report.status).ok().and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| "unknown".into());
        let entries: Vec<Value> = report.entries.iter().take(MAX_CONTROLS).map(|entry| {
            json!({"status":entry.status, "targetResolved":entry.target_key.is_some()})
        }).collect();
        self.push(json!({"phase":"report","atMs":at,"status":self.status,
            "entryCount":report.entries.len(),"entries":entries}));
    }
    fn controls(&mut self, index: usize, controls: &Value, at: u64) {
        let Some(map) = controls.as_object() else { return; };
        for (name, item) in map {
            let name = match name.as_str() {
                name @ ("powerLimitW" | "tempLimitC" | "gpuFreqOffsetMhz" | "gpuVoltOffsetV" |
                "vramFreqOffsetGts" | "fanMode" | "fanCurve" | "fixedFanPct" |
                "gpuLock" | "vfCurve" | "gpuVoltageOffsetV" | "gpuFrequencyOffsetMHz") => match name {
                    "powerLimitW" => "powerLimitW", "tempLimitC" => "tempLimitC",
                    "gpuFreqOffsetMhz" => "gpuFreqOffsetMhz", "gpuVoltOffsetV" => "gpuVoltOffsetV",
                    "vramFreqOffsetGts" => "vramFreqOffsetGts", "fanMode" => "fanMode",
                    "fanCurve" => "fanCurve", "fixedFanPct" => "fixedFanPct", "gpuLock" => "gpuLock",
                    "vfCurve" => "vfCurve", "gpuVoltageOffsetV" => "gpuVoltageOffsetV",
                    _ => "gpuFrequencyOffsetMHz",
                },
                _ => continue,
            };
            let code = item.get("errorCode").and_then(Value::as_str).and_then(known_code);
            let stage = match item.get("stage").and_then(Value::as_str) {
                Some("preflight") => Some("preflight"), Some("read") => Some("read"),
                Some("write") => Some("write"), Some("apply") => Some("apply"),
                Some("verify") => Some("verify"), Some("readback") => Some("readback"),
                Some("rollback") => Some("rollback"),
                _ => None,
            };
            let ok = item.get("ok").and_then(Value::as_bool);
            let is_voltage = matches!(name, "gpuVoltOffsetV" | "gpuVoltageOffsetV");
            // Failure-only and voltage-only: a successful write or a
            // non-voltage control never carries the Sysman diagnostic.
            let (sysman_stage, sysman_context) = if is_voltage && ok != Some(true) {
                let site = item.get("sysmanStage").and_then(Value::as_str).and_then(known_sysman_stage);
                (site, sysman_context_from(item))
            } else {
                (None, None)
            };
            // Promote the precise Sysman site into the coarse stage slot the
            // summary already publishes, so controlSummaries[].stage is no
            // longer null for a Sysman voltage failure.
            let stage = stage.or_else(|| sysman_stage.and_then(coarse_stage_for_sysman));
            let context_present = sysman_context.is_some();
            self.summary_seq = self.summary_seq.saturating_add(1);
            let summary = ControlSummary { entry_index: index, control: name, at_ms: at,
                ok, error_code: code, stage,
                state_may_have_changed: item.get("stateMayHaveChanged").and_then(Value::as_bool),
                sysman_stage, sysman_context, written_seq: self.summary_seq };
            if let Some(existing) = self.control_summaries.iter_mut().find(|s| s.entry_index == index && s.control == name) {
                *existing = summary;
            } else if self.control_summaries.len() < MAX_SUMMARIES {
                self.control_summaries.push(summary);
            } else {
                self.control_summaries_truncated = self.control_summaries_truncated.saturating_add(1);
                continue;
            }
            // Recorded only for a pair that really landed: this is the entry
            // the caller is writing and the one eviction must never drop.
            self.last_summary = Some((index, name));
            self.track_sysman_context(index, name, context_present);
        }
    }

    /// Keep at most MAX_SYSMAN_CONTEXTS contexts, dropping the oldest summary's
    /// context as a new one arrives (the same bounded-ring idea as events).
    fn track_sysman_context(&mut self, index: usize, control: &'static str, present: bool) {
        let key = (index, control);
        self.sysman_context_ring.retain(|existing| *existing != key);
        if !present { return; }
        self.sysman_context_ring.push(key);
        while self.sysman_context_ring.len() > MAX_SYSMAN_CONTEXTS {
            let evicted = self.sysman_context_ring.remove(0);
            if let Some(summary) = self.control_summaries.iter_mut()
                .find(|summary| (summary.entry_index, summary.control) == evicted) {
                summary.sysman_context = None;
            }
        }
    }
    /// Drop the oldest observation, in this order: a Sysman context first
    /// (never the newest), then the oldest event after the startup witness, then
    /// the oldest summary pair (never the newest). Returns false when only the
    /// newest of everything is left.
    fn evict_oldest(&mut self) -> bool {
        if self.sysman_context_ring.len() > 1 {
            let evicted = self.sysman_context_ring.remove(0);
            if let Some(summary) = self.control_summaries.iter_mut()
                .find(|summary| (summary.entry_index, summary.control) == evicted) {
                summary.sysman_context = None;
            }
            return true;
        }
        if self.events.len() > 2 {
            self.events.remove(1);
            self.events_dropped += 1;
            return true;
        }
        if self.control_summaries.len() > 1 {
            // Oldest by (observation time, write order) with the pair just
            // written exempted. Equal `at_ms` values are normal - one apply
            // writes all of its per-control results in the same millisecond -
            // and an in-place update keeps the pair wherever it already sits,
            // so neither timestamp nor position alone identifies the oldest.
            let oldest = self.control_summaries.iter().enumerate()
                .filter(|(_, summary)|
                    Some((summary.entry_index, summary.control)) != self.last_summary)
                .min_by_key(|(_, summary)| (summary.at_ms, summary.written_seq))
                .map(|(index, _)| index);
            let Some(oldest) = oldest else { return false; };
            self.control_summaries.remove(oldest);
            let retained: Vec<(usize, &'static str)> = self.sysman_context_ring.iter().copied()
                .filter(|key| self.control_summaries.iter().any(|summary|
                    (summary.entry_index, summary.control) == *key))
                .collect();
            self.sysman_context_ring = retained;
            return true;
        }
        false
    }
    /// Serialize the document within `limit`, evicting the oldest observations
    /// until it fits. The newest summary and every field on it are never
    /// rewritten, so the failure being written always survives; `truncated`
    /// records that older ones were dropped. Returns the error only if a
    /// document holding a single summary still cannot fit.
    fn fit_within(&mut self, limit: usize) -> Result<Vec<u8>, String> {
        loop {
            let bytes = serde_json::to_vec_pretty(self).map_err(|_| "diagnostic serialization failed")?;
            if bytes.len() <= limit { return Ok(bytes); }
            if !self.evict_oldest() { return Err("diagnostic exceeds size limit".into()); }
            self.truncated = true;
        }
    }
}

/// Exclusive sidecar handle prevents two cooperating host processes from
/// replacing one another's report. Failure disables diagnostics, not apply.
pub struct Diagnostic { root: PathBuf, _lock: File, snapshot: Snapshot }

#[derive(Debug)]
pub enum WorkerEvent {
    Phase(&'static str, u64),
    Controls(usize, Value, u64),
    Result(usize, Value, u64),
    Report(BootApplyReport, u64),
}

/// Drains accepted events in FIFO order until all senders are dropped.
pub fn deliver_events(receiver: std::sync::mpsc::Receiver<WorkerEvent>, mut deliver: impl FnMut(WorkerEvent)) {
    for event in receiver { deliver(event); }
}

impl Diagnostic {
    pub fn start(root: &Path, build: &str, owner: Owner, now: u64) -> Result<Self, String> {
        store_file::reject_reparse_components(root)?;
        fs::create_dir_all(root).map_err(|_| "diagnostic directory unavailable")?;
        let lock_path = root.join(".BootApplyDiagnostics.lock");
        store_file::reject_reparse_components(&lock_path)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(windows)]
        { use std::os::windows::fs::OpenOptionsExt; options.share_mode(0); }
        let lock = options.open(lock_path).map_err(|_| "diagnostic already in use or unavailable")?;
        let mut writer = Self { root: root.to_owned(), _lock: lock, snapshot: Snapshot::new(build, owner, now) };
        writer.persist()?;
        Ok(writer)
    }
    fn persist(&mut self) -> Result<(), String> {
        let bytes = self.snapshot.fit_within(MAX_BYTES)?;
        let destination = self.root.join(FILE_NAME);
        store_file::reject_reparse_components(&self.root)?;
        store_file::reject_reparse_components(&destination)?;
        let temp = self.root.join(format!(".boot-diagnostic-{:032x}.tmp", rand::random::<u128>()));
        let result = (|| {
            let mut file = OpenOptions::new().write(true).create_new(true).open(&temp).map_err(|_| "diagnostic temporary file unavailable")?;
            file.write_all(&bytes).and_then(|_| file.sync_all()).map_err(|_| "diagnostic write failed")?;
            drop(file);
            store_file::reject_reparse_components(&destination)?;
            store_file::atomic_replace(&temp, &destination)
        })();
        if result.is_err() { let _ = fs::remove_file(&temp); }
        result
    }
    pub fn phase(&mut self, phase: &str, now: u64) { self.snapshot.phase(phase, now); let _ = self.persist(); }
    pub fn report(&mut self, report: &BootApplyReport, now: u64) { self.snapshot.report(report, now); let _ = self.persist(); }
    pub fn controls(&mut self, index: usize, controls: &Value, now: u64) { self.snapshot.controls(index, controls, now); let _ = self.persist(); }
    pub fn result(&mut self, index: usize, result: &Value, now: u64) {
        self.snapshot.push(json!({"phase":"execution-result","atMs":now,"entryIndex":index,
            "ok":result.get("ok").and_then(Value::as_bool),
            "stateMayHaveChanged":result.get("stateMayHaveChanged").and_then(Value::as_bool)}));
        if let Some(controls) = result.get("perControl") { self.snapshot.controls(index, controls, now); }
        let _ = self.persist();
    }
    pub fn deliver(&mut self, event: WorkerEvent) {
        match event {
            WorkerEvent::Phase(phase, at) => self.phase(phase, at),
            WorkerEvent::Controls(index, controls, at) => self.controls(index, &controls, at),
            WorkerEvent::Result(index, result, at) => self.result(index, &result, at),
            WorkerEvent::Report(report, at) => self.report(&report, at),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fixed_igcl_and_sysman_result_vocabulary_is_preserved_without_free_text() {
        for raw in [0x4400_0008, 0x4400_0002, 0x4400_0006, 0x4400_0007,
            0x4000_000a, 0x4000_0006, 0x4000_000b] {
            let code = super::super::gpu_apply::igcl_error_code(raw).unwrap();
            assert_eq!(known_code(code), Some(code));
        }
        for raw in (0x7800_0001..=0x7800_0032).chain([0x7000_0001, 0x7001_0001, 0x7fff_fffe]) {
            let code = super::super::sysman_voltage::describe_ze_result(raw);
            assert_eq!(known_code(code), Some(code));
        }
        for code in ["unavailable-symbol", "driver-adjustment-out-of-range", "driver-noop",
            "driver-invalid-readback", "readback-unstable", "readback-unavailable", "readback-unverified",
            "dependency-failed", "refusal-cache-unavailable", "cleanup-pending", "stale-state"] {
            assert_eq!(known_code(code), Some(code));
        }
        assert_eq!(known_code("ERROR_USER_C:\\Users\\private"), None);
    }

    #[test]
    fn producer_codes_and_control_failures_survive_phase_ring_pressure() {
        let mut diagnostic = Snapshot::new("portable", Owner::NATIVE, 1);
        for (index, code) in ["waiver-not-set", "locked-mode", "reset-required", "unavailable-symbol",
            "readback-unstable", "permission-denied", "refusal-cache-unavailable",
            "ERROR_OVERCLOCK_WAIVER_NOT_SET"].iter().enumerate() {
            diagnostic.controls(index, &json!({"gpuVoltOffsetV":{"ok":false,"errorCode":code}}), 2);
        }
        for index in 0..100 { diagnostic.phase("targets-ready", index); }
        let result = serde_json::to_value(&diagnostic).unwrap();
        let text = result.to_string();
        for code in ["waiver-not-set", "locked-mode", "reset-required", "unavailable-symbol",
            "readback-unstable", "permission-denied", "refusal-cache-unavailable",
            "ERROR_OVERCLOCK_WAIVER_NOT_SET"] { assert!(text.contains(code), "missing {code}"); }
        assert_eq!(result["controlSummaries"].as_array().unwrap().len(), 8);
        diagnostic.controls(1000, &json!({"powerLimitW":{"errorCode":"C:\\Users\\private"}}), 4);
        let text = serde_json::to_string(&diagnostic).unwrap();
        assert!(!text.contains("private"));
        for index in 8..140 {
            diagnostic.controls(index, &json!({"gpuVoltOffsetV":{"ok":false,"errorCode":"io-failed"}}), 5);
        }
        diagnostic.controls(0, &json!({"gpuVoltOffsetV":{"ok":false,"errorCode":"locked-mode"}}), 6);
        let result = serde_json::to_value(&diagnostic).unwrap();
        assert_eq!(result["controlSummaries"].as_array().unwrap().len(), MAX_SUMMARIES);
        assert!(result["controlSummariesTruncated"].as_u64().unwrap() > 0);
        assert_eq!(result["controlSummaries"][0]["errorCode"], "locked-mode");
        assert!(serde_json::to_vec_pretty(&result).unwrap().len() < MAX_BYTES);
        let mut report = super::super::host_apply::BootApplyReport::new(
            super::super::host_apply::BootApplyStatus::Applying, false, "");
        report.entries = (0..16).map(|_| super::super::host_apply::BootApplyEntryReport {
            profile_id: "private".into(), status: super::super::host_apply::BootApplyEntryStatus::NotAttempted,
            category: None, reason: None, target_key: Some("private".into()), refused_controls: None,
        }).collect();
        for _ in 0..MAX_EVENTS { diagnostic.report(&report, u64::MAX); }
        let encoded = serde_json::to_vec_pretty(&diagnostic).unwrap();
        assert!(encoded.len() < MAX_BYTES);
        assert!(!String::from_utf8(encoded).unwrap().contains("private"));
    }

    #[test]
    fn worker_delivery_drains_shutdown_and_queue_pressure_never_waits() {
        use super::super::host_apply::{BootApplyReport, BootApplyStatus};
        use std::sync::mpsc::{sync_channel, TrySendError};
        for (phase, status) in [
            ("intent-enabled", BootApplyStatus::Completed),
            ("intent-disabled", BootApplyStatus::Disabled),
            ("intent-enabled", BootApplyStatus::NoActiveEntries),
            ("intent-enabled", BootApplyStatus::Failed),
            ("intent-enabled", BootApplyStatus::Applying),
        ] {
            let (sender, receiver) = sync_channel(2);
            sender.try_send(WorkerEvent::Phase(phase, 2)).unwrap();
            sender.try_send(WorkerEvent::Report(BootApplyReport::new(status, false, "private"), 3)).unwrap();
            assert!(matches!(sender.try_send(WorkerEvent::Phase("targets-ready", 4)), Err(TrySendError::Full(_))));
            drop(sender);
            let mut fake = Snapshot::new("portable", Owner::NATIVE, 1);
            deliver_events(receiver, |event| match event {
                WorkerEvent::Phase(p, at) => fake.phase(p, at),
                WorkerEvent::Report(report, at) => fake.report(&report, at),
                _ => panic!("unexpected fixture event"),
            });
            assert_eq!(fake.status, serde_json::to_value(status).unwrap().as_str().unwrap());
            assert_eq!(fake.events[1]["phase"], phase);
            assert!(!serde_json::to_string(&fake).unwrap().contains("private"));
        }
        let (sender, receiver) = sync_channel::<WorkerEvent>(1);
        drop(receiver);
        assert!(matches!(sender.try_send(WorkerEvent::Phase("targets-ready", 4)), Err(TrySendError::Disconnected(_))));
    }

    #[test]
    fn accepted_worker_events_reach_the_persisted_snapshot() {
        use super::super::host_apply::{BootApplyReport, BootApplyStatus};
        use std::sync::mpsc::sync_channel;
        let root = std::env::temp_dir().join(format!("arc-boot-worker-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&root).unwrap();
        for (phase, status) in [("intent-enabled", BootApplyStatus::Completed),
            ("intent-disabled", BootApplyStatus::Disabled), ("intent-enabled", BootApplyStatus::NoActiveEntries),
            ("intent-enabled", BootApplyStatus::Failed), ("intent-enabled", BootApplyStatus::Applying)] {
            let mut writer = Diagnostic::start(&root, "portable", Owner::NATIVE, 1).unwrap();
            let (sender, receiver) = sync_channel(4);
            sender.try_send(WorkerEvent::Phase(phase, 2)).unwrap();
            sender.try_send(WorkerEvent::Controls(0, json!({"gpuVoltOffsetV":{"ok":false,
                "errorCode":"waiver-not-set","message":"C:\\Users\\secret"}}), 3)).unwrap();
            sender.try_send(WorkerEvent::Result(0, json!({"ok":false,"stateMayHaveChanged":true,
                "perControl":{"gpuVoltOffsetV":{"ok":false,"errorCode":"locked-mode",
                    "stage":"write","stateMayHaveChanged":true,
                    "sysmanStage":"set-voltage-target",
                    "sysmanContext":{"scale":"C:\\Users\\secret","targetV":0.883,
                        "requestedOffsetV":-0.075}}}}), 3)).unwrap();
            sender.try_send(WorkerEvent::Report(BootApplyReport::new(status, false, "secret"), 4)).unwrap();
            drop(sender);
            deliver_events(receiver, |event| writer.deliver(event));
            let bytes = std::fs::read(root.join(FILE_NAME)).unwrap();
            let saved: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(saved["status"], serde_json::to_value(status).unwrap());
            assert_eq!(saved["controlSummaries"][0]["errorCode"], "locked-mode");
            assert_eq!(saved["controlSummaries"][0]["stateMayHaveChanged"], true);
            // A populated context never admits a string: the hostile scale
            // degrades to null while the numeric fields survive.
            assert_eq!(saved["controlSummaries"][0]["sysmanStage"], "set-voltage-target");
            assert!(saved["controlSummaries"][0]["sysmanContext"]["scale"].is_null());
            assert_eq!(saved["controlSummaries"][0]["sysmanContext"]["targetV"], 0.883);
            assert!(!String::from_utf8(bytes).unwrap().contains("secret"));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_unelevated_packaged_run_records_that_it_owns_no_boot_apply() {
        // The silent no-op from the field report: packaged, unelevated, no
        // apply, no Electron fallback and previously no evidence at all.
        let value = serde_json::to_value(Snapshot::new("installed", Owner::UNELEVATED, 10)).unwrap();
        assert_eq!(value["owner"], "none");
        assert_eq!(value["ownerReason"], "unelevated");
        assert_eq!(value["status"], "not-run");
        assert_eq!(value["events"][1]["phase"], "boot-apply-skipped");
        assert_eq!(value["events"][1]["reason"], "unelevated");
        // The elevated owner says so, carries no reason and stays in progress.
        let native = serde_json::to_value(Snapshot::new("installed", Owner::NATIVE, 10)).unwrap();
        assert_eq!(native["owner"], "native");
        assert!(native["ownerReason"].is_null());
        assert_eq!(native["status"], "starting");
        assert_eq!(native["events"].as_array().unwrap().len(), 1);
        // The witness must reach the file support reads, not just memory.
        let root = std::env::temp_dir().join(format!("arc-boot-owner-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&root).unwrap();
        {
            let _writer = Diagnostic::start(&root, "installed", Owner::UNELEVATED, 4).unwrap();
        }
        let bytes = std::fs::read(root.join(FILE_NAME)).unwrap();
        let saved: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(saved["owner"], "none");
        assert_eq!(saved["ownerReason"], "unelevated");
        assert_eq!(saved["status"], "not-run");
        assert!(!String::from_utf8(bytes).unwrap().contains("private"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn snapshots_capture_phases_outcomes_and_filter_untrusted_values() {
        let mut diagnostic = Snapshot::new("portable", Owner::NATIVE, 10);
        diagnostic.phase("intent-enabled", 11);
        diagnostic.phase("targets-ready", 12);
        diagnostic.controls(0, &json!({
            "powerLimitW": {"ok":false,"errorCode":"io-failed","stage":"write", "stateMayHaveChanged":true, "message":"C:\\Users\\secret"},
            "gpuVoltOffsetV": {"ok":false,"errorCode":"io-failed","sysmanStage":"set-voltage-target",
                "sysmanContext":{"scale":"C:\\Users\\secret","targetV":0.883,"requestedOffsetV":-0.075}},
            "C:\\secret": {"errorCode":"secret"}
        }), 13);
        diagnostic.report(&super::super::host_apply::BootApplyReport::new(super::super::host_apply::BootApplyStatus::Partial, false, "private"), 14);
        let text = serde_json::to_string(&diagnostic).unwrap();
        assert!(text.contains("targets-ready") && text.contains("io-failed") && text.contains("stateMayHaveChanged"));
        assert!(!text.contains("secret") && !text.contains("private"));
        let value = serde_json::to_value(&diagnostic).unwrap();
        let voltage_summary = value["controlSummaries"].as_array().unwrap().iter()
            .find(|summary| summary["control"] == "gpuVoltOffsetV").unwrap();
        assert!(voltage_summary["sysmanContext"]["scale"].is_null());
        assert_eq!(voltage_summary["sysmanContext"]["targetV"], 0.883);
        assert_eq!(diagnostic.status, "partial");
        diagnostic.report(&super::super::host_apply::BootApplyReport::new(super::super::host_apply::BootApplyStatus::Completed, true, ""), 15);
        assert_eq!(diagnostic.status, "completed");
        diagnostic.report(&super::super::host_apply::BootApplyReport::new(super::super::host_apply::BootApplyStatus::Failed, false, ""), 16);
        assert_eq!(diagnostic.status, "failed");
        for i in 0..1000 { diagnostic.phase("targets-ready", i); }
        assert!(serde_json::to_vec(&diagnostic).unwrap().len() < MAX_BYTES);
        // Populate the context ring at its cap so the size bound includes it.
        let context = json!({
            "scale":1000.0,"requestedOffsetV":-0.075,"offsetV":-0.075,"targetV":0.883,
            "targetNative":883.0,"offsetNative":-75.0,"frequencyTargetMhz":2400.0,
            "baselineTargetNative":883.0,"baselineOffsetNative":0.0,"baselineFrequencyMhz":2400.0
        });
        for i in 0..100 {
            diagnostic.controls(i, &json!({
                "powerLimitW":{"ok":false,"errorCode":"driver-invalid-readback","stage":"rollback","stateMayHaveChanged":true},
                "tempLimitC":{"ok":false,"errorCode":"driver-invalid-readback","stage":"rollback","stateMayHaveChanged":true},
                "gpuFreqOffsetMhz":{"ok":false,"errorCode":"driver-invalid-readback","stage":"rollback","stateMayHaveChanged":true},
                "gpuVoltOffsetV":{"ok":false,"errorCode":"driver-invalid-readback","stage":"rollback","stateMayHaveChanged":true,"sysmanStage":"verify","sysmanContext":context.clone()},
                "vramFreqOffsetGts":{"ok":false,"errorCode":"driver-invalid-readback","stage":"rollback","stateMayHaveChanged":true},
                "fanMode":{"ok":false,"errorCode":"driver-invalid-readback","stage":"rollback","stateMayHaveChanged":true},
                "fanCurve":{"ok":false,"errorCode":"driver-invalid-readback","stage":"rollback","stateMayHaveChanged":true},
                "fixedFanPct":{"ok":false,"errorCode":"driver-invalid-readback","stage":"rollback","stateMayHaveChanged":true},
                "gpuLock":{"ok":false,"errorCode":"driver-invalid-readback","stage":"rollback","stateMayHaveChanged":true},
                "vfCurve":{"ok":false,"errorCode":"driver-invalid-readback","stage":"rollback","stateMayHaveChanged":true}
            }), i as u64);
        }
        assert!(serde_json::to_vec_pretty(&diagnostic).unwrap().len() < MAX_BYTES);
    }

    #[test]
    fn persistence_is_atomic_best_effort_and_lock_prevents_overwrite() {
        let root = std::env::temp_dir().join(format!("arc-boot-diagnostic-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&root).unwrap();
        let mut writer = Diagnostic::start(&root, "portable", Owner::NATIVE, 1).unwrap();
        assert!(Diagnostic::start(&root, "portable", Owner::NATIVE, 2).is_err());
        writer.phase("intent-disabled", 3);
        let snapshot: serde_json::Value = serde_json::from_slice(&std::fs::read(root.join(FILE_NAME)).unwrap()).unwrap();
        assert_eq!(snapshot["status"], "starting");
        assert_eq!(snapshot["events"][1]["phase"], "intent-disabled");
        writer.report(&super::super::host_apply::BootApplyReport::new(super::super::host_apply::BootApplyStatus::Disabled, true, ""), 4);
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&std::fs::read(root.join(FILE_NAME)).unwrap()).unwrap()["status"], "disabled");
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let exclusive = OpenOptions::new().read(true).share_mode(0).open(root.join(FILE_NAME)).unwrap();
            // A replacement failure must leave the last complete snapshot intact.
            writer.report(&super::super::host_apply::BootApplyReport::new(super::super::host_apply::BootApplyStatus::Failed, false, ""), 5);
            drop(exclusive);
            assert_eq!(serde_json::from_slice::<serde_json::Value>(&std::fs::read(root.join(FILE_NAME)).unwrap()).unwrap()["status"], "disabled");
        }
        drop(writer);
        let mut interrupted = Diagnostic::start(&root, "portable", Owner::NATIVE, 5).unwrap();
        interrupted.phase("targets-ready", 6);
        drop(interrupted);
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&std::fs::read(root.join(FILE_NAME)).unwrap()).unwrap()["status"], "starting");
        let bad = root.join("not-directory");
        std::fs::write(&bad, "witness").unwrap();
        assert!(Diagnostic::start(&bad, "portable", Owner::NATIVE, 1).is_err());
        assert_eq!(std::fs::read(&bad).unwrap(), b"witness");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_coarse_stage_table_covers_every_producer_literal() {
        // The producers (sysman_voltage) and the allowlist (here) are one list;
        // a new literal without a coarse mapping is a test failure, never a
        // silent "verify".
        let sites = super::super::sysman_voltage::FAILURE_SITES;
        assert_eq!(sites.len(), SYSMAN_COARSE.len());
        for (index, site) in sites.iter().enumerate() {
            assert_eq!(known_sysman_stage(site), Some(*site), "{site}");
            assert_eq!(coarse_stage_for_sysman(site), Some(SYSMAN_COARSE[index]), "{site}");
            assert!(matches!(SYSMAN_COARSE[index], "read" | "preflight" | "write" | "readback" | "verify"),
                "{site} maps outside the published vocabulary");
        }
        assert_eq!(known_sysman_stage("future-site"), None);
        assert_eq!(coarse_stage_for_sysman("future-site"), None);
    }

    fn sysman_context_json() -> Value {
        json!({
            "scale": 1000.0,
            "requestedOffsetV": -0.075,
            "offsetV": -0.075,
            "targetV": 0.883,
            "targetNative": 883.0,
            "offsetNative": -75.0,
            "frequencyTargetMhz": 2400.0,
            "baselineTargetNative": 883.0,
            "baselineOffsetNative": 0.0,
            "baselineFrequencyMhz": 2400.0,
        })
    }

    #[test]
    fn a_sysman_voltage_failure_promotes_its_stage_into_the_summary() {
        // The exact gap T1/T2 close: the coarse stage must no longer be null
        // for a Sysman voltage failure, and the precise site rides beside it.
        // All nine sites, because the mapping is the contract.
        for (site, coarse) in [
            ("read-before", "read"), ("scale", "preflight"), ("target", "preflight"),
            ("frequency", "preflight"), ("set-mode", "write"),
            ("set-frequency-target", "write"), ("set-voltage-target", "write"),
            ("read-after", "readback"), ("verify", "verify"),
        ] {
            let mut diagnostic = Snapshot::new("portable", Owner::NATIVE, 1);
            diagnostic.controls(0, &json!({"gpuVoltOffsetV": {
                "ok": false, "errorCode": "ERROR_INVALID_OVERCLOCK_VOLTAGE",
                "sysmanStage": site, "sysmanContext": sysman_context_json(),
            }}), 2);
            let value = serde_json::to_value(&diagnostic).unwrap();
            assert_eq!(value["controlSummaries"][0]["stage"], coarse, "{site}");
            assert_eq!(value["controlSummaries"][0]["sysmanStage"], site, "{site}");
            assert_eq!(value["schemaVersion"], 3);
        }
        let mut diagnostic = Snapshot::new("portable", Owner::NATIVE, 1);
        diagnostic.controls(0, &json!({"gpuVoltOffsetV": {
            "ok": false, "errorCode": "ERROR_INVALID_OVERCLOCK_VOLTAGE",
            "sysmanStage": "set-frequency-target", "sysmanContext": sysman_context_json(),
        }}), 2);
        let value = serde_json::to_value(&diagnostic).unwrap();
        let summary = &value["controlSummaries"][0];
        assert_eq!(summary["sysmanContext"]["scale"], 1000.0);
        assert_eq!(summary["sysmanContext"]["baselineFrequencyMhz"], 2400.0);
    }

    #[test]
    fn sysman_stage_literals_are_allowlisted_and_unknown_values_are_dropped() {
        let stages = ["read-before", "scale", "set-mode", "set-frequency-target",
            "set-voltage-target", "read-after", "verify"];
        let mut diagnostic = Snapshot::new("portable", Owner::NATIVE, 1);
        for (index, stage) in stages.iter().enumerate() {
            diagnostic.controls(index, &json!({"gpuVoltOffsetV": {
                "ok": false, "sysmanStage": stage,
            }}), 2);
        }
        diagnostic.controls(50, &json!({"gpuVoltOffsetV": {
            "ok": false, "sysmanStage": "C:\\Users\\private",
        }}), 3);
        let value = serde_json::to_value(&diagnostic).unwrap();
        for (index, stage) in stages.iter().enumerate() {
            assert_eq!(value["controlSummaries"][index]["sysmanStage"], *stage);
        }
        let rejected = value["controlSummaries"].as_array().unwrap().iter()
            .find(|summary| summary["entryIndex"] == 50).unwrap();
        assert!(rejected["sysmanStage"].is_null());
        assert!(!value.to_string().contains("private"));
    }

    #[test]
    fn sysman_context_only_rides_failed_voltage_controls_and_never_a_string() {
        let mut diagnostic = Snapshot::new("portable", Owner::NATIVE, 1);
        // A successful voltage write must not carry the failure-only context.
        diagnostic.controls(0, &json!({"gpuVoltOffsetV": {
            "ok": true, "sysmanStage": "verify", "sysmanContext": sysman_context_json(),
        }}), 2);
        // A non-voltage control never carries it.
        diagnostic.controls(1, &json!({"powerLimitW": {
            "ok": false, "sysmanStage": "set-mode", "sysmanContext": sysman_context_json(),
        }}), 2);
        let value = serde_json::to_value(&diagnostic).unwrap();
        for summary in value["controlSummaries"].as_array().unwrap() {
            // Absence, not an explicit null: the two fields are skipped, so a
            // consumer can tell "not a Sysman failure" from "null reading".
            assert!(summary.get("sysmanStage").is_none(), "{summary}");
            assert!(summary.get("sysmanContext").is_none(), "{summary}");
        }
        // A hostile string in every numeric slot degrades to null; the encoded
        // document keeps no trace of it.
        let mut hostile = sysman_context_json();
        for key in hostile.as_object().unwrap().keys().cloned().collect::<Vec<_>>() {
            hostile[&key] = json!("C:\\Users\\private");
        }
        let mut diagnostic = Snapshot::new("portable", Owner::NATIVE, 1);
        diagnostic.controls(0, &json!({"gpuVoltOffsetV": {
            "ok": false, "sysmanStage": "set-voltage-target", "sysmanContext": hostile,
        }}), 2);
        let encoded = serde_json::to_string(&diagnostic).unwrap();
        assert!(!encoded.contains("private"));
        let value = serde_json::to_value(&diagnostic).unwrap();
        for (key, slot) in value["controlSummaries"][0]["sysmanContext"].as_object().unwrap() {
            assert!(slot.is_null(), "{key} must degrade to null, got {slot}");
        }
    }

    #[test]
    fn sysman_context_ring_keeps_only_the_most_recent_eight() {
        let mut diagnostic = Snapshot::new("portable", Owner::NATIVE, 1);
        for index in 0..12 {
            diagnostic.controls(index, &json!({"gpuVoltOffsetV": {
                "ok": false, "sysmanStage": "verify", "sysmanContext": sysman_context_json(),
            }}), index as u64);
        }
        let value = serde_json::to_value(&diagnostic).unwrap();
        let summaries = value["controlSummaries"].as_array().unwrap();
        assert_eq!(summaries.iter().filter(|summary| summary["sysmanContext"].is_object()).count(), 8);
        // The four oldest summaries lost their context; the newest eight kept it.
        for index in 0..4 {
            assert!(summaries[index]["sysmanContext"].is_null(), "summary {index}");
        }
        for index in 4..12 {
            assert!(summaries[index]["sysmanContext"].is_object(), "summary {index}");
        }
    }

    #[test]
    fn a_v2_json_document_remains_valid_and_v3_is_additive() {
        // Nothing here reads an older file back, but a stored v2 document must
        // stay valid JSON for whatever inspects it.
        let v2 = r#"{"schemaVersion":2,"controlSummaries":[{"entryIndex":0,"control":"gpuVoltOffsetV","atMs":5,"ok":false,"errorCode":"io-failed","stage":"write","stateMayHaveChanged":null}]}"#;
        let parsed: Value = serde_json::from_str(v2).expect("a v2 document must still parse");
        assert_eq!(parsed["schemaVersion"], 2);
        assert!(parsed["controlSummaries"][0].get("sysmanStage").is_none());
        // v3 is a superset: every v2 summary field keeps its name, and the two
        // additive fields appear only where Sysman reported them.
        let mut diagnostic = Snapshot::new("portable", Owner::NATIVE, 1);
        assert_eq!(serde_json::to_value(&diagnostic).unwrap()["schemaVersion"], 3);
        diagnostic.controls(0, &json!({"gpuVoltOffsetV": {
            "ok": false, "errorCode": "io-failed", "stage": "write",
            "sysmanStage": "verify", "sysmanContext": sysman_context_json(),
        }}), 2);
        let value = serde_json::to_value(&diagnostic).unwrap();
        assert_eq!(value["schemaVersion"], 3);
        let summary = &value["controlSummaries"][0];
        for key in ["entryIndex", "control", "atMs", "ok", "errorCode", "stage", "stateMayHaveChanged"] {
            assert!(summary.get(key).is_some(), "the v2 field {key} must survive in v3");
        }
        assert_eq!(summary["stage"], "write");
        assert_eq!(summary["sysmanStage"], "verify");
        assert_eq!(summary["sysmanContext"]["targetV"], 0.883);
        assert_eq!(summary["sysmanContext"].as_object().unwrap().len(), 10);
    }

    #[test]
    fn the_context_cap_keeps_128_summary_pairs_under_the_size_limit() {
        let mut diagnostic = Snapshot::new("portable", Owner::NATIVE, 1);
        for index in 0..MAX_SUMMARIES {
            diagnostic.controls(index, &json!({"gpuVoltOffsetV": {
                "ok": false, "errorCode": "io-failed",
                "sysmanStage": "verify", "sysmanContext": sysman_context_json(),
            }}), index as u64);
        }
        let value = serde_json::to_value(&diagnostic).unwrap();
        let summaries = value["controlSummaries"].as_array().unwrap();
        assert_eq!(summaries.len(), MAX_SUMMARIES);
        assert_eq!(summaries.iter().filter(|summary| summary["sysmanContext"].is_object()).count(), 8);
        assert!(serde_json::to_vec(&diagnostic).unwrap().len() < MAX_BYTES);
        assert!(serde_json::to_vec_pretty(&diagnostic).unwrap().len() < MAX_BYTES);
    }

    /// Several boot entries can finish inside one millisecond, and an in-place
    /// update keeps its original vector position. Recency must come from the
    /// write order, never from where the pair happens to sit.
    #[test]
    fn an_equal_timestamp_update_keeps_the_entry_that_was_just_written() {
        let mut diagnostic = Snapshot::new("portable", Owner::NATIVE, 1);
        let failure = json!({"gpuVoltOffsetV": {"ok": false, "errorCode": "io-failed",
            "sysmanStage": "verify", "sysmanContext": sysman_context_json()}});
        for index in 0..4 { diagnostic.controls(index, &failure, 9); }
        // The newest failure updates the FIRST vector position in place.
        diagnostic.controls(0, &failure, 9);
        while diagnostic.control_summaries.len() > 1 {
            assert!(diagnostic.evict_oldest(), "every trim but the last must make progress");
        }
        let value = serde_json::to_value(&diagnostic).unwrap();
        let summaries = value["controlSummaries"].as_array().unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0]["entryIndex"], 0, "the entry just written must survive");
        assert_eq!(summaries[0]["atMs"], 9);
        assert_eq!(summaries[0]["sysmanContext"]["targetV"], 0.883,
            "and its context must survive with it");
    }

    /// The composed maximum the field machine can reach: 16 boot entries x the
    /// eight observed controls fill the 128-pair summary cap, the report ring is
    /// full, and the newest eight voltage failures hold contexts. Measured well
    /// over MAX_BYTES, which is exactly when the current write drops the run.
    fn compose_maximum(diagnostic: &mut Snapshot) {
        // Longest allowlisted code and coarse-stage values: this fixture is the
        // size bound, not a typical run.
        let controls = json!({
            "fanCurve":{"ok":false,"errorCode":"driver-adjustment-out-of-range","stage":"readback","stateMayHaveChanged":true},
            "fanMode":{"ok":false,"errorCode":"driver-adjustment-out-of-range","stage":"readback","stateMayHaveChanged":true},
            "fixedFanPct":{"ok":false,"errorCode":"driver-adjustment-out-of-range","stage":"readback","stateMayHaveChanged":true},
            "gpuFreqOffsetMhz":{"ok":false,"errorCode":"driver-adjustment-out-of-range","stage":"readback","stateMayHaveChanged":true},
            "gpuVoltOffsetV":{"ok":false,"errorCode":"driver-adjustment-out-of-range","stage":"readback",
                "stateMayHaveChanged":true,"sysmanStage":"verify","sysmanContext":sysman_context_json()},
            "powerLimitW":{"ok":false,"errorCode":"driver-adjustment-out-of-range","stage":"readback","stateMayHaveChanged":true},
            "tempLimitC":{"ok":false,"errorCode":"driver-adjustment-out-of-range","stage":"readback","stateMayHaveChanged":true},
            "vramFreqOffsetGts":{"ok":false,"errorCode":"driver-adjustment-out-of-range","stage":"readback","stateMayHaveChanged":true},
        });
        let mut report = super::super::host_apply::BootApplyReport::new(
            super::super::host_apply::BootApplyStatus::Partial, false, "");
        report.entries = (0..MAX_CONTROLS).map(|_| super::super::host_apply::BootApplyEntryReport {
            profile_id: "private".into(), status: super::super::host_apply::BootApplyEntryStatus::NotAttempted,
            category: None, reason: None, target_key: Some("private".into()), refused_controls: None,
        }).collect();
        for index in 0..MAX_SUMMARIES / 8 { diagnostic.controls(index, &controls, u64::MAX); }
        for _ in 0..MAX_EVENTS * 2 { diagnostic.report(&report, u64::MAX); }
    }

    #[test]
    fn a_composed_maximum_state_is_trimmed_to_the_limit_and_keeps_the_newest_context() {
        let root = std::env::temp_dir().join(format!("arc-boot-composed-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&root).unwrap();
        let mut diagnostic = Diagnostic::start(&root, "portable", Owner::NATIVE, 1).unwrap();
        compose_maximum(&mut diagnostic.snapshot);
        let composed = serde_json::to_vec_pretty(&diagnostic.snapshot).unwrap();
        println!("composed={} limit={}", composed.len(), MAX_BYTES);
        assert!(composed.len() > MAX_BYTES,
            "the fixture must actually exceed the limit, got {}", composed.len());
        let newest_event = serde_json::to_value(&diagnostic.snapshot).unwrap()["events"]
            .as_array().unwrap().last().cloned().unwrap();
        diagnostic.persist().expect("the composed maximum must be trimmed, not rejected");
        let bytes = std::fs::read(root.join(FILE_NAME)).unwrap();
        assert!(bytes.len() <= MAX_BYTES, "persisted {} bytes", bytes.len());
        let saved: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(saved["truncated"], true, "an eviction must be signalled, never silent");
        let newest = saved["controlSummaries"].as_array().unwrap().iter()
            .find(|summary| summary["entryIndex"] == 15 && summary["control"] == "gpuVoltOffsetV")
            .expect("the newest summary must survive the eviction");
        assert_eq!(newest["sysmanContext"]["targetV"], 0.883, "the newest context must survive");
        assert_eq!(newest["ok"], false);
        assert_eq!(newest["errorCode"], "driver-adjustment-out-of-range");
        assert_eq!(newest["stage"], "readback");
        assert_eq!(newest["stateMayHaveChanged"], true);
        assert_eq!(saved["schemaVersion"], 3);
        // Retained entries are never rewritten: the newest event is identical.
        assert_eq!(saved["events"].as_array().unwrap().last().unwrap(), &newest_event);
        drop(diagnostic);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn voltage_failure_state() -> Snapshot {
        let mut snapshot = Snapshot::new("portable", Owner::NATIVE, 1);
        for index in 0..3 {
            snapshot.controls(index, &json!({"gpuVoltOffsetV": {"ok": false, "errorCode": "io-failed",
                "sysmanStage": "verify", "sysmanContext": sysman_context_json()}}), index as u64);
        }
        snapshot
    }

    #[test]
    fn an_exact_fit_is_written_untouched_and_one_byte_tighter_evicts_the_oldest_context() {
        let mut exact = voltage_failure_state();
        let exact_len = serde_json::to_vec_pretty(&exact).unwrap().len();
        let written = exact.fit_within(exact_len).unwrap();
        assert_eq!(written.len(), exact_len);
        assert_eq!(serde_json::to_value(&exact).unwrap()["truncated"], false,
            "an exact fit is complete, not trimmed");
        let mut tighter = voltage_failure_state();
        let written = tighter.fit_within(exact_len - 1).unwrap();
        assert!(written.len() <= exact_len - 1, "wrote {} bytes", written.len());
        let saved: Value = serde_json::from_slice(&written).unwrap();
        assert_eq!(saved["truncated"], true);
        let summaries = saved["controlSummaries"].as_array().unwrap();
        assert!(summaries.last().unwrap()["sysmanContext"].is_object(),
            "the newest context must survive even the tightest bound");
    }

    #[test]
    fn summaries_alone_over_the_limit_evict_the_oldest_pairs_and_leave_a_valid_document() {
        let mut snapshot = Snapshot::new("portable", Owner::NATIVE, 1);
        for index in 0..MAX_SUMMARIES {
            snapshot.controls(index, &json!({"gpuVoltOffsetV": {"ok": false, "errorCode": "io-failed",
                "sysmanStage": "verify", "sysmanContext": sysman_context_json()}}), index as u64);
        }
        let bytes = snapshot.fit_within(4_096).unwrap();
        assert!(bytes.len() <= 4_096);
        let saved: Value = serde_json::from_slice(&bytes).unwrap();
        let summaries = saved["controlSummaries"].as_array().unwrap();
        assert!(summaries.len() < MAX_SUMMARIES);
        assert_eq!(saved["truncated"], true);
        assert_eq!(summaries.last().unwrap()["entryIndex"], (MAX_SUMMARIES - 1) as u64);
        assert!(summaries.last().unwrap()["sysmanContext"].is_object());
        assert!(saved["events"].is_array());
    }

    #[test]
    fn eviction_never_drops_an_in_place_updated_summary() {
        let mut snapshot = Snapshot::new("portable", Owner::NATIVE, 1);
        for index in 0..MAX_SUMMARIES {
            snapshot.controls(index, &json!({"gpuVoltOffsetV": {"ok": false, "errorCode": "io-failed",
                "sysmanStage": "verify", "sysmanContext": sysman_context_json()}}), index as u64);
        }
        // Re-observe entry 0 last: it updates in place at position 0, so
        // position alone cannot identify the failure being written.
        snapshot.controls(0, &json!({"gpuVoltOffsetV": {"ok": false, "errorCode": "locked-mode",
            "sysmanStage": "verify", "sysmanContext": sysman_context_json()}}), 1_000);
        let bytes = snapshot.fit_within(4_096).unwrap();
        let saved: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(saved["controlSummaries"].as_array().unwrap().iter().any(|summary|
            summary["entryIndex"] == 0 && summary["errorCode"] == "locked-mode"),
            "the entry being written must survive the eviction");
    }
}
