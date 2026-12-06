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

const QUERY: &str = concat!(
    "$ErrorActionPreference = \"SilentlyContinue\"; ",
    "__START__; ",
    "$ids = @(4101,4097,4113,4115,4109); ",
    "$ok = $true; $errorText = $null; ",
    "$baseline = __BASELINE__; ",
    "if ($null -eq $baseline) { ",
    "  $errs = @(); ",
    "  $newest = @(Get-WinEvent -FilterHashtable @{ LogName = \"System\"; ProviderName = \"Display\" } -MaxEvents 1 -ErrorAction SilentlyContinue -ErrorVariable +errs); ",
    "  $real = @($errs | Where-Object { $_.Exception.Message -notmatch \"No events were found\" }); ",
    "  if ($real.Count -gt 0) { $ok = $false; $errorText = \"the Display log could not be read: \" + $real[0].Exception.Message } ",
    "  elseif ($newest.Count -gt 0) { $baseline = [int64]$newest[0].RecordId } else { $baseline = [int64]0 }; ",
    "} ",
    "$whea = @(); ",
    "if ($ok) { ",
    "  $errs = @(); ",
    "  $whea = @(Get-WinEvent -FilterHashtable @{ LogName = \"System\"; ProviderName = \"Microsoft-Windows-WHEA-Logger\"; StartTime = $start } -ErrorAction SilentlyContinue -ErrorVariable +errs | ",
    "    Where-Object { $_.TimeCreated.ToUniversalTime() -gt $start } | ",
    "    ForEach-Object { $xml = [xml]$_.ToXml(); ",
    "      $device = (@($xml.Event.EventData.Data) | Where-Object { $_.Name -eq \"PrimaryDeviceName\" } | Select-Object -First 1).\"#text\"; ",
    "      [pscustomobject]@{ recordId = [int64]$_.RecordId; id = [int]$_.Id; ",
    "        time = $_.TimeCreated.ToUniversalTime().ToString(\"o\"); device = $device; message = $_.Message } }); ",
    "  $real = @($errs | Where-Object { $_.Exception.Message -notmatch \"No events were found\" }); ",
    "  if ($real.Count -gt 0) { $ok = $false; $errorText = \"the WHEA log could not be read: \" + $real[0].Exception.Message; $whea = @() }; ",
    "} ",
    "$display = @(); ",
    "if ($ok) { ",
    "  $errs = @(); ",
    "  $display = @(Get-WinEvent -FilterHashtable @{ LogName = \"System\"; ProviderName = \"Display\"; StartTime = $start } -ErrorAction SilentlyContinue -ErrorVariable +errs | ",
    "    Where-Object { ($ids -contains $_.Id) -and ([int64]$_.RecordId -gt [int64]$baseline) } | ",
    "    ForEach-Object { [pscustomobject]@{ recordId = [int64]$_.RecordId; id = [int]$_.Id; ",
    "      time = $_.TimeCreated.ToUniversalTime().ToString(\"o\"); message = $_.Message } }); ",
    "  $real = @($errs | Where-Object { $_.Exception.Message -notmatch \"No events were found\" }); ",
    "  if ($real.Count -gt 0) { $ok = $false; $errorText = \"the Display fault query could not be read: \" + $real[0].Exception.Message; $display = @() }; ",
    "} ",
    "[pscustomobject]@{ ok = $ok; error = $errorText; baseline = $baseline; whea = $whea; display = $display } | ConvertTo-Json -Depth 4 -Compress",
);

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
    pub baseline_record_id: u64,
    pub whea: Vec<FaultRecord>,
    pub display: Vec<FaultRecord>,
}

