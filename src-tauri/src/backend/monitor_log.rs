//! Native Monitoring log writer (port of src/main/monitor-log.js).
//! Appends one aligned line per telemetry sample to
//! `<Documents>\Arc Power\monitor-YYYYMMDD.txt`; IO failures return
//! `{ ok:false, error }` and never abort the caller.
use super::platform_context::{known_folder_path, KnownFolder};
use super::wire::WireValue;
use serde_json::{json, Value};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Day-files kept for the Monitoring log. Retention deletes only
/// `monitor-YYYYMMDD.txt` files older than this many days (including today).
pub(crate) const MONITOR_LOG_RETENTION_DAYS: i64 = 14;
/// Pending lines reach the file at this cadence; a crash loses at most one
/// interval instead of the whole session.
const FLUSH_INTERVAL: Duration = Duration::from_secs(1);
/// A wedged disk must not grow the pending buffer without bound.
const MAX_PENDING_BYTES: usize = 4 * 1024 * 1024;

const COLUMNS: [(&str, usize); 23] = [
    ("timestamp", 19), ("gpuClockMhz", 11), ("memClockMhz", 11), ("tempC", 5),
    ("powerW", 6), ("utilPct", 7), ("fanRpm", 6), ("cpuUtilPct", 10),
    ("cpuTempC", 8), ("cpuFreqMhz", 10), ("gpuMemUsedGb", 12), ("fps", 3),
    ("gpuVoltageV", 11), ("vramTempC", 9), ("cpuPowerW", 9), ("memoryUsedGb", 13),
    ("memoryCapacityGb", 16), ("frameTimeMs", 11), ("avgFps", 7), ("low1Pct", 7),
    ("low01Pct", 8), ("p99", 5), ("cpuFreqSource", 17),
];

pub(crate) fn monitor_log_header() -> String {
    COLUMNS.iter().map(|(key, width)| pad(key, *width)).collect::<Vec<_>>().join(" | ")
}

static MONITOR_LOG: OnceLock<Mutex<MonitorLog>> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LocalDateTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

/// One buffered, append-only day-file writer. The handle stays open until the
/// date rolls (or the file disappears); samples are queued in memory and
/// written by the flush thread, so the steady state is one open per day and
/// one write per flush interval instead of one open/write/close per sample.
struct MonitorLog {
    current: Option<PathBuf>,
    header_written: bool,
    file: Option<File>,
    pending: String,
}

impl MonitorLog {
    fn new() -> Self {
        Self { current: None, header_written: false, file: None, pending: String::new() }
    }

    fn append(&mut self, sample: &[(String, WireValue)], dir: &Path, now: LocalDateTime) -> Result<PathBuf, String> {
        let file = day_file(dir, now);
        if self.current.as_deref() != Some(file.as_path()) {
            // Date roll: land the previous day's buffer before switching.
            self.flush()?;
            self.current = Some(file.clone());
            self.file = None;
            self.header_written = false;
        }
        if self.file.is_none() {
            self.open(&file, dir, Some(now))?;
        }
        self.pending.push_str(&format_sample(sample));
        self.pending.push('\n');
        Ok(file)
    }

    fn open(&mut self, file: &Path, dir: &Path, today: Option<LocalDateTime>) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
        let mut handle = OpenOptions::new().create(true).append(true).open(file)
            .map_err(|error| error.to_string())?;
        // Preserve the port: each process writes one header per day-file it
        // opens, even when the file already exists (an app restart same day).
        if !self.header_written {
            handle.write_all(monitor_log_header().as_bytes()).map_err(|error| error.to_string())?;
            handle.write_all(b"\n").map_err(|error| error.to_string())?;
            self.header_written = true;
        }
        self.file = Some(handle);
        if let Some(now) = today { retain_days(dir, now); }
        Ok(())
    }

    /// Write the queued lines. When the day-file was removed under us
    /// (ui-verify clean slate / manual delete) reopen it first so the header
    /// is not lost on the recreated file.
    fn flush(&mut self) -> Result<(), String> {
        if self.pending.is_empty() { return Ok(()); }
        let Some(path) = self.current.clone() else {
            self.pending.clear();
            return Ok(());
        };
        if !path.exists() {
            self.file = None;
            self.header_written = false;
            let dir = path.parent().ok_or("monitor log directory is unavailable")?.to_path_buf();
            self.open(&path, &dir, None)?;
        }
        let written = match self.file.as_mut() {
            Some(handle) => handle.write_all(self.pending.as_bytes()).and_then(|_| handle.flush()),
            None => Err(std::io::Error::new(std::io::ErrorKind::NotFound, "monitor log is not open")),
        };
        match written {
            Ok(()) => { self.pending.clear(); Ok(()) }
            Err(error) => {
                if self.pending.len() > MAX_PENDING_BYTES { self.pending.clear(); }
                Err(error.to_string())
            }
        }
    }
}

