//! Native event-log fault monitor for Stability Lab.
//!
//! One PowerShell spawn per poll returns BOTH the WHEA records (filtered to this
//! run's GPU) and the Display driver-fault events newer than the baseline
//! EventRecordID captured at run start. The reader is behind a trait so the
//! lifecycle is verified without touching the Windows Event Log.
use serde_json::{json, Map, Value};
use std::{
    path::PathBuf,
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const DEFAULT_POLL_MS: u64 = 1000;
const MIN_POLL_MS: u64 = 250;
const ERROR_LIMIT: usize = 240;

/// Display provider event ids that mean the graphics driver faulted. 4106/4107
/// (display recovery succeeded / display recovered) are deliberately absent:
/// they are recovery notices, not faults.
pub const DISPLAY_FAULT_IDS: [u64; 5] = [4101, 4097, 4113, 4115, 4109];

const QUERY: &str = r#"
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2.0
__START__
$baseline = __BASELINE__
$ids = @(4101,4097,4113,4115,4109)
$stage = 'ok'; $reasonCode = $null; $errorText = $null
$wheaOk = $true; $displayOk = $true; $baselineOk = $true
function Read-Events($filter, $max) {
    try {
        if ($max) { Get-WinEvent -FilterHashtable $filter -MaxEvents $max -ErrorAction Stop }
        else { Get-WinEvent -FilterHashtable $filter -ErrorAction Stop }
    } catch {
        if ($_.FullyQualifiedErrorId -notmatch '^NoMatchingEventsFound(?:,|$)') { throw }
    }
}
function Mark-Failure($which, $reason, $detail) {
    if ($script:stage -eq 'ok') {
        $script:stage = $which; $script:reasonCode = $reason; $script:errorText = [string]$detail
    }
}
function Query-Reason($err) {
    if ($err.Exception -is [System.UnauthorizedAccessException] -or $err.CategoryInfo.Category -eq 'PermissionDenied') { return 'access-denied' }
    if ($err.FullyQualifiedErrorId -match 'NoMatchingProvidersFound') { return 'provider-missing' }
    return 'channel-unreadable'
}
if ($null -eq $baseline) {
    try {
        $newest = @(Read-Events @{ LogName='System'; ProviderName='Display' } 1)
        if ($newest.Count -gt 0) { $baseline = [int64]$newest[0].RecordId } else { $baseline = [int64]0 }
    } catch {
        $baselineOk = $false
        Mark-Failure 'display-baseline' (Query-Reason $_) ("Display baseline: " + $_.Exception.Message)
    }
}
$whea = @(); $display = @()
try {
    $rawWhea = @(Read-Events @{ LogName='System'; ProviderName='Microsoft-Windows-WHEA-Logger'; StartTime=$start } 0)
} catch {
    $wheaOk = $false
    Mark-Failure 'whea-query' (Query-Reason $_) ("WHEA query: " + $_.Exception.Message)
}
if ($wheaOk) {
    try {
        $whea = @($rawWhea | Where-Object { $_.TimeCreated.ToUniversalTime() -gt $start } | ForEach-Object {
            $xml = [xml]$_.ToXml()
            $deviceNode = @($xml.Event.EventData.Data | Where-Object { $_.Name -eq 'PrimaryDeviceName' } | Select-Object -First 1)
            $device = if ($deviceNode.Count) { $deviceNode[0].'#text' } else { $null }
            [pscustomobject]@{ recordId=[int64]$_.RecordId; id=[int]$_.Id; time=$_.TimeCreated.ToUniversalTime().ToString('o'); device=$device; message=$_.Message }
        })
    } catch {
        $wheaOk = $false; $whea = @()
        Mark-Failure 'parse' 'malformed-output' ("WHEA transformation: " + $_.Exception.Message)
    }
}
if ($baselineOk) {
    try {
        $rawDisplay = @(Read-Events @{ LogName='System'; ProviderName='Display'; StartTime=$start } 0)
    } catch {
        $displayOk = $false
        Mark-Failure 'display-fault' (Query-Reason $_) ("Display fault query: " + $_.Exception.Message)
    }
    if ($displayOk) {
        try {
            $display = @($rawDisplay | Where-Object { ($ids -contains $_.Id) -and ([int64]$_.RecordId -gt [int64]$baseline) } | ForEach-Object {
                [pscustomobject]@{ recordId=[int64]$_.RecordId; id=[int]$_.Id; time=$_.TimeCreated.ToUniversalTime().ToString('o'); message=$_.Message }
            })
        } catch {
            $displayOk = $false; $display = @()
            Mark-Failure 'parse' 'malformed-output' ("Display transformation: " + $_.Exception.Message)
        }
    }
} else { $displayOk = $false }
[pscustomobject]@{ ok=($stage -eq 'ok'); stage=$stage; reasonCode=$reasonCode; error=$errorText; baseline=$baseline; baselineOk=$baselineOk; wheaOk=$wheaOk; displayOk=$displayOk; whea=$whea; display=$display } | ConvertTo-Json -Depth 4 -Compress
"#;

pub trait WheaReader: Send + Sync {
    /// `baseline` is the Display EventRecordID captured at run start; `None`
    /// asks the reader to capture it in this call.
    fn read(&self, started_at_iso: &str, baseline: Option<u64>) -> Result<String, String>;
}

pub trait WheaLane: Send + Sync {
    fn start(&self, started_at_ms: f64, target: &Value) -> Result<Value, String>;
    fn snapshot(&self) -> Value;
    fn stop(&self) -> Result<Value, String>;
}

pub struct PowerShellWheaReader { executable: PathBuf }

impl PowerShellWheaReader {
    pub fn new(executable: PathBuf) -> Self { Self { executable } }
    pub fn system() -> Self {
        let executable = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .map(|root| root.join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe"))
            .unwrap_or_else(|| PathBuf::from("powershell.exe"));
        Self::new(executable)
    }
}

impl WheaReader for PowerShellWheaReader {
    fn read(&self, started_at_iso: &str, baseline: Option<u64>) -> Result<String, String> {
        let escaped = started_at_iso.replace('\'', "''");
        let baseline = baseline.map(|value| value.to_string()).unwrap_or_else(|| "$null".into());
        let query = QUERY
            .replace("__START__", &format!("$start = [DateTimeOffset]::Parse('{escaped}').UtcDateTime"))
            .replace("__BASELINE__", &baseline);
        let mut command = Command::new(&self.executable);
        command.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &query]);
        #[cfg(windows)] {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        let output = command.output().map_err(|error| error.to_string())?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(if stderr.trim().is_empty() {
                format!("Event Log query failed ({})", output.status)
            } else { stderr.trim().to_owned() });
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FaultRecord {
    pub record_id: u64,
    pub id: u64,
    pub time: String,
    pub device: String,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct EventLogSnapshot {
    /// False when the query itself failed (log unreadable, provider error).
    /// A failure is NEVER an empty log.
    pub ok: bool,
    pub error: Option<String>,
    pub stage: String,
    pub reason_code: Option<String>,
    pub baseline_ok: bool,
    pub whea_ok: bool,
    pub display_ok: bool,
    pub baseline_record_id: u64,
    pub whea: Vec<FaultRecord>,
    pub display: Vec<FaultRecord>,
}

/// Parse the one-shot JSON the reader returns. A malformed document is not a
/// clean zero: the caller reports `available:false`.
pub fn parse_snapshot(stdout: &str) -> Option<EventLogSnapshot> {
    let value: Value = serde_json::from_str(stdout.trim()).ok()?;
    let records = |key: &str| -> Option<Vec<FaultRecord>> {
        value.get(key)?.as_array()?.iter().map(|row| {
            let optional_text = |name: &str, required: bool| -> Option<String> {
                match row.get(name) {
                    None if !required => Some(String::new()),
                    Some(Value::Null) => Some(String::new()),
                    Some(Value::String(text)) => Some(text.clone()),
                    _ => None,
                }
            };
            Some(FaultRecord {
                record_id: row.get("recordId")?.as_u64()?,
                id: row.get("id")?.as_u64()?,
                time: row.get("time")?.as_str()?.to_owned(),
                device: optional_text("device", key == "whea")?,
                message: optional_text("message", true)?,
            })
        }).collect()
    };
    let ok = value.get("ok").and_then(Value::as_bool)?;
    let stage = value.get("stage")?.as_str()?;
    if !matches!(stage, "ok"|"display-baseline"|"whea-query"|"display-fault"|"parse") || ok != (stage == "ok") { return None; }
    let reason_code = match value.get("reasonCode")? {
        Value::Null if ok => None,
        Value::String(s) if !ok && matches!(s.as_str(), "channel-unreadable"|"provider-missing"|"access-denied"|"command-failed"|"malformed-output") => Some(s.clone()),
        _ => return None,
    };
    match value.get("error")? { Value::Null if ok => (), Value::String(_) if !ok => (), _ => return None }
    let baseline_ok = value.get("baselineOk")?.as_bool()?;
    let whea_ok = value.get("wheaOk")?.as_bool()?;
    let display_ok = value.get("displayOk")?.as_bool()?;
    if ok && !(baseline_ok && whea_ok && display_ok) { return None; }
    if (!baseline_ok && display_ok)
        || (stage == "display-baseline" && baseline_ok)
        || (stage == "whea-query" && whea_ok)
        || (stage == "display-fault" && display_ok)
        || (stage == "parse" && baseline_ok && whea_ok && display_ok) { return None; }
    let baseline_record_id = match value.get("baseline") {
        Some(Value::Null) if !baseline_ok => 0,
        Some(value) => value.as_u64()?,
        None => return None,
    };
    Some(EventLogSnapshot {
        ok,
        stage: stage.to_owned(),
        reason_code,
        baseline_ok,
        whea_ok,
        display_ok,
        error: value.get("error").and_then(Value::as_str)
            .filter(|text| !text.is_empty()).map(str::to_owned),
        baseline_record_id,
        whea: records("whea")?,
        display: records("display")?,
    })
}

/// The `VEN_8086&DEV_E20B` token for the device's PrimaryDeviceName. Absent or
/// unparsable ids mean the records cannot be attributed to this GPU.
pub fn device_token(target: &Value) -> Option<String> {
    let hex = |key: &str| -> Option<u16> {
        let text = target.get(key)?.as_str()?;
        let text = text.trim_start_matches("0x").trim_start_matches("0X");
        u16::from_str_radix(text, 16).ok().or_else(|| u16::from_str_radix(&text[text.len().saturating_sub(4)..], 16).ok())
    };
    Some(format!("VEN_{:04X}&DEV_{:04X}", hex("pciVendorId")?, hex("pciDeviceId")?))
}

/// Records attributable to this run's GPU. A record with no device name cannot
/// be attributed and is never counted.
pub fn attributable_whea(records: &[FaultRecord], token: &str) -> Vec<FaultRecord> {
    let token = token.to_ascii_uppercase();
    records.iter().filter(|record| {
        let name = record.device.to_ascii_uppercase();
        !name.is_empty() && name.contains(&token)
    }).cloned().collect()
}

fn record_json(record: &FaultRecord) -> Value {
    json!({
        "id": record.id, "recordId": record.record_id, "time": record.time,
        "device": record.device, "message": record.message,
    })
}

fn summary(records: &[FaultRecord]) -> Vec<Value> { records.iter().map(record_json).take(8).collect() }

struct WheaInner {
    reader: Arc<dyn WheaReader>,
    poll_ms: u64,
    started_at_ms: Mutex<Option<f64>>,
    baseline: Mutex<Option<u64>>,
    token: Mutex<Option<String>>,
    state: Mutex<Value>,
    poll_stop: Mutex<Option<Arc<AtomicBool>>>,
    poll_thread: Mutex<Option<JoinHandle<()>>>,
}

pub struct WheaMonitor { inner: Arc<WheaInner> }

impl WheaMonitor {
    pub fn new(reader: Box<dyn WheaReader>) -> Self { Self::with_poll_ms(reader, DEFAULT_POLL_MS) }

    pub fn with_poll_ms(reader: Box<dyn WheaReader>, poll_ms: u64) -> Self {
        Self { inner: Arc::new(WheaInner {
            reader: Arc::from(reader),
            poll_ms: poll_ms.max(MIN_POLL_MS),
            started_at_ms: Mutex::new(None),
            baseline: Mutex::new(None),
            token: Mutex::new(None),
            state: Mutex::new(initial_state()),
            poll_stop: Mutex::new(None),
            poll_thread: Mutex::new(None),
        }) }
    }

    fn stop_polling(&self) {
        if let Ok(mut slot) = self.inner.poll_stop.lock() {
            if let Some(stop) = slot.take() { stop.store(true, Ordering::Release); }
        }
        let handle = self.inner.poll_thread.lock().ok().and_then(|mut slot| slot.take());
        if let Some(handle) = handle { let _ = handle.join(); }
    }
}

impl WheaLane for WheaMonitor {
    fn start(&self, started_at_ms: f64, target: &Value) -> Result<Value, String> {
        self.stop_polling();
        let started = if started_at_ms.is_finite() { started_at_ms } else { now_ms() };
        *self.inner.started_at_ms.lock().map_err(|_| "WHEA monitor lock failed")? = Some(started);
        *self.inner.baseline.lock().map_err(|_| "WHEA monitor lock failed")? = None;
        *self.inner.token.lock().map_err(|_| "WHEA monitor lock failed")? = device_token(target);
        *self.inner.state.lock().map_err(|_| "WHEA monitor lock failed")? = initial_state();
        self.inner.refresh();
        let stop = Arc::new(AtomicBool::new(false));
        if let Ok(mut slot) = self.inner.poll_stop.lock() { *slot = Some(stop.clone()); }
        let inner = self.inner.clone();
        let poll_ms = self.inner.poll_ms;
        let handle = thread::Builder::new().name("arc-stability-whea".into())
            .spawn(move || {
                let slices = (poll_ms / 50).max(1);
                loop {
                    for _ in 0..slices {
                        if stop.load(Ordering::Acquire) { return; }
                        thread::sleep(Duration::from_millis(50));
                    }
                    if stop.load(Ordering::Acquire) { return; }
                    inner.refresh();
                }
            })
            .map_err(|error| error.to_string())?;
        if let Ok(mut slot) = self.inner.poll_thread.lock() { *slot = Some(handle); }
        Ok(self.snapshot())
    }

    fn snapshot(&self) -> Value {
        self.inner.state.lock().map(|state| state.clone()).unwrap_or_else(|_| initial_state())
    }

    fn stop(&self) -> Result<Value, String> {
        self.stop_polling();
        self.inner.refresh();
        if let Ok(mut started) = self.inner.started_at_ms.lock() { *started = None; }
        Ok(self.snapshot())
    }
}

impl WheaInner {
    fn refresh(&self) {
        let started = self.started_at_ms.lock().ok().and_then(|value| *value);
        let Some(started) = started else { return; };
        if !cfg!(windows) {
            if let Ok(mut state) = self.state.lock() {
                state["stage"] = json!("unsupported");
                state["reasonCode"] = json!("unsupported-host");
                state["wheaWarning"] = json!({"code":"whea-unreadable","stage":"unsupported",
                    "reasonCode":"unsupported-host","message":"Use Windows to enable Event Log monitoring."});
            }
            return;
        }
        let baseline = self.baseline.lock().ok().and_then(|value| *value);
        let token = self.token.lock().ok().and_then(|value| value.clone());
        let iso = super::platform_context::ClockSnapshot::from_system_time(
            UNIX_EPOCH + Duration::from_millis(started.max(0.0).round() as u64))
            .map(|clock| clock.now_iso)
            .unwrap_or_else(|_| "1970-01-01T00:00:00.000Z".into());
        let now = now_ms();
        let mut stage = "ok".to_owned();
        let mut reason: Option<String> = None;
        let mut error: Option<String> = None;
        let mut update = json!({"available":true,"checked":true,"lastCheckedAt":now});
        match self.reader.read(&iso, baseline) {
            Ok(stdout) => match parse_snapshot(&stdout) {
                Some(snapshot) => {
                    if snapshot.baseline_ok {
                        if let Ok(mut slot) = self.baseline.lock() {
                            if slot.is_none() { *slot = Some(snapshot.baseline_record_id); }
                        }
                    }
                    if snapshot.display_ok {
                        let display: Vec<FaultRecord> = snapshot.display.iter()
                            .filter(|record| DISPLAY_FAULT_IDS.contains(&record.id)
                                && record.record_id > snapshot.baseline_record_id)
                            .cloned().collect();
                        update["displayFaultCount"] = json!(display.len());
                        update["displayFaults"] = json!(summary(&display));
                        update["baselineRecordId"] = json!(snapshot.baseline_record_id);
                    }
                    if snapshot.whea_ok {
                        if let Some(token) = token {
                            let whea = attributable_whea(&snapshot.whea, &token);
                            update["errorCount"] = json!(whea.len());
                            update["records"] = json!(summary(&whea));
                        } else if snapshot.ok {
                            stage = "identity".into();
                            reason = Some("identity-unavailable".into());
                            error = Some("The GPU identity is unavailable for WHEA attribution.".into());
                        }
                    }
                    if !snapshot.ok {
                        stage = snapshot.stage;
                        reason = Some(snapshot.reason_code.unwrap_or_else(|| "channel-unreadable".into()));
                        error = Some(snapshot.error.unwrap_or_else(|| "Event Log query failed".into()));
                    }
                }
                None => {
                    stage = "parse".into(); reason = Some("malformed-output".into());
                    error = Some("Event Log query returned an unreadable document".into());
                }
            },
            Err(detail) => {
                stage = "process".into(); reason = Some("command-failed".into()); error = Some(detail);
            }
        }
        let failed = stage != "ok";
        update["available"] = json!(!failed);
        update["stage"] = json!(stage);
        update["reasonCode"] = json!(reason);
        update["error"] = json!(error.as_deref().map(|text| truncate(text, ERROR_LIMIT)));
        if let Ok(mut state) = self.state.lock() {
            // Preserve the most recent raw failure detail even after recovery;
            // availability and stage describe the latest attempt, while the
            // warning and coverage describe the whole run.
            if !failed && !state["error"].is_null() {
                update["error"] = state["error"].clone();
            }
            let samples = state["coverage"]["samples"].as_u64().unwrap_or(0) + 1;
            let failures = state["coverage"]["failures"].as_u64().unwrap_or(0) + u64::from(failed);
            let first = state["coverage"]["firstFailureAtUnix"].as_u64()
                .or_else(|| if failed { Some((now / 1000.0) as u64) } else { None });
            let last = if failed { Some((now / 1000.0) as u64) }
                else { state["coverage"]["lastFailureAtUnix"].as_u64() };
            update["coverage"] = json!({"samples":samples,"failures":failures,
                "firstFailureAtUnix":first,"lastFailureAtUnix":last,"continuous":failures == 0});
            if failed && state["wheaWarning"].is_null() {
                let message = match stage.as_str() {
                    "display-baseline" | "display-fault" => "Check access to the Windows Display event log.",
                    "identity" => "Refresh the GPU identity to enable WHEA attribution.",
                    _ => "Check Windows Event Log access and retry the stability run.",
                };
                update["wheaWarning"] = json!({"code":"whea-unreadable","stage":stage,
                    "reasonCode":reason,"message":message});
            }
            merge_object(&mut state, &update);
        }
    }
}

fn initial_state() -> Value {
    json!({
        "available":false,"checked":false,"errorCount":0,"records":[],
        "stage":"unchecked","reasonCode":"unchecked",
        "coverage":{"samples":0,"failures":0,"firstFailureAtUnix":null,"lastFailureAtUnix":null,"continuous":false},
        "wheaWarning":null,
        "displayFaultCount":0,"displayFaults":[],"baselineRecordId":Value::Null,
        "error":if cfg!(windows) { Value::Null } else { json!("Event Log check unavailable") },
        "lastCheckedAt":Value::Null,
    })
}

fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_millis() as f64).unwrap_or(0.0)
}