/// Parse the one-shot JSON the reader returns. A malformed document is not a
/// clean zero: the caller reports `available:false`.
pub fn parse_snapshot(stdout: &str) -> Option<EventLogSnapshot> {
    let value: Value = serde_json::from_str(stdout.trim()).ok()?;
    let records = |key: &str| -> Vec<FaultRecord> {
        value.get(key).and_then(Value::as_array).map(|rows| rows.iter().map(|row| FaultRecord {
            record_id: row.get("recordId").and_then(Value::as_u64).unwrap_or(0),
            id: row.get("id").and_then(Value::as_u64).unwrap_or(0),
            time: row.get("time").and_then(Value::as_str).unwrap_or_default().to_owned(),
            device: row.get("device").and_then(Value::as_str).unwrap_or_default().to_owned(),
            message: row.get("message").and_then(Value::as_str).unwrap_or_default().to_owned(),
        }).collect()).unwrap_or_default()
    };
    Some(EventLogSnapshot {
        ok: value.get("ok").and_then(Value::as_bool).unwrap_or(true),
        error: value.get("error").and_then(Value::as_str)
            .filter(|text| !text.is_empty()).map(str::to_owned),
        baseline_record_id: value.get("baseline").and_then(Value::as_u64).unwrap_or(0),
        whea: records("whea"),
        display: records("display"),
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
        if !cfg!(windows) { return; }
        let baseline = self.baseline.lock().ok().and_then(|value| *value);
        let token = self.token.lock().ok().and_then(|value| value.clone());
        let iso = super::platform_context::ClockSnapshot::from_system_time(
            UNIX_EPOCH + Duration::from_millis(started.max(0.0).round() as u64))
            .map(|clock| clock.now_iso)
            .unwrap_or_else(|_| "1970-01-01T00:00:00.000Z".into());
        let update = match self.reader.read(&iso, baseline) {
            Ok(stdout) => match parse_snapshot(&stdout) {
                Some(snapshot) if snapshot.ok => {
                    if let Ok(mut slot) = self.baseline.lock() {
                        if slot.is_none() { *slot = Some(snapshot.baseline_record_id); }
                    }
                    let Some(token) = token else {
                        let state = json!({
                            "available":false,"checked":true,
                            "error":"the run's GPU identity is unavailable for WHEA attribution",
                            "lastCheckedAt":now_ms(),
                        });
                        if let Ok(mut current) = self.state.lock() { merge_object(&mut current, &state); }
                        return;
                    };
                    let whea = attributable_whea(&snapshot.whea, &token);
                    // Defence in depth: the query already filters, but the lane
                    // re-checks the id and the baseline so a reader that
                    // returns extra records cannot fault a run.
                    let display: Vec<FaultRecord> = snapshot.display.iter()
                        .filter(|record| DISPLAY_FAULT_IDS.contains(&record.id)
                            && record.record_id > snapshot.baseline_record_id)
                        .cloned().collect();
                    json!({
                        "available":true,"checked":true,
                        "errorCount":whea.len() as u64,
                        "records":summary(&whea),
                        "displayFaultCount":display.len() as u64,
                        "displayFaults":summary(&display),
                        "baselineRecordId":snapshot.baseline_record_id,
                        "error":Value::Null,"lastCheckedAt":now_ms(),
                    })
                }
                // The query ran but reported its own failure: the log is
                // unreadable, not an empty log.
                Some(snapshot) => json!({
                    "available":false,"checked":true,
                    "error":truncate(snapshot.error.as_deref()
                        .unwrap_or("the Event Log query did not succeed"), ERROR_LIMIT),
                    "lastCheckedAt":now_ms(),
                }),
                None => json!({
                    "available":false,"checked":true,
                    "error":"Event Log query returned an unreadable document",
                    "lastCheckedAt":now_ms(),
                }),
            },
            Err(error) => json!({
                "available":false,"checked":true,
                "error":truncate(&error, ERROR_LIMIT),"lastCheckedAt":now_ms(),
            }),
        };
        if let Ok(mut state) = self.state.lock() { merge_object(&mut state, &update); }
    }
}

fn initial_state() -> Value {
    json!({
        "available":cfg!(windows),"checked":false,"errorCount":0,"records":[],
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
    String::from_utf16(&text.encode_utf16().take(max).collect::<Vec<_>>())
        .unwrap_or_else(|_| String::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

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
        json!({"baseline": baseline, "whea": whea, "display": display}).to_string()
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
            "ok":false,"error":"the WHEA log could not be read: access denied",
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
            "ok":false,"error":"the Display log could not be read: the service is not running",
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
            "ok":true,"error":null,"baseline":12,"whea":[],"display":[]
        }).to_string()));
        let monitor = lane(reader);
        monitor.start(1_800_000_000_000.0, &target()).unwrap();
        let state = monitor.snapshot();
        assert_eq!(state["available"], json!(true), "an empty log after a successful query is clean");
        assert_eq!(state["error"], Value::Null);
        assert_eq!(state["errorCount"], json!(0));
        assert_eq!(state["displayFaultCount"], json!(0));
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