impl Drop for MonitorLog {
    fn drop(&mut self) {
        if let Err(error) = self.flush() {
            eprintln!("[monitor-log] final flush failed: {error}");
        }
    }
}

fn day_file(dir: &Path, now: LocalDateTime) -> PathBuf {
    dir.join(format!("monitor-{:04}{:02}{:02}.txt", now.year, now.month, now.day))
}

/// Delete `monitor-YYYYMMDD.txt` files older than the retention window. Only
/// that exact name shape is touched; other files and directories in the log
/// directory are left alone. Best effort: a locked file is retried next open.
fn retain_days(dir: &Path, now: LocalDateTime) {
    let cutoff = days_from_civil(now.year, now.month, now.day) - MONITOR_LOG_RETENTION_DAYS + 1;
    let Ok(entries) = std::fs::read_dir(dir) else { return; };
    for entry in entries.flatten() {
        if !entry.file_type().map(|kind| kind.is_file()).unwrap_or(false) { continue; }
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue; };
        let Some((year, month, day)) = parse_day_file(name) else { continue; };
        if days_from_civil(year, month, day) < cutoff {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn parse_day_file(name: &str) -> Option<(i32, u32, u32)> {
    let digits = name.strip_prefix("monitor-")?.strip_suffix(".txt")?;
    if digits.len() != 8 || !digits.bytes().all(|byte| byte.is_ascii_digit()) { return None; }
    let year = digits.get(0..4)?.parse().ok()?;
    let month: u32 = digits.get(4..6)?.parse().ok()?;
    let day: u32 = digits.get(6..8)?.parse().ok()?;
    (year >= 1 && (1..=12).contains(&month) && (1..=31).contains(&day)).then_some((year, month, day))
}

/// Days since the Unix epoch (Howard Hinnant's civil calendar algorithm) so
/// retention compares dates without a timezone or a date dependency.
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year } as i64;
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * i64::from(shifted_month) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn ensure_flush_thread() {
    static FLUSH_THREAD: OnceLock<()> = OnceLock::new();
    FLUSH_THREAD.get_or_init(|| {
        let spawned = std::thread::Builder::new().name("monitor-log-flush".into()).spawn(|| loop {
            std::thread::sleep(FLUSH_INTERVAL);
            flush_now();
        });
        if let Err(error) = spawned {
            eprintln!("[monitor-log] periodic flush thread unavailable: {error}");
        }
    });
}

/// Flush pending lines. The host calls this during shutdown.
pub fn flush_now() {
    let Some(log) = MONITOR_LOG.get() else { return; };
    match log.lock() {
        Ok(mut log) => {
            if let Err(error) = log.flush() {
                eprintln!("[monitor-log] flush failed: {error}");
            }
        }
        Err(_) => eprintln!("[monitor-log] flush skipped: lock is poisoned"),
    }
}

pub(crate) fn append(sample: &[(String, WireValue)], persisted_dir: Option<&str>) -> Value {
    ensure_flush_thread();
    let result = (|| {
        let now = local_now()?;
        let dir = effective_log_dir(persisted_dir)?;
        let mut state = MONITOR_LOG.get_or_init(|| Mutex::new(MonitorLog::new()))
            .lock().map_err(|_| "monitor log lock is poisoned".to_owned())?;
        state.append(sample, &dir, now)
    })();
    match result {
        Ok(file) => json!({"ok": true, "file": file.to_string_lossy()}),
        Err(error) => json!({"ok": false, "error": error}),
    }
}

pub(crate) fn effective_log_dir(persisted_dir: Option<&str>) -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("RID_MOCK_LOG_DIR").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    if let Some(dir) = persisted_dir.filter(|text| super::settings::is_absolute_win32_path(text)) {
        return Ok(PathBuf::from(dir));
    }
    known_folder_path(KnownFolder::Documents)
        .map(|documents| documents.join("Arc Power"))
        .map_err(|error| error.to_string())
}