fn merge_object(target: &mut Value, update: &Value) {
    let Some(update) = update.as_object() else { return; };
    if !target.is_object() { *target = Value::Object(Map::new()); }
    if let Some(target) = target.as_object_mut() {
        for (key, value) in update { target.insert(key.clone(), value.clone()); }
    }
}

fn truncate(text: &str, max: usize) -> String {
    let mut used = 0;
    text.chars().take_while(|ch| { used += ch.len_utf16(); used <= max }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn incomplete_snapshot_is_not_success() {
        assert!(parse_snapshot(r#"{"baseline":0,"whea":[],"display":[]}"#).is_none());
        assert!(parse_snapshot(r#"{"ok":"true","baseline":0,"whea":[],"display":[]}"#).is_none());
    }

    #[test]
    fn identity_failure_keeps_display_evidence_and_coverage_is_sticky() {
        let reader = FakeReader::new(Ok(snapshot(0, json!([]), json!([
            {"recordId":1,"id":4101,"time":"t","message":"fault"}
        ]))));
        let monitor = lane(reader.clone());
        monitor.start(1_800_000_000_000.0, &json!({})).unwrap();
        let failed = monitor.snapshot();
        assert_eq!(failed["stage"], "identity");
        assert_eq!(failed["displayFaultCount"], 1);
        let first = failed["coverage"]["firstFailureAtUnix"].clone();
        *monitor.inner.token.lock().unwrap() = device_token(&target());
        monitor.inner.refresh();
        let recovered = monitor.snapshot();
        assert_eq!(recovered["available"], true);
        assert_eq!(recovered["coverage"]["continuous"], false);
        assert_eq!(recovered["coverage"]["firstFailureAtUnix"], first);
        assert_eq!(recovered["wheaWarning"]["stage"], "identity");
        monitor.stop().unwrap();
    }

    #[test]
    fn query_empty_and_localized_no_matching_events_are_clean_without_event_log() {
        for stub in [
            "function Get-WinEvent { param($FilterHashtable,$MaxEvents,$ErrorAction) }",
            "function Get-WinEvent { param($FilterHashtable,$MaxEvents,$ErrorAction) $e = [System.Management.Automation.ErrorRecord]::new([Exception]::new('Keine Ereignisse gefunden'), 'NoMatchingEventsFound', [System.Management.Automation.ErrorCategory]::ObjectNotFound, $null); throw $e }",
        ] {
            let query = QUERY.replace("__START__", "$start = [DateTime]::UtcNow").replace("__BASELINE__", "$null");
            let output = Command::new("powershell.exe").args(["-NoProfile", "-NonInteractive", "-Command", &format!("{stub}; {query}")]).output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            let parsed = parse_snapshot(&String::from_utf8_lossy(&output.stdout)).unwrap();
            assert!(parsed.ok, "{parsed:?}");
            assert!(parsed.whea.is_empty() && parsed.display.is_empty());
        }
    }

    #[test]
    fn query_catches_bad_xml_without_event_log() {
        let stub = r#"function Get-WinEvent { param($FilterHashtable,$MaxEvents,$ErrorAction)
            $row = [pscustomobject]@{ TimeCreated=[DateTime]::UtcNow.AddSeconds(1); RecordId=1; Id=17; Message='x' }
            $row | Add-Member -MemberType ScriptMethod -Name ToXml -Value { '<broken' }
            $row
        }"#;
        let query = QUERY.replace("__START__", "$start = [DateTime]::UtcNow").replace("__BASELINE__", "0");
        let output = Command::new("powershell.exe").args(["-NoProfile", "-NonInteractive", "-Command", &format!("{stub}; {query}")]).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let parsed = parse_snapshot(&String::from_utf8_lossy(&output.stdout)).unwrap();
        assert!(!parsed.ok);
        assert_eq!(parsed.stage, "parse");
        assert_eq!(parsed.reason_code.as_deref(), Some("malformed-output"));
    }

    #[test]
    fn query_transforms_valid_event_without_event_log() {
        let stub = r#"function Get-WinEvent { param($FilterHashtable,$MaxEvents,$ErrorAction)
            $row = [pscustomobject]@{ TimeCreated=[DateTime]::UtcNow.AddSeconds(1); RecordId=1; Id=17; Message='x' }
            $row | Add-Member -MemberType ScriptMethod -Name ToXml -Value { '<Event><EventData><Data Name="PrimaryDeviceName">PCI\VEN_8086&amp;DEV_E20B</Data></EventData></Event>' }
            $row
        }"#;
        let query = QUERY.replace("__START__", "$start = [DateTime]::UtcNow").replace("__BASELINE__", "0");
        let output = Command::new("powershell.exe").args(["-NoProfile", "-NonInteractive", "-Command", &format!("{stub}; {query}")]).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let parsed = parse_snapshot(&String::from_utf8_lossy(&output.stdout)).unwrap();
        assert!(parsed.ok, "{parsed:?}");
        assert_eq!(parsed.whea[0].device, "PCI\\VEN_8086&DEV_E20B");
    }

    #[test]
    fn query_reports_the_failing_stage_without_event_log() {
        for (stage, baseline, condition) in [
            ("display-baseline", "$null", "$MaxEvents -eq 1"),
            ("whea-query", "0", "$FilterHashtable.ProviderName -eq 'Microsoft-Windows-WHEA-Logger'"),
            ("display-fault", "0", "$FilterHashtable.ProviderName -eq 'Display'"),
        ] {
            let stub = format!("function Get-WinEvent {{ param($FilterHashtable,$MaxEvents,$ErrorAction) if ({condition}) {{ throw 'fixture read failure' }} }}");
            let query = QUERY.replace("__START__", "$start = [DateTime]::UtcNow").replace("__BASELINE__", baseline);
            let output = Command::new("powershell.exe").args(["-NoProfile", "-NonInteractive", "-Command", &format!("{stub}; {query}")]).output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            let parsed = parse_snapshot(&String::from_utf8_lossy(&output.stdout)).unwrap();
            assert!(!parsed.ok);
            assert_eq!(parsed.stage, stage);
            assert_eq!(parsed.reason_code.as_deref(), Some("channel-unreadable"));
        }
    }

    #[test]
    fn staged_failures_keep_display_results_and_recovery_warning() {
        for stage in ["display-baseline", "whea-query", "display-fault", "parse"] {
            let response = json!({"ok":false,"stage":stage,"reasonCode":if stage == "parse" {"malformed-output"} else {"channel-unreadable"},
                "error":"failure","baseline":0,"baselineOk":stage != "display-baseline","wheaOk":false,"displayOk":stage == "whea-query" || stage == "parse",
                "whea":[],"display":[{"recordId":1,"id":4101,"time":"t","message":"m"}]}).to_string();
            let reader = FakeReader::new(Ok(response));
            let monitor = lane(reader.clone());
            monitor.start(1_800_000_000_000.0, &target()).unwrap();
            let failed = monitor.snapshot();
            assert_eq!(failed["stage"], stage);
            if stage == "whea-query" || stage == "parse" { assert_eq!(failed["displayFaultCount"], 1); }
            let first = failed["coverage"]["firstFailureAtUnix"].clone();
            *reader.response.lock().unwrap() = Ok(snapshot(0,json!([]),json!([])));
            let stopped = monitor.stop().unwrap();
            assert_eq!(stopped["available"], true);
            assert_eq!(stopped["coverage"]["continuous"], false);
            assert_eq!(stopped["coverage"]["firstFailureAtUnix"], first);
            assert_eq!(stopped["wheaWarning"]["stage"], stage);
            assert_eq!(stopped["error"], "failure");
        }
    }

    struct FakeReader {
        response: Mutex<Result<String, String>>,
        calls: AtomicUsize,
        baselines: Mutex<Vec<Option<u64>>>,
    }

    impl FakeReader {
        fn new(response: Result<String, String>) -> Arc<Self> {
            Arc::new(Self { response: Mutex::new(response), calls: AtomicUsize::new(0), baselines: Mutex::new(Vec::new()) })
        }
    }

    impl WheaReader for FakeReader {
        fn read(&self, _started_at_iso: &str, baseline: Option<u64>) -> Result<String, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.baselines.lock().unwrap().push(baseline);
            self.response.lock().unwrap().clone()
        }
    }

    fn target() -> Value {
        json!({"pciVendorId":"0x8086","pciDeviceId":"0x0000e20b","deviceKey":"pci:0x00008086:0x0000e20b@3:0.0"})
    }

    fn lane(reader: Arc<FakeReader>) -> WheaMonitor { WheaMonitor::with_poll_ms(Box::new(ArcReader(reader)), 60_000) }

    struct ArcReader(Arc<FakeReader>);
    impl WheaReader for ArcReader {
        fn read(&self, started_at_iso: &str, baseline: Option<u64>) -> Result<String, String> {
            self.0.read(started_at_iso, baseline)
        }
    }

    fn snapshot(baseline: u64, whea: Value, display: Value) -> String {
        json!({"ok":true,"stage":"ok","reasonCode":null,"error":null,"baselineOk":true,"wheaOk":true,"displayOk":true,"baseline": baseline, "whea": whea, "display": display}).to_string()
    }

    #[test]
    fn only_display_faults_after_the_baseline_count() {
        let reader = FakeReader::new(Ok(snapshot(100,
            json!([]),
            json!([
                {"recordId":100,"id":4101,"time":"t","message":"at baseline"},
                {"recordId":99,"id":4097,"time":"t","message":"before baseline"},
                {"recordId":101,"id":4101,"time":"t","message":"after baseline"},
                {"recordId":102,"id":4106,"time":"t","message":"recovery notice"},
                {"recordId":103,"id":4107,"time":"t","message":"recovered"}
            ]))));
        let monitor = lane(reader);
        monitor.start(1_800_000_000_000.0, &target()).unwrap();
        let state = monitor.snapshot();
        assert_eq!(state["displayFaultCount"], json!(1), "only 4101 above baseline: {state}");
        assert_eq!(state["displayFaults"][0]["id"], json!(4101));
        monitor.stop().unwrap();
    }

    #[test]
    fn a_preexisting_display_record_leaves_the_lane_clean() {
        let reader = FakeReader::new(Ok(snapshot(500,
            json!([]),
            json!([{"recordId":500,"id":4101,"time":"t","message":"pre-existing"}]))));
        let monitor = lane(reader);
        monitor.start(1_800_000_000_000.0, &target()).unwrap();
        let state = monitor.snapshot();
        assert_eq!(state["available"], json!(true));
        assert_eq!(state["displayFaultCount"], json!(0));
        assert_eq!(state["error"], Value::Null);
        monitor.stop().unwrap();
    }

    #[test]
    fn whea_records_for_another_device_are_not_attributed_to_this_gpu() {
        let reader = FakeReader::new(Ok(snapshot(0,
            json!([
                {"recordId":1,"id":17,"time":"t","device":"PCI\\VEN_8086&DEV_A294&SUBSYS_00000000","message":"root port"},
                {"recordId":2,"id":17,"time":"t","device":"PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000","message":"our GPU"}
            ]),
            json!([]))));
        let monitor = lane(reader);
        monitor.start(1_800_000_000_000.0, &target()).unwrap();
        let state = monitor.snapshot();
        assert_eq!(state["errorCount"], json!(1), "only the GPU record counts: {state}");
        assert!(state["records"][0]["device"].as_str().unwrap().contains("DEV_E20B"));
        monitor.stop().unwrap();
    }

    #[test]
    fn an_unreadable_log_is_not_a_clean_zero() {
        let reader = FakeReader::new(Err("the event log is unavailable".into()));
        let monitor = lane(reader);
        monitor.start(1_800_000_000_000.0, &target()).unwrap();
        let state = monitor.snapshot();
        assert_eq!(state["available"], json!(false));
        assert!(state["error"].as_str().unwrap().contains("event log"));
        monitor.stop().unwrap();
    }

    #[test]
    fn a_query_that_reports_its_own_failure_is_not_clean() {
        let reader = FakeReader::new(Ok(json!({
            "ok":false,"stage":"whea-query","reasonCode":"access-denied","baselineOk":true,"wheaOk":false,"displayOk":true,"error":"the WHEA log could not be read: access denied",
            "baseline":0,"whea":[],"display":[]
        }).to_string()));
        let monitor = lane(reader);
        monitor.start(1_800_000_000_000.0, &target()).unwrap();
        let state = monitor.snapshot();
        assert_eq!(state["available"], json!(false), "a failed query is not an empty log");
        assert!(state["error"].as_str().unwrap().contains("access denied"));
        monitor.stop().unwrap();
    }

    #[test]
    fn a_failed_baseline_capture_is_not_verified() {
        let reader = FakeReader::new(Ok(json!({
            "ok":false,"stage":"display-baseline","reasonCode":"channel-unreadable","baselineOk":false,"wheaOk":true,"displayOk":false,"error":"the Display log could not be read: the service is not running",
            "baseline":0,"whea":[],"display":[]
        }).to_string()));
        let monitor = lane(reader);
        monitor.start(1_800_000_000_000.0, &target()).unwrap();
        let state = monitor.snapshot();
        assert_eq!(state["available"], json!(false));
        assert!(state["error"].as_str().unwrap().contains("Display log"));
        monitor.stop().unwrap();
    }

    #[test]
    fn a_successful_empty_log_is_legitimately_clean() {
        let reader = FakeReader::new(Ok(json!({
            "ok":true,"stage":"ok","reasonCode":null,"baselineOk":true,"wheaOk":true,"displayOk":true,"error":null,"baseline":12,"whea":[],"display":[]
        }).to_string()));
        let monitor = lane(reader);
        monitor.start(1_800_000_000_000.0, &target()).unwrap();
        let state = monitor.snapshot();
        assert_eq!(state["available"], json!(true), "an empty log after a successful query is clean");
        assert_eq!(state["error"], Value::Null);
        assert_eq!(state["errorCount"], json!(0));
        assert_eq!(state["displayFaultCount"], json!(0));
        assert_eq!(state["wheaWarning"], Value::Null);
        assert_eq!(state["coverage"]["continuous"], true);
        assert_eq!(state["coverage"]["samples"], 1);
        monitor.stop().unwrap();
    }

    #[test]
    fn a_malformed_document_is_reported_not_zeroed() {
        let reader = FakeReader::new(Ok("not json".into()));
        let monitor = lane(reader);
        monitor.start(1_800_000_000_000.0, &target()).unwrap();
        let state = monitor.snapshot();
        assert_eq!(state["available"], json!(false));
        assert!(state["error"].as_str().unwrap().contains("unreadable"));
        monitor.stop().unwrap();
    }

    #[test]
    fn the_display_recovery_ids_are_never_fault_ids() {
        for id in [4106_u64, 4107] {
            assert!(!DISPLAY_FAULT_IDS.contains(&id), "{id} is a recovery notice");
        }
        for id in [4101_u64, 4097, 4113, 4115] {
            assert!(DISPLAY_FAULT_IDS.contains(&id), "{id} is a driver fault");
        }
    }

    #[test]
    fn the_baseline_is_captured_once_and_reused() {
        let reader = FakeReader::new(Ok(snapshot(7, json!([]), json!([]))));
        let monitor = lane(reader.clone());
        monitor.start(1_800_000_000_000.0, &target()).unwrap();
        let baselines = reader.baselines.lock().unwrap().clone();
        assert_eq!(baselines.first(), Some(&None), "the first read captures the baseline");
        monitor.stop().unwrap();
        let baselines = reader.baselines.lock().unwrap().clone();
        assert!(baselines.iter().skip(1).all(|baseline| *baseline == Some(7)),
            "later reads pass the captured record id: {baselines:?}");
    }
}

pub fn parse_count(stdout: &str) -> Option<u64> {
    let token = stdout.trim().split_whitespace().next().unwrap_or("");
    let digits: String = token.chars().take_while(|ch| ch.is_ascii_digit() || matches!(ch, '-' | '+')).collect();
    digits.parse::<i64>().ok().filter(|count| *count >= 0).map(|count| count as u64)
}