fn format_sample(sample: &[(String, WireValue)]) -> String {
    let timestamp = number(entry(sample, "t")).and_then(local_from_epoch_seconds)
        .map(|value| format_local_datetime(value))
        .unwrap_or_else(|| "-".to_owned());
    format_sample_with_timestamp(sample, &timestamp)
}

fn format_sample_with_timestamp(sample: &[(String, WireValue)], timestamp: &str) -> String {
    COLUMNS.iter().map(|(key, width)| {
        let text = match *key {
            "timestamp" => timestamp.to_owned(),
            "gpuMemUsedGb" => format_gb(entry(sample, "gpuMemUsedBytes")),
            "memoryUsedGb" => format_gb(entry(sample, "memoryUsedBytes")),
            "memoryCapacityGb" => format_gb(entry(sample, "memoryCapacityBytes")),
            _ => cell_text(entry(sample, key)),
        };
        pad(&text, *width)
    }).collect::<Vec<_>>().join(" | ")
}

fn format_gb(value: Option<&WireValue>) -> String {
    match number(value) {
        Some(bytes) if bytes.is_finite() => one_decimal(bytes / 1e9),
        _ => "-".to_owned(),
    }
}

fn one_decimal(value: f64) -> String {
    let value = if value == 0.0 { 0.0 } else { value };
    format!("{:.1}", (value * 10.0).round() / 10.0)
}

fn entry<'a>(sample: &'a [(String, WireValue)], key: &str) -> Option<&'a WireValue> {
    sample.iter().find(|(name, _)| name == key).map(|(_, value)| value)
}

fn number(value: Option<&WireValue>) -> Option<f64> {
    match value? {
        WireValue::Number(number) => number.as_f64(),
        WireValue::SpecialNumber(text) => match text.as_str() {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            "-0" => Some(-0.0),
            _ => None,
        },
        _ => None,
    }
}

fn cell_text(value: Option<&WireValue>) -> String {
    match value {
        None | Some(WireValue::Undefined) | Some(WireValue::Null) => "-".to_owned(),
        Some(WireValue::Array(values)) if values.is_empty() => "-".to_owned(),
        Some(WireValue::Array(values)) => values.iter().map(array_text).collect::<Vec<_>>().join(";"),
        Some(WireValue::Number(number)) => number_text(number),
        Some(value) => literal_text(value),
    }
}

/// Array cells use JavaScript `String(item)` (no toFixed rounding).
fn array_text(value: &WireValue) -> String {
    match value {
        WireValue::Array(values) => values.iter().map(array_text).collect::<Vec<_>>().join(";"),
        WireValue::Number(number) => js_number_text(number),
        value => literal_text(value),
    }
}

fn literal_text(value: &WireValue) -> String {
    match value {
        WireValue::Undefined | WireValue::Null => "-".to_owned(),
        WireValue::Bool(value) => value.to_string(),
        WireValue::String(value) => value.clone(),
        WireValue::BigInt(value) => value.clone(),
        WireValue::SpecialNumber(value) if value == "-0" => "0".to_owned(),
        WireValue::SpecialNumber(value) => value.clone(),
        WireValue::Number(number) => js_number_text(number),
        WireValue::Array(values) => values.iter().map(array_text).collect::<Vec<_>>().join(";"),
        WireValue::Object(_) => "[object Object]".to_owned(),
    }
}

/// JavaScript `String(number)` for ordinary finite values.
fn js_number_text(number: &serde_json::Number) -> String {
    if let Some(value) = number.as_i64() { return value.to_string(); }
    if let Some(value) = number.as_u64() { return value.to_string(); }
    match number.as_f64() {
        Some(value) if value == 0.0 => "0".to_owned(),
        Some(value) if value.is_finite() => format!("{value}"),
        Some(value) if value.is_nan() => "NaN".to_owned(),
        Some(value) if value.is_sign_positive() => "Infinity".to_owned(),
        Some(_) => "-Infinity".to_owned(),
        None => number.to_string(),
    }
}

fn number_text(number: &serde_json::Number) -> String {
    if let Some(value) = number.as_i64() { return value.to_string(); }
    if let Some(value) = number.as_u64() { return value.to_string(); }
    let Some(value) = number.as_f64() else { return number.to_string(); };
    if !value.is_finite() {
        return if value.is_nan() { "NaN".to_owned() }
            else if value.is_sign_positive() { "Infinity".to_owned() }
            else { "-Infinity".to_owned() };
    }
    if value == 0.0 { return "0".to_owned(); }
    if value.fract() == 0.0 { return format!("{value}"); }
    // Match JavaScript toFixed(1): round half away from zero, then drop a
    // trailing .0 after the Number(...) conversion.
    let rounded = (value * 10.0).round() / 10.0;
    if rounded == 0.0 { "0".to_owned() }
    else if rounded.fract() == 0.0 { format!("{rounded}") }
    else { format!("{rounded:.1}") }
}

fn pad(text: &str, width: usize) -> String {
    if text.len() >= width { text.to_owned() } else { format!("{text:>width$}") }
}

fn format_local_datetime(value: LocalDateTime) -> String {
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        value.year, value.month, value.day, value.hour, value.minute, value.second)
}

#[cfg(windows)]
fn local_now() -> Result<LocalDateTime, String> {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut value: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut value) };
    checked_local(value).ok_or_else(|| "GetLocalTime returned invalid fields".to_owned())
}

#[cfg(not(windows))]
fn local_now() -> Result<LocalDateTime, String> {
    let snapshot = super::platform_context::clock_snapshot().map_err(|error| error.to_string())?;
    parse_iso_utc(&snapshot.now_iso).ok_or_else(|| "clock snapshot is not parseable".to_owned())
}

#[cfg(windows)]
fn local_from_epoch_seconds(seconds: f64) -> Option<LocalDateTime> {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    if !seconds.is_finite() { return None; }
    let millis = (seconds * 1000.0).trunc();
    if !millis.is_finite() || millis.abs() > 8.64e15 { return None; }
    // FILETIME counts 100 ns ticks from 1601-01-01; Unix epoch offset below.
    let ticks = (millis as i64).checked_add(11_644_473_600_000)?.checked_mul(10_000)?;
    if ticks < 0 { return None; }
    let file_time = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let mut utc: SYSTEMTIME = unsafe { std::mem::zeroed() };
    if unsafe { FileTimeToSystemTime(&file_time, &mut utc) } == 0 { return None; }
    let mut local: SYSTEMTIME = unsafe { std::mem::zeroed() };
    if unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) } == 0 { return None; }
    checked_local(local)
}

#[cfg(not(windows))]
fn local_from_epoch_seconds(seconds: f64) -> Option<LocalDateTime> {
    if !seconds.is_finite() { return None; }
    let millis = (seconds * 1000.0).trunc();
    if !millis.is_finite() || millis.abs() > 8.64e15 { return None; }
    let duration = std::time::Duration::from_millis(millis.unsigned_abs() as u64);
    let instant = if millis >= 0.0 { std::time::UNIX_EPOCH.checked_add(duration) }
        else { std::time::UNIX_EPOCH.checked_sub(duration) }?;
    let snapshot = super::platform_context::ClockSnapshot::from_system_time(instant).ok()?;
    parse_iso_utc(&snapshot.now_iso)
}

#[cfg(not(windows))]
fn parse_iso_utc(text: &str) -> Option<LocalDateTime> {
    let year = text.get(0..4)?.parse().ok()?;
    let month = text.get(5..7)?.parse().ok()?;
    let day = text.get(8..10)?.parse().ok()?;
    let hour = text.get(11..13)?.parse().ok()?;
    let minute = text.get(14..16)?.parse().ok()?;
    let second = text.get(17..19)?.parse().ok()?;
    Some(LocalDateTime { year, month, day, hour, minute, second })
}

#[cfg(windows)]
fn checked_local(value: windows_sys::Win32::Foundation::SYSTEMTIME) -> Option<LocalDateTime> {
    let date = LocalDateTime {
        year: i32::from(value.wYear), month: u32::from(value.wMonth), day: u32::from(value.wDay),
        hour: u32::from(value.wHour), minute: u32::from(value.wMinute), second: u32::from(value.wSecond),
    };
    (date.year >= 1 && (1..=12).contains(&date.month) && (1..=31).contains(&date.day)
        && date.hour < 24 && date.minute < 60 && date.second < 60).then_some(date)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::wire::{decode, encode_json};

    fn sample_entries(sample: Value) -> Vec<(String, WireValue)> {
        let encoded = encode_json(&json!([sample])).unwrap();
        let WireValue::Array(mut args) = decode(&encoded).unwrap() else { panic!("array") };
        let WireValue::Object(entries) = args.remove(0) else { panic!("object") };
        entries
    }

    fn fixed_sample() -> Vec<(String, WireValue)> {
        sample_entries(json!({
            "t": 1700000000,
            "gpuClockMhz": 2400,
            "memClockMhz": 1187.5,
            "tempC": 60,
            "powerW": 38.79999999993015,
            "utilPct": 42,
            "fanRpm": [1200, 0],
            "cpuUtilPct": null,
            "gpuMemUsedBytes": 3000000000_u64,
            "fps": 60,
            "gpuVoltageV": 1.05,
            "vramTempC": 72,
            "cpuPowerW": 88.5,
            "memoryUsedBytes": 12400000000_u64,
            "memoryCapacityBytes": 34359738368_u64,
            "frameTimeMs": 16.6667,
            "avgFps": 59.9,
            "low1Pct": 55.5,
            "low01Pct": 50.1,
            "p99": 17.2,
            "cpuFreqSource": "power-information"
        }))
    }

    #[test]
    fn header_and_line_append_cpu_frequency_source_to_electron_columns() {
        assert_eq!(monitor_log_header(),
            "          timestamp | gpuClockMhz | memClockMhz | tempC | powerW | utilPct | fanRpm | cpuUtilPct | cpuTempC | cpuFreqMhz | gpuMemUsedGb | fps | gpuVoltageV | vramTempC | cpuPowerW |  memoryUsedGb | memoryCapacityGb | frameTimeMs |  avgFps | low1Pct | low01Pct |   p99 |     cpuFreqSource");
        assert_eq!(format_sample_with_timestamp(&fixed_sample(), "2023-11-14 22:13:20"),
            "2023-11-14 22:13:20 |        2400 |      1187.5 |    60 |   38.8 |      42 | 1200;0 |          - |        - |          - |          3.0 |  60 |         1.1 |        72 |      88.5 |          12.4 |             34.4 |        16.7 |    59.9 |    55.5 |     50.1 |  17.2 | power-information");
    }

    #[test]
    fn cells_handle_missing_empty_and_nonfinite_values() {
        let sample = sample_entries(json!({"fanRpm": [], "powerW": 3.0, "fps": 1.25, "cpuUtilPct": "n/a"}));
        assert_eq!(format_sample_with_timestamp(&sample, "-"),
            "                  - |           - |           - |     - |      3 |       - |      - |        n/a |        - |          - |            - | 1.3 |           - |         - |         - |             - |                - |           - |       - |       - |        - |     - |                 -");
    }

    #[test]
    fn array_cells_use_javascript_string_not_tofixed() {
        let sample = sample_entries(json!({"fanRpm": [1200.55, 0.1]}));
        assert!(format_sample_with_timestamp(&sample, "-").contains("1200.55;0.1"));
    }

    #[test]
    fn float_cells_match_javascript_tofixed() {
        let number = |value: f64| serde_json::Number::from_f64(value).unwrap();
        for (value, expected) in [
            (1.25, "1.3"), (-1.25, "-1.3"), (1.96, "2"), (2.675, "2.7"),
            (0.05, "0.1"), (0.04, "0"), (99.99, "100"), (3.0, "3"), (-0.0, "0"),
        ] {
            assert_eq!(number_text(&number(value)), expected, "{value}");
        }
        assert_eq!(one_decimal(1.96), "2.0");
        assert_eq!(one_decimal(1.25), "1.3");
        assert_eq!(one_decimal(-0.0), "0.0");
    }

    fn temp_root() -> PathBuf {
        let root = std::env::temp_dir().join(format!("arc-monitor-log-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&root).unwrap();
        root
    }

    fn day(month: u32, day: u32) -> LocalDateTime {
        LocalDateTime { year: 2026, month, day, hour: 12, minute: 0, second: 0 }
    }

    #[test]
    fn append_buffers_until_flush_and_recreates_after_delete() {
        let root = temp_root();
        let sample = fixed_sample();
        let mut log = MonitorLog::new();
        let file = log.append(&sample, &root, day(11, 8)).unwrap();
        // The header lands on open; the sample waits in the buffer.
        assert_eq!(std::fs::read_to_string(&file).unwrap().lines().count(), 1);
        log.append(&sample, &root, day(11, 8)).unwrap();
        log.flush().unwrap();
        let first = std::fs::read_to_string(&file).unwrap();
        assert_eq!(first.matches(&monitor_log_header()).count(), 1);
        assert_eq!(first.lines().count(), 3);
        std::fs::remove_file(&file).unwrap();
        log.append(&sample, &root, day(11, 8)).unwrap();
        // Deletion is detected by the flush, which recreates header + line.
        log.flush().unwrap();
        let recreated = std::fs::read_to_string(&file).unwrap();
        assert_eq!(recreated.matches(&monitor_log_header()).count(), 1);
        assert_eq!(recreated.lines().count(), 2);
        drop(log);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn flush_interval_buffer_is_visible_after_flush() {
        let root = temp_root();
        let sample = fixed_sample();
        let mut log = MonitorLog::new();
        let file = log.append(&sample, &root, day(11, 8)).unwrap();
        log.append(&sample, &root, day(11, 8)).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap().lines().count(), 1);
        log.flush().unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(text.lines().count(), 3);
        assert!(text.lines().skip(1).all(|line| line.contains("2400")));
        drop(log);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn date_roll_flushes_the_previous_day_and_starts_a_new_header() {
        let root = temp_root();
        let sample = fixed_sample();
        let mut log = MonitorLog::new();
        let first = log.append(&sample, &root, day(11, 8)).unwrap();
        let second = log.append(&sample, &root, day(11, 9)).unwrap();
        log.flush().unwrap();
        assert!(first.ends_with("monitor-20261108.txt"));
        assert!(second.ends_with("monitor-20261109.txt"));
        assert_eq!(std::fs::read_to_string(&first).unwrap().lines().count(), 2);
        assert_eq!(std::fs::read_to_string(&second).unwrap().lines().count(), 2);
        log.append(&sample, &root, day(11, 9)).unwrap();
        log.flush().unwrap();
        assert_eq!(std::fs::read_to_string(&second).unwrap().lines().count(), 3);
        drop(log);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn retention_deletes_only_old_matching_day_files() {
        let root = temp_root();
        let sample = fixed_sample();
        for name in [
            "monitor-20261020.txt", // 19 days before 2026-11-08 -> deleted
            "monitor-20261026.txt", // exactly 13 days before -> kept
            "monitor-20261108.txt", // today -> kept
            "notes.txt",
            "monitor-2026.txt",
            "monitor-20261021.txt.bak",
            "monitor-20261301.txt", // invalid month -> not a day-file
            "monitor-2026110a.txt", // non-digit -> not a day-file
        ] {
            std::fs::write(root.join(name), name.as_bytes()).unwrap();
        }
        std::fs::create_dir(root.join("monitor-20261019.txt")).unwrap();
        let mut log = MonitorLog::new();
        log.append(&sample, &root, day(11, 8)).unwrap();
        assert!(!root.join("monitor-20261020.txt").exists());
        for name in [
            "monitor-20261026.txt", "monitor-20261108.txt", "notes.txt",
            "monitor-2026.txt", "monitor-20261021.txt.bak",
            "monitor-20261301.txt", "monitor-2026110a.txt",
        ] {
            assert!(root.join(name).exists(), "{name} must be retained");
        }
        assert!(root.join("monitor-20261019.txt").is_dir());
        drop(log);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn retention_keeps_the_window_boundary() {
        // 2026-11-08 is 19,860 days from 0000-03-01 in the civil algorithm;
        // assert the helper against known Unix-epoch dates instead.
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2026, 11, 8) - days_from_civil(2026, 10, 26), 13);
        assert_eq!(parse_day_file("monitor-20261108.txt"), Some((2026, 11, 8)));
        assert_eq!(parse_day_file("monitor-20261108.TXT"), None);
        assert_eq!(parse_day_file("monitor-2026118.txt"), None);
        assert_eq!(parse_day_file("xmonitor-20261108.txt"), None);
    }
}
