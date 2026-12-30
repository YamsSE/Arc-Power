//! Native PresentMon console sidecar FPS source.
//!
//! Ports the Electron-era M17c/M17d lane (`src/main/fps-etw.js`,
//! `src/renderer/pure/presentmon-csv.ts`, `src/main/fps-percentiles.js`):
//! spawn `PresentMon64.exe` for the foreground process, parse its name-based
//! CSV stdout stream, prefer the display-cadence column, keep a ~500 ms parse
//! window and a ~2.5 s stale horizon, and expose the shared foreground sample
//! shape. Every failure resolves to `None` - never a panic, never an invented
//! FPS.
//!
//! The sidecar is lazy: nothing is spawned until a foreground poll needs it.
//! Spawn flags are pinned from the PresentMon v2.5.1 console contract
//! (--process_id, --output_stdout, --qpc_time_ms, --no_console_stats,
//! --exclude_dropped, --terminate_on_proc_exit, --session_name ArcPower,
//! --stop_existing_session). ETW session creation requires elevation; the
//! packaged host is elevated, and an unelevated run simply sees the sidecar
//! exit without a header and backs off.

use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

pub const PRESENTMON_FILENAME: &str = "PresentMon64.exe";
/// How often the buffered CSV window is parsed into a ring entry.
pub const CADENCE_MS: f64 = 500.0;
/// A last-good parse older than this is stale and reports `None`.
pub const STALE_AFTER_MS: u64 = 2_500;
/// The stdout row buffer: the header plus the most recent data rows.
pub const MAX_BUFFERED_LINES: usize = 1024;
/// Same-target restart backoff when no spawn ever produced a CSV header
/// (the unelevated ETW-access-denied shape must not loop every poll).
pub const RESTART_BACKOFF_MS: u64 = 15_000;
/// The parser's rolling window around the newest row timestamp.
pub const WINDOW_MS: f64 = 500.0;
pub const RING_MAX: usize = 300;
pub const PERCENTILE_WINDOW_MS: f64 = 60_000.0;
pub const AVG_WINDOW_MS: f64 = 10_000.0;
pub const MIN_FRAMES_FOR_PERCENTILES: f64 = 60.0;
pub const MIN_FRAMES_FOR_001_PCT: f64 = 300.0;
const MAX_FRAMES_PER_ENTRY: u64 = 10_000;
const LOG_THROTTLE_MS: u64 = 5_000;

/// The pinned PresentMon v2.5.1 spawn arguments for one target process.
pub fn presentmon_args(pid: u32) -> Vec<String> {
    let mut args = vec!["--process_id".to_owned(), pid.to_string()];
    args.extend([
        "--output_stdout",
        "--qpc_time_ms",
        "--no_console_stats",
        "--exclude_dropped",
        "--terminate_on_proc_exit",
        "--session_name",
        "ArcPower",
        "--stop_existing_session",
    ].into_iter().map(str::to_owned));
    args
}

/// Candidate locations for the vendored sidecar, packaged first, then the
/// source-checkout tree (dev builds and tests).
pub fn presentmon_exe_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(directory) = exe.parent() {
            candidates.push(directory.join("resources").join("presentmon").join(PRESENTMON_FILENAME));
            candidates.push(directory.join("resources/app.asar.unpacked/src/main/backend/presentmon").join(PRESENTMON_FILENAME));
            let mut ancestor = Some(directory);
            while let Some(current) = ancestor {
                candidates.push(current.join("src-tauri/resources/presentmon").join(PRESENTMON_FILENAME));
                ancestor = current.parent();
            }
        }
    }
    candidates
}

/// First existing candidate, or `None` when the sidecar is not present.
pub fn presentmon_exe_path() -> Option<PathBuf> {
    presentmon_exe_candidates().into_iter().find(|path| path.is_file())
}

// ---------------------------------------------------------------------------
// PresentMon CSV parser (port of renderer/pure/presentmon-csv.ts)
// ---------------------------------------------------------------------------

const COL_PROCESS_ID: &str = "ProcessID";
const COL_MS_BETWEEN_PRESENTS: &str = "MsBetweenPresents";
const COL_MS_BETWEEN_DISPLAY_CHANGE: &str = "MsBetweenDisplayChange";
const COL_PRESENT_RUNTIME: &str = "PresentRuntime";
// PresentMon 2.5.1 with `--qpc_time_ms` writes `CPUStartQPCTimeInMs`; keep
// the older spellings accepted for historical fixtures/versions.
const COL_TIMESTAMPS: [&str; 3] = ["CPUStartQPCTimeInMs", "CPUStartQPCTime", "CPUStartTime"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CadenceBasis {
    Display,
    Present,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PresentFpsResult {
    /// FPS over the ~500 ms window (1000 / mean interval).
    pub fps: f64,
    /// The interval of the NEWEST matching row.
    pub last_sample_ms: f64,
    /// The newest matching row's timestamp, when the stream carries one.
    pub newest_ts: Option<f64>,
    /// The cadence basis that produced `fps`.
    pub basis: CadenceBasis,
    /// Coarse API class mapped from the CSV `PresentRuntime` column
    /// (`dxgi`, `dx9`, ...); `None` when the column is absent/unknown.
    pub api: Option<String>,
}

fn split_csv_line(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for character in line.chars() {
        if character == '"' {
            in_quotes = !in_quotes;
        } else if character == ',' && !in_quotes {
            out.push(std::mem::take(&mut current));
        } else {
            current.push(character);
        }
    }
    out.push(current);
    out
}

fn to_number(value: &str) -> Option<f64> {
    let trimmed = value.trim();
    if trimmed.is_empty() { return Some(0.0); }
    trimmed.parse::<f64>().ok().filter(|number| number.is_finite())
}

/// Map PresentMon's `PresentRuntime` CSV value to the canonical coarse API
/// id the overlay already renders (`apiLabelOf`). PresentMon 2.x reports
/// `DXGI` for all D3D10/11/12 runtimes and `D3D9` for D3D9; it cannot
/// distinguish DX11 from DX12, so keep the honest coarse `dxgi` class.
fn present_runtime_api(value: &str) -> Option<String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "dxgi" => Some("dxgi".to_owned()),
        "d3d9" => Some("dx9".to_owned()),
        "d3d10" => Some("dx10".to_owned()),
        "d3d11" => Some("dx11".to_owned()),
        "d3d12" => Some("dx12".to_owned()),
        "vulkan" | "vk" => Some("vulkan".to_owned()),
        "opengl" | "ogl" => Some("opengl".to_owned()),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ParsedRow {
    ms: f64,
    ts: Option<f64>,
    api: Option<String>,
}

fn collect_rows(
    lines: &[&str],
    pid: &str,
    col_pid: i32,
    col_ms: i32,
    col_ts: i32,
    col_runtime: i32,
) -> Vec<ParsedRow> {
    let mut rows = Vec::new();
    let required = col_pid.max(col_ms).max(col_ts).max(col_runtime);
    for line in lines.iter().skip(1) {
        let fields = split_csv_line(line);
        if fields.len() as i32 <= required { continue; }
        if fields[col_pid as usize].trim() != pid { continue; }
        let Some(ms) = to_number(&fields[col_ms as usize]) else { continue; };
        if ms <= 0.0 { continue; }
        let ts = if col_ts >= 0 { to_number(&fields[col_ts as usize]) } else { None };
        let api = if col_runtime >= 0 {
            present_runtime_api(&fields[col_runtime as usize])
        } else { None };
        rows.push(ParsedRow { ms, ts, api });
    }
    rows
}

fn finish_rows(rows: Vec<ParsedRow>, basis: CadenceBasis) -> Option<PresentFpsResult> {
    if rows.is_empty() { return None; }
    let timestamps: Vec<f64> = rows.iter().filter_map(|row| row.ts).collect();
    let newest_ts = if timestamps.is_empty() {
        None
    } else {
        Some(timestamps.into_iter().fold(f64::NEG_INFINITY, f64::max))
    };
    let mut windowed = rows.clone();
    if let Some(newest) = newest_ts {
        windowed = rows.iter()
            .filter(|row| row.ts.is_none_or(|value| value >= newest - WINDOW_MS))
            .cloned()
            .collect();
        if windowed.is_empty() { windowed = rows.clone(); }
    }
    let mean_ms = windowed.iter().map(|row| row.ms).sum::<f64>() / windowed.len() as f64;
    let last_sample_ms = rows.last()?.ms;
    let api = rows.iter().rev().find_map(|row| row.api.clone());
    Some(PresentFpsResult {
        fps: 1000.0 / mean_ms,
        last_sample_ms,
        newest_ts,
        basis,
        api,
    })
}

/// Map a PresentMon CSV stream to the target pid's FPS. The header is matched
/// by name (never position). `MsBetweenDisplayChange` is preferred when the
/// header carries it and yields usable rows; `MsBetweenPresents` is the
/// fallback. Unknown/missing columns, an empty stream, a malformed header or a
/// pid with no usable rows return `None`.
pub fn present_fps_of_csv(csv_text: &str, process_id: u32) -> Option<PresentFpsResult> {
    let lines: Vec<&str> = csv_text
        .split('\n')
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect();
    if lines.len() < 2 { return None; }
    let header = split_csv_line(lines[0]);
    let find = |name: &str| header.iter().position(|column| column == name).map(|index| index as i32);
    let col_pid = find(COL_PROCESS_ID)?;
    let col_ms_presents = find(COL_MS_BETWEEN_PRESENTS);
    let col_ms_display = find(COL_MS_BETWEEN_DISPLAY_CHANGE);
    let col_runtime = find(COL_PRESENT_RUNTIME).unwrap_or(-1);
    let col_ts = header.iter().position(|column| COL_TIMESTAMPS.contains(&column.trim())).map(|index| index as i32).unwrap_or(-1);
    let pid = process_id.to_string();

    if let Some(col_display) = col_ms_display {
        let rows = collect_rows(&lines, &pid, col_pid, col_display, col_ts, col_runtime);
        if let Some(result) = finish_rows(rows, CadenceBasis::Display) { return Some(result); }
    }
    let col_presents = col_ms_presents?;
    finish_rows(collect_rows(&lines, &pid, col_pid, col_presents, col_ts, col_runtime), CadenceBasis::Present)
}

// ---------------------------------------------------------------------------
// FPS percentile math (port of src/main/fps-percentiles.js)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RingEntry {
    pub t_ms: f64,
    pub ft_ms: f64,
    pub frames: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PercentileStats {
    pub avg_fps: Option<f64>,
    pub low1_pct: f64,
    pub low01_pct: Option<f64>,
    pub p99: f64,
}

pub fn push_ring(ring: &mut Vec<RingEntry>, entry: RingEntry) {
    ring.push(entry);
    if ring.len() > RING_MAX {
        let excess = ring.len() - RING_MAX;
        ring.drain(0..excess);
    }
}

/// Window-average / 1% Low / 0.1% Low / 99% FPS over the recency window.
/// `avg_fps` uses the harmonic mean over the `avg_window_ms` sub-window; the
/// percentile tails use the full window. Fewer than 60 frames returns `None`;
/// 0.1% Low additionally needs 300 frames.
pub fn percentile_stats(ring: &[RingEntry], now_ms: f64, window_ms: f64, avg_window_ms: f64) -> Option<PercentileStats> {
    let fresh: Vec<&RingEntry> = ring.iter().filter(|entry| !(entry.t_ms < now_ms - window_ms)).collect();
    let total_frames: f64 = fresh.iter().map(|entry| entry.frames as f64).sum();
    if total_frames < MIN_FRAMES_FOR_PERCENTILES { return None; }

    let mut avg_frames = 0.0f64;
    let mut avg_weighted = 0.0f64;
    for entry in &fresh {
        if entry.t_ms < now_ms - avg_window_ms { continue; }
        avg_frames += entry.frames as f64;
        avg_weighted += entry.ft_ms * entry.frames as f64;
    }
    let avg_fps = (avg_weighted > 0.0).then(|| (1000.0 * avg_frames / avg_weighted).round());

    let mut frame_times: Vec<f64> = Vec::new();
    for entry in &fresh {
        let copies = entry.frames.max(1).min(MAX_FRAMES_PER_ENTRY) as usize;
        for _ in 0..copies { frame_times.push(entry.ft_ms); }
    }
    frame_times.sort_by(|left, right| left.total_cmp(right));
    let count = frame_times.len();
    if count == 0 { return None; }
    let boundary = ((0.99 * count as f64).ceil() as usize).max(1);
    let p99 = (1000.0 / frame_times[boundary - 1]).round();
    let tail_sum: f64 = frame_times[boundary - 1..].iter().sum();
    let low1_pct = (1000.0 / (tail_sum / (count - boundary + 1) as f64)).round();
    let low01_pct = if total_frames >= MIN_FRAMES_FOR_001_PCT {
        let lower = ((0.999 * count as f64).ceil() as usize).max(1);
        let tail_sum: f64 = frame_times[lower - 1..].iter().sum();
        Some((1000.0 / (tail_sum / (count - lower + 1) as f64)).round())
    } else { None };
    Some(PercentileStats { avg_fps, low1_pct, low01_pct, p99 })
}

// ---------------------------------------------------------------------------
// Sidecar process seam
// ---------------------------------------------------------------------------

pub trait SidecarChild: Send {
    fn stdout(&mut self) -> Option<Box<dyn Read + Send>>;
    fn stderr(&mut self) -> Option<Box<dyn Read + Send>>;
    fn kill(&mut self);
    fn has_exited(&mut self) -> bool;
}

pub trait SidecarSpawner: Send + Sync {
    fn spawn(&self, exe: &Path, args: &[String]) -> Result<Box<dyn SidecarChild>, String>;
}

#[cfg(windows)]
struct JobHandle(windows_sys::Win32::Foundation::HANDLE);

// A kernel job handle is thread-safe to own/close; ProcessChild crosses the
// source mutex while the sidecar is alive.
#[cfg(windows)]
unsafe impl Send for JobHandle {}

#[cfg(windows)]
impl Drop for JobHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0); }
        }
    }
}

/// A job with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`: when the Arc Power host
/// handle closes (normal exit, crash or force-kill), Windows terminates the
/// PresentMon child so no orphan can survive the host.
#[cfg(windows)]
fn create_kill_on_close_job() -> Option<JobHandle> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if job.is_null() { return None; }
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let set = unsafe {
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION as *const std::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if set == 0 {
        unsafe { CloseHandle(job); }
        return None;
    }
    Some(JobHandle(job))
}

#[cfg(windows)]
fn assign_kill_on_close_job(child: &std::process::Child) -> Option<JobHandle> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
    let job = create_kill_on_close_job()?;
    let assigned = unsafe {
        AssignProcessToJobObject(job.0, child.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE)
    };
    if assigned == 0 { return None; }
    Some(job)
}

struct ProcessChild {
    child: std::process::Child,
    #[cfg(windows)]
    _job: Option<JobHandle>,
}

impl SidecarChild for ProcessChild {
    fn stdout(&mut self) -> Option<Box<dyn Read + Send>> {
        self.child.stdout.take().map(|stream| Box::new(stream) as Box<dyn Read + Send>)
    }
    fn stderr(&mut self) -> Option<Box<dyn Read + Send>> {
        self.child.stderr.take().map(|stream| Box::new(stream) as Box<dyn Read + Send>)
    }
    fn kill(&mut self) { let _ = self.child.kill(); }
    fn has_exited(&mut self) -> bool { matches!(self.child.try_wait(), Ok(Some(_))) }
}

pub struct ProcessSpawner;

impl SidecarSpawner for ProcessSpawner {
    fn spawn(&self, exe: &Path, args: &[String]) -> Result<Box<dyn SidecarChild>, String> {
        let mut command = Command::new(exe);
        command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let child = command.spawn().map_err(|error| error.to_string())?;
        #[cfg(windows)]
        let job = assign_kill_on_close_job(&child);
        Ok(Box::new(ProcessChild {
            child,
            #[cfg(windows)]
            _job: job,
        }))
    }
}

// ---------------------------------------------------------------------------
// PresentMon source state + lanes
// ---------------------------------------------------------------------------

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[derive(Clone, Debug)]
struct LastGood {
    pid: u32,
    fps: f64,
    frame_time_ms: Option<f64>,
    api: Option<String>,
    at: u64,
    newest_ts: Option<f64>,
}

#[derive(Default)]
struct SourceState {
    header: Option<String>,
    lines: VecDeque<String>,
    pending: String,
    last_good: Option<LastGood>,
    last_good_buffer_identity: Option<String>,
    ring: Vec<RingEntry>,
    child: Option<Box<dyn SidecarChild>>,
    child_pid: Option<u32>,
    session_active: bool,
    generation: u64,
    last_start_at: Option<u64>,
    ever_saw_header: bool,
    last_degrade_log: u64,
}

impl SourceState {
    fn ingest_chunk(&mut self, chunk: &str) {
        self.pending.push_str(chunk);
        while let Some(index) = self.pending.find('\n') {
            let line: String = self.pending.drain(..=index).collect();
            self.ingest_line(&line);
        }
    }

    fn ingest_line(&mut self, raw: &str) {
        let line = raw.trim();
        if line.is_empty() { return; }
        if self.header.is_none() {
            self.header = Some(line.to_owned());
            self.ever_saw_header = true;
            return;
        }
        self.lines.push_back(line.to_owned());
        if self.lines.len() > MAX_BUFFERED_LINES {
            self.lines.pop_front();
        }
    }

    fn buffered_csv(&self) -> Option<String> {
        let header = self.header.as_ref()?;
        let mut csv = String::from(header.as_str());
        for line in &self.lines {
            csv.push('\n');
            csv.push_str(line);
        }
        Some(csv)
    }

    fn buffer_identity(&self) -> String {
        match self.lines.back() {
            Some(last) => format!("{}:{last}", self.lines.len()),
            None => String::new(),
        }
    }

    fn log_degrade(&mut self, text: &str, now: u64) {
        if now.saturating_sub(self.last_degrade_log) > LOG_THROTTLE_MS {
            self.last_degrade_log = now;
            eprintln!("[fps-presentmon] {text}");
        }
    }

    fn tick(&mut self, now: u64) {
        if self.child.is_none() || self.child_pid.is_none() { return; }
        let Some(csv) = self.buffered_csv() else { return; };
        let pid = self.child_pid.expect("child pid checked above");
        let Some(result) = present_fps_of_csv(&csv, pid) else { return; };
        if let Some(last) = self.last_good.as_ref() {
            let has_timestamp = result.newest_ts.is_some() && last.newest_ts.is_some();
            let dry = if has_timestamp {
                result.newest_ts == last.newest_ts
            } else {
                self.last_good_buffer_identity.as_deref() == Some(self.buffer_identity().as_str())
            };
            if dry { return; }
        }
        let raw_frames = (CADENCE_MS / result.last_sample_ms).round();
        let frames = if raw_frames.is_finite() && raw_frames >= 1.0 { raw_frames as u64 } else { 1 };
        // PresentMon's displayed interval mean is the window interval that
        // produced `fps`; expose it as frameTimeMs so the monitor log and
        // consumers get the real display cadence instead of null.
        let mean_ms = 1000.0 / result.fps;
        let frame_time_ms = (mean_ms.is_finite() && mean_ms > 0.0)
            .then(|| (mean_ms * 1000.0).round() / 1000.0);
        self.last_good = Some(LastGood {
            pid, fps: result.fps, frame_time_ms, api: result.api, at: now, newest_ts: result.newest_ts,
        });
        self.last_good_buffer_identity = Some(self.buffer_identity());
        push_ring(&mut self.ring, RingEntry { t_ms: now as f64, ft_ms: result.last_sample_ms, frames });
    }

    /// Returns true when this reap observed a child exit and the ArcPower ETW
    /// session must be stopped by the caller.
    fn reap(&mut self) -> bool {
        let exited = self.child.as_mut().is_some_and(|child| child.has_exited());
        if !exited { return false; }
        if let Some(mut child) = self.child.take() { child.kill(); }
        self.child_pid = None;
        let stop = self.session_active;
        self.session_active = false;
        stop
    }

    fn sample(&self, now: u64) -> Option<Value> {
        let last = self.last_good.as_ref()?;
        if now.saturating_sub(last.at) > STALE_AFTER_MS { return None; }
        let stats = percentile_stats(&self.ring, now as f64, PERCENTILE_WINDOW_MS, AVG_WINDOW_MS);
        Some(presentmon_sample(last, stats))
    }

    /// Returns true when there was an active capture session that must be
    /// stopped by the caller after releasing the state lock.
    fn stop(&mut self) -> bool {
        self.generation = self.generation.wrapping_add(1);
        if let Some(mut child) = self.child.take() { child.kill(); }
        self.child_pid = None;
        let stop = self.session_active;
        self.session_active = false;
        self.header = None;
        self.lines.clear();
        self.pending.clear();
        self.last_good = None;
        self.last_good_buffer_identity = None;
        self.ring.clear();
        stop
    }
}

fn presentmon_sample(last: &LastGood, stats: Option<PercentileStats>) -> Value {
    json!({
        "pid": last.pid,
        "fps": (last.fps * 10.0).round() / 10.0,
        "frameTimeMs": last.frame_time_ms,
        "api": last.api,
        "avgFps": stats.as_ref().and_then(|stats| stats.avg_fps),
        "low1Pct": stats.as_ref().map(|stats| stats.low1_pct),
        "low01Pct": stats.as_ref().and_then(|stats| stats.low01_pct),
        "p99": stats.as_ref().map(|stats| stats.p99),
    })
}

/// Stops only Arc Power's own PresentMon ETW session (`ArcPower`). A fake
/// implementation is injected in unit tests so no real session is touched.
pub trait EtwSessionControl: Send + Sync {
    fn stop_arcpower_session(&self) -> bool;
}

struct NoopEtwSessions;
impl EtwSessionControl for NoopEtwSessions {
    fn stop_arcpower_session(&self) -> bool { false }
}

pub const PRESENTMON_SESSION_NAME: &str = "ArcPower";

pub struct SystemEtwSessions;
impl EtwSessionControl for SystemEtwSessions {
    fn stop_arcpower_session(&self) -> bool { stop_etw_session(PRESENTMON_SESSION_NAME) }
}

#[cfg(windows)]
fn stop_etw_session(name: &str) -> bool {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Diagnostics::Etw::{
        ControlTraceW, CONTROLTRACE_HANDLE, EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_PROPERTIES,
    };
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let name_offset = std::mem::size_of::<EVENT_TRACE_PROPERTIES>() as u32;
    let total = name_offset as usize + wide.len() * 2;
    // Vec<u64> guarantees the pointer alignment EVENT_TRACE_PROPERTIES needs.
    let mut storage = vec![0u64; (total + 7) / 8];
    let base = storage.as_mut_ptr() as *mut u8;
    unsafe {
        let properties = base as *mut EVENT_TRACE_PROPERTIES;
        (*properties).Wnode.BufferSize = total as u32;
        (*properties).LoggerNameOffset = name_offset;
        std::ptr::copy_nonoverlapping(
            wide.as_ptr(),
            base.add(name_offset as usize) as *mut u16,
            wide.len(),
        );
        let status = ControlTraceW(
            CONTROLTRACE_HANDLE { Value: 0 },
            wide.as_ptr(),
            properties,
            EVENT_TRACE_CONTROL_STOP,
        );
        status == ERROR_SUCCESS
    }
}

#[cfg(not(windows))]
fn stop_etw_session(_name: &str) -> bool { false }

/// One PresentMon64 process observed for stale-orphan cleanup.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PresentMonProcessRecord {
    pid: u32,
    parent_pid: u32,
    exe_path: String,
    command_line: Option<String>,
}

fn command_line_tokens(command_line: &str) -> Vec<String> {
    command_line.split_whitespace()
        .map(|token| token.trim_matches('"').to_owned())
        .collect()
}

fn command_option<'a>(tokens: &'a [String], name: &str) -> Option<&'a str> {
    let prefix = format!("{name}=");
    for (index, token) in tokens.iter().enumerate() {
        if token.eq_ignore_ascii_case(name) {
            if let Some(value) = tokens.get(index + 1) { return Some(value.as_str()); }
        } else if token.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(&prefix)) {
            return token.get(prefix.len()..);
        }
    }
    None
}

fn command_line_uses_arcpower_session(command_line: &str) -> bool {
    let tokens = command_line_tokens(command_line);
    command_option(&tokens, "--session_name")
        .is_some_and(|value| value.eq_ignore_ascii_case(PRESENTMON_SESSION_NAME))
}

fn command_line_has_process_id(command_line: &str) -> bool {
    let tokens = command_line_tokens(command_line);
    command_option(&tokens, "--process_id").is_some_and(|value| value.parse::<u32>().is_ok())
}

/// True only for Arc Power's bundled PresentMon layout (packaged
/// `resources/presentmon/PresentMon64.exe` or the dev-tree copy).
fn is_our_presentmon_path(exe_path: &str) -> bool {
    exe_path.replace('/', "\\").to_ascii_lowercase()
        .ends_with("\\resources\\presentmon\\presentmon64.exe")
}

fn process_is_presentmon_exe(exe_path: &str) -> bool {
    exe_path.replace('/', "\\").rsplit('\\').next()
        .is_some_and(|name| name.eq_ignore_ascii_case(PRESENTMON_FILENAME))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CleanupPlan {
    kill_pids: Vec<u32>,
    stop_session: bool,
}

/// Decide what stale ArcPower state is safe to remove at startup:
/// - kill a PresentMon64 process only when its exe path is our bundled
///   layout, its command line targets `--process_id` and `--session_name
///   ArcPower`, its parent PID is dead (orphan) and it is still alive;
/// - stop the `ArcPower` ETW session only when no live PresentMon process
///   owns that session after those orphan kills. Unrelated PresentMon
///   processes (other sessions/exe paths) are never touched.
fn plan_stale_cleanup(
    processes: &[PresentMonProcessRecord],
    current_pid: u32,
    mut alive: impl FnMut(u32) -> bool,
) -> CleanupPlan {
    let mut kill_pids = Vec::new();
    let mut live_session_owner = false;
    for process in processes {
        if process.pid == 0 || process.pid == current_pid { continue; }
        if !process_is_presentmon_exe(&process.exe_path) { continue; }
        let Some(command_line) = process.command_line.as_deref() else {
            // Identity/session cannot be verified: never kill, and stay
            // conservative about stopping a session it might own.
            live_session_owner = true;
            continue;
        };
        if !command_line_uses_arcpower_session(command_line) { continue; }
        if !alive(process.pid) { continue; }
        let parent_alive = process.parent_pid != 0 && alive(process.parent_pid);
        let ours = is_our_presentmon_path(&process.exe_path)
            && command_line_has_process_id(command_line);
        if ours && process.parent_pid != 0 && !parent_alive {
            kill_pids.push(process.pid);
        } else {
            live_session_owner = true;
        }
    }
    CleanupPlan { kill_pids, stop_session: !live_session_owner }
}

fn apply_stale_cleanup(
    processes: &[PresentMonProcessRecord],
    current_pid: u32,
    alive: impl FnMut(u32) -> bool,
    mut kill: impl FnMut(u32) -> bool,
    sessions: &dyn EtwSessionControl,
) -> CleanupPlan {
    let plan = plan_stale_cleanup(processes, current_pid, alive);
    for pid in &plan.kill_pids { let _ = kill(*pid); }
    if plan.stop_session { let _ = sessions.stop_arcpower_session(); }
    plan
}

#[cfg(windows)]
#[repr(C)]
struct ProcessUnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *mut u16,
}

#[cfg(windows)]
#[link(name = "ntdll")]
extern "system" {
    fn NtQueryInformationProcess(
        process_handle: windows_sys::Win32::Foundation::HANDLE,
        process_information_class: u32,
        process_information: *mut std::ffi::c_void,
        process_information_length: u32,
        return_length: *mut u32,
    ) -> i32;
}

#[cfg(windows)]
fn query_process_command_line(process: windows_sys::Win32::Foundation::HANDLE) -> Option<String> {
    const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
    let mut required = 0u32;
    unsafe {
        NtQueryInformationProcess(
            process,
            PROCESS_COMMAND_LINE_INFORMATION,
            std::ptr::null_mut(),
            0,
            &mut required,
        );
    }
    if required == 0 { return None; }
    let mut buffer = vec![0u8; required as usize + 16];
    let mut returned = 0u32;
    let status = unsafe {
        NtQueryInformationProcess(
            process,
            PROCESS_COMMAND_LINE_INFORMATION,
            buffer.as_mut_ptr() as *mut std::ffi::c_void,
            buffer.len() as u32,
            &mut returned,
        )
    };
    if status < 0 { return None; }
    let string = unsafe { std::ptr::read_unaligned(buffer.as_ptr() as *const ProcessUnicodeString) };
    if string.length == 0 || string.buffer.is_null() { return None; }
    let base = buffer.as_ptr() as usize;
    let pointer = string.buffer as usize;
    let length_bytes = string.length as usize;
    if pointer < base || pointer.checked_add(length_bytes)? > base + buffer.len() { return None; }
    let units = unsafe { std::slice::from_raw_parts(string.buffer, length_bytes / 2) };
    Some(String::from_utf16_lossy(units))
}

#[cfg(windows)]
fn inspect_presentmon_process(pid: u32, parent_pid: u32) -> Option<PresentMonProcessRecord> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() { return None; }
    let mut buffer = vec![0u16; 32768];
    let mut length = buffer.len() as u32;
    let queried = unsafe { QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut length) };
    let command_line = query_process_command_line(handle);
    unsafe { CloseHandle(handle); }
    if queried == 0 { return None; }
    let exe_path = String::from_utf16_lossy(&buffer[..length as usize]);
    if !process_is_presentmon_exe(&exe_path) { return None; }
    Some(PresentMonProcessRecord { pid, parent_pid, exe_path, command_line })
}

#[cfg(windows)]
fn system_presentmon_processes() -> Vec<PresentMonProcessRecord> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    let mut records = Vec::new();
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE { return records; }
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut ok = unsafe { Process32FirstW(snapshot, &mut entry) };
    while ok != 0 {
        let name_length = entry.szExeFile.iter().position(|&unit| unit == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..name_length]);
        if name.eq_ignore_ascii_case(PRESENTMON_FILENAME) {
            if let Some(record) = inspect_presentmon_process(entry.th32ProcessID, entry.th32ParentProcessID) {
                records.push(record);
            }
        }
        ok = unsafe { Process32NextW(snapshot, &mut entry) };
    }
    unsafe { CloseHandle(snapshot); }
    records
}

#[cfg(not(windows))]
fn system_presentmon_processes() -> Vec<PresentMonProcessRecord> { Vec::new() }

#[cfg(windows)]
fn terminate_process(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
    if handle.is_null() { return false; }
    let terminated = unsafe { TerminateProcess(handle, 1) } != 0;
    unsafe { CloseHandle(handle); }
    terminated
}

#[cfg(not(windows))]
fn terminate_process(_pid: u32) -> bool { false }

fn cleanup_stale_arcpower(sessions: &dyn EtwSessionControl) {
    let processes = system_presentmon_processes();
    let _ = apply_stale_cleanup(
        &processes,
        std::process::id(),
        system_is_pid_alive,
        terminate_process,
        sessions,
    );
}

struct SourceInner {
    state: Mutex<SourceState>,
    exe_path: Option<PathBuf>,
    spawner: Arc<dyn SidecarSpawner>,
    sessions: Arc<dyn EtwSessionControl>,
}

impl Drop for SourceInner {
    fn drop(&mut self) {
        let state = match self.state.get_mut() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(mut child) = state.child.take() { child.kill(); }
        let stop = state.session_active;
        state.session_active = false;
        if stop { self.sessions.stop_arcpower_session(); }
    }
}

fn lock_state(inner: &SourceInner) -> MutexGuard<'_, SourceState> {
    inner.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn spawn_reader(inner: Weak<SourceInner>, generation: u64, mut stream: Box<dyn Read + Send>, stdout: bool) {
    let _ = std::thread::Builder::new().name("fps-presentmon-reader".into()).spawn(move || {
        let mut buffer = [0u8; 4096];
        loop {
            let read = match stream.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(count) => count,
            };
            let Some(inner) = inner.upgrade() else { break; };
            let mut state = lock_state(&inner);
            if state.generation != generation { break; }
            let text = String::from_utf8_lossy(&buffer[..read]);
            if stdout {
                state.ingest_chunk(&text);
            } else {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    state.log_degrade(&format!("sidecar stderr: {trimmed}"), now_ms());
                }
            }
        }
        if stdout {
            if let Some(inner) = inner.upgrade() {
                let stop = {
                    let mut state = lock_state(&inner);
                    if state.generation == generation {
                        if let Some(mut child) = state.child.take() { child.kill(); }
                        state.child_pid = None;
                        let stop = state.session_active;
                        state.session_active = false;
                        stop
                    } else { false }
                };
                if stop { inner.sessions.stop_arcpower_session(); }
            }
        }
    });
}

#[derive(Clone)]
pub struct PresentMonSource {
    inner: Arc<SourceInner>,
}

impl PresentMonSource {
    pub fn system() -> Self {
        let sessions: Arc<dyn EtwSessionControl> = Arc::new(SystemEtwSessions);
        // Relaunch recovery: stop a stale ArcPower session / dead-parent
        // sidecar left by a crashed or force-killed host before spawning.
        cleanup_stale_arcpower(sessions.as_ref());
        Self::with_session(Arc::new(ProcessSpawner), presentmon_exe_path(), sessions)
    }

    pub fn with_spawner(spawner: Arc<dyn SidecarSpawner>, exe_path: Option<PathBuf>) -> Self {
        Self::with_session(spawner, exe_path, Arc::new(NoopEtwSessions))
    }

    pub(crate) fn with_session(
        spawner: Arc<dyn SidecarSpawner>,
        exe_path: Option<PathBuf>,
        sessions: Arc<dyn EtwSessionControl>,
    ) -> Self {
        Self {
            inner: Arc::new(SourceInner {
                state: Mutex::new(SourceState::default()),
                exe_path,
                spawner,
                sessions,
            }),
        }
    }

    pub fn exe_path(&self) -> Option<&Path> { self.inner.exe_path.as_deref() }

    /// Spawn the sidecar for one target pid. A no-op on an invalid pid or an
    /// absent executable; a spawn failure degrades to inactive.
    pub fn start(&self, pid: u32, now: u64) {
        if pid == 0 { return; }
        self.stop();
        let Some(exe) = self.inner.exe_path.clone() else {
            let mut state = lock_state(&self.inner);
            state.log_degrade(&format!("sidecar unavailable ({PRESENTMON_FILENAME} not found)"), now);
            return;
        };
        let args = presentmon_args(pid);
        let generation = {
            let mut state = lock_state(&self.inner);
            state.last_start_at = Some(now);
            state.generation = state.generation.wrapping_add(1);
            state.generation
        };
        let spawned = self.inner.spawner.spawn(&exe, &args);
        let mut state = lock_state(&self.inner);
        if state.generation != generation {
            if let Ok(mut child) = spawned { child.kill(); }
            return;
        }
        match spawned {
            Ok(mut child) => {
                let stdout = child.stdout();
                let stderr = child.stderr();
                state.child = Some(child);
                state.child_pid = Some(pid);
                state.session_active = true;
                state.header = None;
                state.lines.clear();
                state.pending.clear();
                drop(state);
                if let Some(stream) = stdout { spawn_reader(Arc::downgrade(&self.inner), generation, stream, true); }
                if let Some(stream) = stderr { spawn_reader(Arc::downgrade(&self.inner), generation, stream, false); }
                let mut state = lock_state(&self.inner);
                state.log_degrade(&format!("started for pid {pid}"), now);
            }
            Err(error) => {
                state.child = None;
                state.child_pid = None;
                state.log_degrade(&format!("spawn failed: {error}"), now);
            }
        }
    }

    /// Kill the sidecar, stop Arc Power's ETW session when it was active, and
    /// clear the per-target buffers and readings.
    pub fn stop(&self) {
        let stop_session = {
            let mut state = lock_state(&self.inner);
            state.stop()
        };
        if stop_session { self.inner.sessions.stop_arcpower_session(); }
    }

    pub fn ingest_chunk(&self, chunk: &str) {
        let mut state = lock_state(&self.inner);
        state.ingest_chunk(chunk);
    }

    pub fn tick(&self, now: u64) {
        let stop_session = {
            let mut state = lock_state(&self.inner);
            state.reap()
        };
        if stop_session { self.inner.sessions.stop_arcpower_session(); }
        let mut state = lock_state(&self.inner);
        state.tick(now);
    }

    pub fn reap(&self) {
        let stop_session = {
            let mut state = lock_state(&self.inner);
            state.reap()
        };
        if stop_session { self.inner.sessions.stop_arcpower_session(); }
    }

    pub fn sample(&self, now: u64) -> Option<Value> {
        let state = lock_state(&self.inner);
        state.sample(now)
    }

    pub fn active(&self) -> bool {
        lock_state(&self.inner).child.is_some()
    }

    pub fn restart_eligible(&self, now: u64) -> bool {
        let state = lock_state(&self.inner);
        state.ever_saw_header || state.last_start_at.is_none_or(|last| now.saturating_sub(last) >= RESTART_BACKOFF_MS)
    }
}

// ---------------------------------------------------------------------------
// Foreground pid + target lane
// ---------------------------------------------------------------------------

pub trait ForegroundPidSource: Send + Sync {
    fn foreground_pid(&self) -> Option<u32>;
    fn is_pid_alive(&self, pid: u32) -> bool;
}

#[cfg(windows)]
fn system_foreground_pid() -> Option<u32> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let window = unsafe { GetForegroundWindow() };
    if window.is_null() { return None; }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(window, &mut pid); }
    (pid != 0).then_some(pid)
}

#[cfg(not(windows))]
fn system_foreground_pid() -> Option<u32> { None }

#[cfg(windows)]
fn system_is_pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
    if pid == 0 { return false; }
    let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if process.is_null() { return false; }
    let result = unsafe { WaitForSingleObject(process, 0) };
    unsafe { CloseHandle(process); }
    result == WAIT_TIMEOUT
}

#[cfg(not(windows))]
fn system_is_pid_alive(_pid: u32) -> bool { false }

pub struct SystemForeground;

impl ForegroundPidSource for SystemForeground {
    fn foreground_pid(&self) -> Option<u32> { system_foreground_pid() }
    fn is_pid_alive(&self, pid: u32) -> bool { system_is_pid_alive(pid) }
}

struct LaneState {
    target_pid: Option<u32>,
    source: PresentMonSource,
}

fn lock_lane(state: &Mutex<LaneState>) -> MutexGuard<'_, LaneState> {
    state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub struct PresentMonLane {
    state: Arc<Mutex<LaneState>>,
    foreground: Arc<dyn ForegroundPidSource>,
    own_pid: u32,
    spawn_worker: bool,
    worker_started: AtomicBool,
}

fn spawn_cadence_worker(weak: Weak<Mutex<LaneState>>) {
    let _ = std::thread::Builder::new().name("fps-presentmon-cadence".into()).spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_millis(CADENCE_MS as u64));
        let Some(state) = weak.upgrade() else { break; };
        let now = now_ms();
        let lane = lock_lane(&state);
        lane.source.reap();
        lane.source.tick(now);
    });
}

impl PresentMonLane {
    pub fn system() -> Self {
        Self::with_deps(PresentMonSource::system(), Arc::new(SystemForeground), std::process::id(), true)
    }

    pub(crate) fn with_deps(
        source: PresentMonSource,
        foreground: Arc<dyn ForegroundPidSource>,
        own_pid: u32,
        spawn_worker: bool,
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(LaneState { target_pid: None, source })),
            foreground,
            own_pid,
            spawn_worker,
            worker_started: AtomicBool::new(false),
        }
    }

    /// Retarget to the foreground process when appropriate, then return the
    /// lane's fresh sample. Rules:
    /// - no foreground pid / own process -> keep the last target;
    /// - a new pid -> stop the old sidecar and start the new one;
    /// - the same pid with a dead sidecar -> restart only when the target is
    ///   alive and the 15 s no-header backoff allows it;
    /// - the same pid that has exited -> kill any child and stay idle until a
    ///   new pid arrives.
    pub fn poll_fps(&self) -> Option<Value> {
        let now = now_ms();
        let foreground = self.foreground.foreground_pid();
        let mut lane = lock_lane(&self.state);
        if let Some(pid) = foreground {
            if pid != 0 && pid != self.own_pid {
                if lane.target_pid == Some(pid) {
                    if !self.foreground.is_pid_alive(pid) {
                        if lane.source.active() { lane.source.stop(); }
                        return None;
                    }
                    lane.source.reap();
                    if !lane.source.active() && lane.source.restart_eligible(now) {
                        lane.source.start(pid, now);
                    }
                } else {
                    lane.target_pid = Some(pid);
                    lane.source.stop();
                    lane.source.start(pid, now);
                }
            } else if let Some(target) = lane.target_pid {
                // Focus moved to Arc Power itself: keep a live game's capture
                // running (it may still present behind our window), but kill
                // the sidecar once that game has exited.
                if !self.foreground.is_pid_alive(target) {
                    if lane.source.active() { lane.source.stop(); }
                } else {
                    lane.source.reap();
                }
            } else {
                lane.source.reap();
            }
        } else {
            lane.source.reap();
        }
        let sample = lane.source.sample(now);
        drop(lane);
        if self.spawn_worker && !self.worker_started.swap(true, Ordering::SeqCst) {
            spawn_cadence_worker(Arc::downgrade(&self.state));
        }
        sample
    }

    pub fn shutdown(&self) {
        let lane = lock_lane(&self.state);
        lane.source.stop();
    }

    pub fn active(&self) -> bool {
        lock_lane(&self.state).source.active()
    }
}

impl Drop for PresentMonLane {
    fn drop(&mut self) {
        let mut lane = lock_lane(&self.state);
        lane.source.stop();
        lane.target_pid = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::atomic::AtomicUsize;

    const HEADER: &str = "Application,ProcessID,SwapChainAddress,PresentRuntime,SyncInterval,PresentFlags,AllowsTearing,PresentMode,FrameType,CPUStartQPCTime,MsCPUBusy,MsBetweenPresents,MsBetweenDisplayChange";
    const REAL_HEADER: &str = "Application,ProcessID,SwapChainAddress,PresentRuntime,SyncInterval,PresentFlags,AllowsTearing,PresentMode,FrameType,TimeInSeconds,MsBetweenSimulationStart,MsBetweenPresents,MsBetweenDisplayChange,MsInPresentAPI,MsRenderPresentLatency,MsUntilDisplayed,CPUStartQPCTimeInMs,MsBetweenAppStart,MsCPUBusy,MsCPUWait,MsGPULatency,MsGPUTime,MsGPUBusy,MsGPUWait,MsAnimationError,AnimationTime,MsFlipDelay,MsAllInputToPhotonLatency,MsClickToPhotonLatency";

    fn v2_row(pid: u32, runtime: &str, qpc_ms: f64, display_ms: f64) -> String {
        format!("SandFall-Win64-Shipping.exe,{pid},0x2821694E3C0,{runtime},0,512,0,Composed: Flip,Application,25.9,NA,10.0,{display_ms},0.1,8.0,18.0,{qpc_ms},10.0,9.0,0.1,8.0,10.0,10.0,0.0,NA,16.0,NA,NA,NA")
    }

    #[test]
    fn presentmon_args_pin_the_process_and_session_contract() {
        assert_eq!(presentmon_args(42), vec![
            "--process_id", "42", "--output_stdout", "--qpc_time_ms", "--no_console_stats",
            "--exclude_dropped", "--terminate_on_proc_exit", "--session_name", "ArcPower",
            "--stop_existing_session",
        ]);
    }

    #[test]
    fn checked_in_sidecar_resolves_and_has_its_license() {
        let path = presentmon_exe_path().expect("vendored PresentMon64.exe must resolve in the source tree");
        assert_eq!(path.file_name().and_then(|name| name.to_str()), Some(PRESENTMON_FILENAME));
        assert!(std::fs::metadata(&path).is_ok_and(|meta| meta.len() > 100_000));
        assert!(path.parent().is_some_and(|parent| parent.join("LICENSE").is_file()));
    }

    #[test]
    fn parser_prefers_display_cadence_and_uses_the_500ms_window() {
        let csv = format!(
            "{HEADER}\nGame.exe,42,0x1,0,1,0,0,0,0,100,0,4.0,16.6667\nGame.exe,42,0x1,0,1,0,0,0,0,1400,0,20.0,16.6667\nGame.exe,99,0x1,0,1,0,0,0,0,1400,0,5.0,5.0\n"
        );
        let result = present_fps_of_csv(&csv, 42).unwrap();
        assert_eq!(result.basis, CadenceBasis::Display);
        assert!((result.fps - 60.0).abs() < 0.01, "fps={}", result.fps);
        assert_eq!(result.last_sample_ms, 16.6667);
        assert_eq!(result.newest_ts, Some(1400.0));
    }

    #[test]
    fn parser_is_header_name_based_and_tolerates_column_reordering() {
        let reordered = format!(
            "MsBetweenDisplayChange,CPUStartQPCTime,Application,ProcessID,MsBetweenPresents\n16.6667,1000,Game.exe,42,12.0\n16.6667,1400,Game.exe,42,12.0\n"
        );
        let result = present_fps_of_csv(&reordered, 42).unwrap();
        assert_eq!(result.basis, CadenceBasis::Display);
        assert!((result.fps - 60.0).abs() < 0.01);
        assert_eq!(result.newest_ts, Some(1400.0));
    }

    #[test]
    fn parser_falls_back_to_presents_when_display_rows_are_absent_or_na() {
        let csv = format!(
            "Application,ProcessID,CPUStartQPCTime,MsBetweenPresents,MsBetweenDisplayChange\nGame.exe,42,1000,20.0,NA\nGame.exe,42,1400,20.0,NA\n"
        );
        let result = present_fps_of_csv(&csv, 42).unwrap();
        assert_eq!(result.basis, CadenceBasis::Present);
        assert!((result.fps - 50.0).abs() < 0.01);
        assert_eq!(result.last_sample_ms, 20.0);
    }

    #[test]
    fn parser_rejects_invalid_dropped_and_mismatched_streams() {
        assert!(present_fps_of_csv("", 42).is_none());
        assert!(present_fps_of_csv("Application,ProcessID\n", 42).is_none());
        assert!(present_fps_of_csv("Bogus,Header\nGame.exe,42,1\n", 42).is_none());
        let other_pid = format!("{HEADER}\nGame.exe,99,0x1,0,1,0,0,0,0,1000,0,12.0,10.0\n");
        assert!(present_fps_of_csv(&other_pid, 42).is_none());
        let na_rows = format!("{HEADER}\nGame.exe,42,0x1,0,1,0,0,0,0,1000,0,NA,NA\nGame.exe,42,0x1,0,1,0,0,0,0,1200,0,0,0\n");
        assert!(present_fps_of_csv(&na_rows, 42).is_none());
        let truncated = format!("{HEADER}\nGame.exe,42,0x1\n");
        assert!(present_fps_of_csv(&truncated, 42).is_none());
    }

    #[test]
    fn parser_reads_the_real_presentmon_2_5_1_header_timestamp_and_runtime() {
        // Exact header + first two rows from the live Expedition 33 capture:
        // --qpc_time_ms names the timestamp column CPUStartQPCTimeInMs.
        let csv = format!(
            "{REAL_HEADER}\nSandFall-Win64-Shipping.exe,17324,0x2821694E3C0,DXGI,0,512,0,Composed: Flip,Application,25.9542,NA,9.76780000000000,11.11250000000000,0.10220000000000,9.09110000000000,18.5963,35961430.6628,9.7789,9.6767,0.1022,8.3953,10.3725,10.3566,0.0159,NA,16.2775,NA,NA,NA\nSandFall-Win64-Shipping.exe,17324,0x2821694E3C0,DXGI,0,512,0,Composed: Flip,Application,37.9076,NA,11.95340000000000,11.14660000000000,0.09070000000000,7.40000000000000,17.7895,35961440.4417,11.9419,11.8512,0.0907,8.9899,10.2613,10.2406,0.0207,-1.3677,26.0564,NA,NA,NA\n"
        );
        let result = present_fps_of_csv(&csv, 17324).unwrap();
        assert_eq!(result.newest_ts, Some(35961440.4417), "CPUStartQPCTimeInMs must feed the QPC newest timestamp");
        assert_eq!(result.basis, CadenceBasis::Display);
        assert_eq!(result.api.as_deref(), Some("dxgi"));
        let expected_fps = 1000.0 / ((11.1125 + 11.1466) / 2.0);
        assert!((result.fps - expected_fps).abs() < 0.01, "fps={}", result.fps);
    }

    #[test]
    fn runtime_column_maps_to_the_coarse_overlay_api_ids() {
        assert_eq!(present_runtime_api("DXGI").as_deref(), Some("dxgi"));
        assert_eq!(present_runtime_api("D3D9").as_deref(), Some("dx9"));
        assert_eq!(present_runtime_api("Vulkan").as_deref(), Some("vulkan"));
        assert_eq!(present_runtime_api("OpenGL").as_deref(), Some("opengl"));
        assert_eq!(present_runtime_api("0"), None);
        assert_eq!(present_runtime_api("NA"), None);
    }

    #[test]
    fn parser_skips_non_positive_and_garbage_interval_rows() {
        let csv = format!(
            "{HEADER}\nGame.exe,42,0x1,0,1,0,0,0,0,1000,0,12.0,0\nGame.exe,42,0x1,0,1,0,0,0,0,1100,0,12.0,abc\nGame.exe,42,0x1,0,1,0,0,0,0,1200,0,12.0,10.0\n"
        );
        let result = present_fps_of_csv(&csv, 42).unwrap();
        assert_eq!(result.basis, CadenceBasis::Display);
        assert!((result.fps - 100.0).abs() < 0.01);
        assert_eq!(result.last_sample_ms, 10.0);
    }

    #[test]
    fn parser_without_timestamps_uses_the_whole_matching_set() {
        let csv = "Application,ProcessID,MsBetweenPresents\nGame.exe,42,10.0\nGame.exe,42,20.0\n";
        let result = present_fps_of_csv(csv, 42).unwrap();
        assert_eq!(result.basis, CadenceBasis::Present);
        assert!((result.fps - (1000.0 / 15.0)).abs() < 0.001);
        assert_eq!(result.last_sample_ms, 20.0);
        assert_eq!(result.newest_ts, None);
    }

    #[test]
    fn percentile_floors_and_tail_math_match_the_oracle() {
        let now = 100_000.0;
        let mut ring = Vec::new();
        for _ in 0..30 {
            push_ring(&mut ring, RingEntry { t_ms: now, ft_ms: 10.0, frames: 1 });
        }
        assert!(percentile_stats(&ring, now, PERCENTILE_WINDOW_MS, AVG_WINDOW_MS).is_none(),
            "fewer than 60 frames must report null");

        let mut ring = Vec::new();
        for _ in 0..60 {
            push_ring(&mut ring, RingEntry { t_ms: now, ft_ms: 10.0, frames: 1 });
        }
        let stats = percentile_stats(&ring, now, PERCENTILE_WINDOW_MS, AVG_WINDOW_MS).unwrap();
        assert_eq!(stats.avg_fps, Some(100.0));
        assert_eq!(stats.p99, 100.0);
        assert_eq!(stats.low1_pct, 100.0);
        assert_eq!(stats.low01_pct, None, "0.1% low needs 300 frames");

        let mut ring = Vec::new();
        for _ in 0..300 {
            push_ring(&mut ring, RingEntry { t_ms: now, ft_ms: 10.0, frames: 1 });
        }
        let stats = percentile_stats(&ring, now, PERCENTILE_WINDOW_MS, AVG_WINDOW_MS).unwrap();
        assert_eq!(stats.low01_pct, Some(100.0));

        // 99 fast frames + 1 slow frame: p99 boundary is the 99th frame,
        // 1% low is the mean of the worst two frames (10 ms and 100 ms).
        let mut ring = Vec::new();
        for _ in 0..99 {
            push_ring(&mut ring, RingEntry { t_ms: now, ft_ms: 10.0, frames: 1 });
        }
        push_ring(&mut ring, RingEntry { t_ms: now, ft_ms: 100.0, frames: 1 });
        let stats = percentile_stats(&ring, now, PERCENTILE_WINDOW_MS, AVG_WINDOW_MS).unwrap();
        assert_eq!(stats.p99, 100.0);
        assert_eq!(stats.low1_pct, 18.0, "1000 / mean(10, 100) rounds to 18");
    }

    #[test]
    fn percentile_window_evicts_old_entries_and_avg_uses_ten_seconds() {
        let now = 100_000.0;
        let mut ring = Vec::new();
        for _ in 0..60 {
            push_ring(&mut ring, RingEntry { t_ms: now - 20_000.0, ft_ms: 100.0, frames: 1 });
        }
        for _ in 0..60 {
            push_ring(&mut ring, RingEntry { t_ms: now - 1_000.0, ft_ms: 10.0, frames: 1 });
        }
        let stats = percentile_stats(&ring, now, PERCENTILE_WINDOW_MS, AVG_WINDOW_MS).unwrap();
        assert_eq!(stats.avg_fps, Some(100.0), "avg uses only the last 10 s");
        assert!(stats.low1_pct < 100.0, "1% low still includes the older slow frames");

        let mut old = vec![RingEntry { t_ms: now - 70_000.0, ft_ms: 10.0, frames: 100 }];
        assert!(percentile_stats(&old, now, PERCENTILE_WINDOW_MS, AVG_WINDOW_MS).is_none());
        push_ring(&mut old, RingEntry { t_ms: now, ft_ms: 10.0, frames: 60 });
        let stats = percentile_stats(&old, now, PERCENTILE_WINDOW_MS, AVG_WINDOW_MS).unwrap();
        assert_eq!(stats.avg_fps, Some(100.0));
        assert_eq!(stats.low01_pct, None, "the old 100-frame entry was evicted");
    }

    #[derive(Default)]
    struct ChildFlags {
        killed: AtomicBool,
        exited: AtomicBool,
    }

    struct FakeChild {
        flags: Arc<ChildFlags>,
        stdout: Option<Vec<u8>>,
    }

    impl SidecarChild for FakeChild {
        fn stdout(&mut self) -> Option<Box<dyn Read + Send>> {
            self.stdout.take().map(|bytes| Box::new(std::io::Cursor::new(bytes)) as Box<dyn Read + Send>)
        }
        fn stderr(&mut self) -> Option<Box<dyn Read + Send>> { None }
        fn kill(&mut self) { self.flags.killed.store(true, Ordering::SeqCst); }
        fn has_exited(&mut self) -> bool { self.flags.exited.load(Ordering::SeqCst) }
    }

    #[derive(Default)]
    struct FakeSpawner {
        spawns: Mutex<Vec<(PathBuf, Vec<String>, Arc<ChildFlags>)>>,
        stdout: Mutex<Option<Vec<u8>>>,
        fail: AtomicBool,
        calls: AtomicUsize,
    }

    impl FakeSpawner {
        fn spawn_count(&self) -> usize { self.spawns.lock().unwrap().len() }
        fn last_child(&self) -> Arc<ChildFlags> {
            self.spawns.lock().unwrap().last().expect("a child was spawned").2.clone()
        }
        fn spawned_args(&self) -> Vec<Vec<String>> {
            self.spawns.lock().unwrap().iter().map(|(_, args, _)| args.clone()).collect()
        }
        fn set_stdout(&self, text: &str) { *self.stdout.lock().unwrap() = Some(text.as_bytes().to_vec()); }
    }

    impl SidecarSpawner for FakeSpawner {
        fn spawn(&self, exe: &Path, args: &[String]) -> Result<Box<dyn SidecarChild>, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail.load(Ordering::SeqCst) { return Err("fake spawn failure".into()); }
            let flags = Arc::new(ChildFlags::default());
            self.spawns.lock().unwrap().push((exe.to_path_buf(), args.to_vec(), flags.clone()));
            let stdout = self.stdout.lock().unwrap().take();
            Ok(Box::new(FakeChild { flags, stdout }))
        }
    }

    #[derive(Default)]
    struct FakeSessions { stops: AtomicUsize }

    impl FakeSessions {
        fn stops(&self) -> usize { self.stops.load(Ordering::SeqCst) }
    }

    impl EtwSessionControl for FakeSessions {
        fn stop_arcpower_session(&self) -> bool {
            self.stops.fetch_add(1, Ordering::SeqCst);
            true
        }
    }

    fn source_with(spawner: Arc<FakeSpawner>) -> PresentMonSource {
        PresentMonSource::with_spawner(spawner, Some(PathBuf::from("PresentMon64.exe")))
    }

    fn source_with_sessions(spawner: Arc<FakeSpawner>, sessions: Arc<FakeSessions>) -> PresentMonSource {
        PresentMonSource::with_session(
            spawner,
            Some(PathBuf::from("PresentMon64.exe")),
            sessions,
        )
    }

    #[test]
    fn sidecar_ingests_csv_and_reports_the_foreground_sample_shape() {
        let spawner = Arc::new(FakeSpawner::default());
        let source = source_with(spawner.clone());
        source.start(42, 10_000);
        assert_eq!(spawner.spawn_count(), 1);
        assert_eq!(spawner.spawned_args()[0], presentmon_args(42));
        source.ingest_chunk(&format!("{HEADER}\nGame.exe,42,0x1,0,1,0,0,0,0,1000,0,12.0,10.0\n"));
        source.tick(10_500);
        let sample = source.sample(10_500).expect("fresh parse must sample");
        assert_eq!(sample["pid"], 42);
        assert_eq!(sample["fps"], 100.0);
        assert_eq!(sample["frameTimeMs"], 10.0, "frameTimeMs follows the display interval mean");
        assert_eq!(sample["api"], Value::Null, "fixture PresentRuntime is 0/unknown");
        for key in ["avgFps", "low1Pct", "low01Pct", "p99"] {
            assert!(sample.get(key).is_some(), "sample must carry {key}");
        }
    }

    #[test]
    fn sample_fills_frame_time_from_the_window_interval_mean_and_api_from_runtime() {
        let spawner = Arc::new(FakeSpawner::default());
        let source = source_with(spawner.clone());
        source.start(42, 10_000);
        source.ingest_chunk(&format!(
            "{REAL_HEADER}\n{}\n{}\n",
            v2_row(42, "DXGI", 1000.0, 10.0),
            v2_row(42, "DXGI", 1100.0, 20.0),
        ));
        source.tick(10_500);
        let sample = source.sample(10_500).unwrap();
        assert_eq!(sample["fps"], 66.7, "window mean 15 ms -> 66.7 fps");
        assert_eq!(sample["frameTimeMs"], 15.0, "frameTimeMs is the raw mean interval, not 1000/rounded fps");
        assert_eq!(sample["api"], "dxgi");
    }

    #[test]
    fn real_qpc_timestamp_column_gates_the_dry_stream() {
        let spawner = Arc::new(FakeSpawner::default());
        let source = source_with(spawner.clone());
        source.start(42, 10_000);
        source.ingest_chunk(&format!("{REAL_HEADER}\n{}\n", v2_row(42, "DXGI", 1000.0, 10.0)));
        source.tick(10_500);
        source.tick(12_000);
        assert!(source.sample(13_000).is_some(), "the 2500 ms bound is inclusive");
        assert!(source.sample(13_001).is_none(), "an unchanged CPUStartQPCTimeInMs is dry");
        source.ingest_chunk(&format!("{}\n", v2_row(42, "DXGI", 2000.0, 10.0)));
        source.tick(13_500);
        assert!(source.sample(13_501).is_some(), "a newer QPC row revives the reading");
    }

    #[test]
    fn stale_horizon_and_dry_stream_newest_ts_do_not_restamp() {
        let spawner = Arc::new(FakeSpawner::default());
        let source = source_with(spawner.clone());
        source.start(42, 10_000);
        source.ingest_chunk(&format!("{HEADER}\nGame.exe,42,0x1,0,1,0,0,0,0,1000,0,12.0,10.0\n"));
        source.tick(10_500);
        assert!(source.sample(13_000).is_some(), "the 2500 ms bound is inclusive");
        source.tick(12_000);
        assert!(source.sample(13_001).is_none(), "an unchanged newestTs must not restamp lastGood");

        source.ingest_chunk("Game.exe,42,0x1,0,1,0,0,0,0,2000,0,12.0,10.0\n");
        source.tick(13_500);
        assert!(source.sample(13_501).is_some(), "a newer row revives the reading");
    }

    #[test]
    fn no_timestamp_stream_uses_buffer_identity_as_its_dry_signal() {
        let spawner = Arc::new(FakeSpawner::default());
        let source = source_with(spawner.clone());
        source.start(42, 10_000);
        source.ingest_chunk("Application,ProcessID,MsBetweenPresents\nGame.exe,42,10.0\n");
        source.tick(10_500);
        assert!(source.sample(10_600).is_some());
        source.tick(12_000);
        assert!(source.sample(13_001).is_none(), "no new rows must age the reading out");
    }

    #[test]
    fn restart_backoff_waits_for_the_first_header_or_fifteen_seconds() {
        let spawner = Arc::new(FakeSpawner::default());
        let source = source_with(spawner.clone());
        source.start(42, 1_000);
        assert!(!source.restart_eligible(5_000), "a no-header spawn must back off");
        assert!(!source.restart_eligible(15_999));
        assert!(source.restart_eligible(16_000));
        source.ingest_chunk(&format!("{HEADER}\n"));
        assert!(source.restart_eligible(16_001), "a spawn that produced a header may restart immediately");
    }

    #[test]
    fn missing_exe_and_spawn_failure_degrade_to_inactive() {
        let spawner = Arc::new(FakeSpawner::default());
        let missing = PresentMonSource::with_spawner(spawner.clone(), None);
        missing.start(42, 1_000);
        assert_eq!(spawner.calls.load(Ordering::SeqCst), 0);
        assert!(!missing.active());
        assert!(missing.restart_eligible(1_001));

        spawner.fail.store(true, Ordering::SeqCst);
        let source = source_with(spawner.clone());
        source.start(42, 1_000);
        assert!(!source.active());
        assert!(!source.restart_eligible(2_000), "a failed spawn starts the backoff window");
    }

    #[test]
    fn sidecar_is_killed_when_the_source_is_dropped_or_stopped() {
        let spawner = Arc::new(FakeSpawner::default());
        let source = source_with(spawner.clone());
        source.start(42, 1_000);
        let flags = spawner.last_child();
        assert!(!flags.killed.load(Ordering::SeqCst));
        source.stop();
        assert!(flags.killed.load(Ordering::SeqCst), "stop() must kill the child");

        source.start(42, 2_000);
        let second = spawner.last_child();
        drop(source);
        assert!(second.killed.load(Ordering::SeqCst), "dropping the source must kill the child");
    }

    #[test]
    fn stop_and_drop_stop_the_arcpower_etw_session_once_and_repeated_stop_is_idempotent() {
        let spawner = Arc::new(FakeSpawner::default());
        let sessions = Arc::new(FakeSessions::default());
        let source = source_with_sessions(spawner.clone(), sessions.clone());
        source.start(42, 1_000);
        assert_eq!(sessions.stops(), 0, "no session stop before capture ends");
        source.stop();
        assert_eq!(sessions.stops(), 1, "stop must stop the named ArcPower session");
        source.stop();
        assert_eq!(sessions.stops(), 1, "repeated stop must not re-stop");
        assert!(spawner.last_child().killed.load(Ordering::SeqCst));

        source.start(43, 2_000);
        assert_eq!(sessions.stops(), 1);
        drop(source);
        assert_eq!(sessions.stops(), 2, "dropping an active capture stops its session");
        assert!(spawner.last_child().killed.load(Ordering::SeqCst));
    }

    #[test]
    fn normal_sidecar_exit_and_reader_eof_stop_the_arcpower_session() {
        // Child naturally exits without stdout EOF: reap observes it.
        let spawner = Arc::new(FakeSpawner::default());
        let sessions = Arc::new(FakeSessions::default());
        let source = source_with_sessions(spawner.clone(), sessions.clone());
        source.start(42, 1_000);
        spawner.last_child().exited.store(true, Ordering::SeqCst);
        source.tick(1_500);
        assert_eq!(sessions.stops(), 1, "a reaped child must stop the ArcPower session");
        source.tick(2_000);
        assert_eq!(sessions.stops(), 1, "the stop is emitted once per capture");

        // Normal PresentMon exit closes stdout: the reader EOF path cleans up.
        let spawner = Arc::new(FakeSpawner::default());
        spawner.set_stdout(&format!("{HEADER}\n"));
        let sessions = Arc::new(FakeSessions::default());
        let source = source_with_sessions(spawner.clone(), sessions.clone());
        source.start(42, 1_000);
        for _ in 0..200 {
            if sessions.stops() > 0 { break; }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(sessions.stops(), 1, "stdout EOF must stop the ArcPower session");
        assert!(spawner.last_child().killed.load(Ordering::SeqCst));
        source.stop();
        assert_eq!(sessions.stops(), 1, "stop after EOF must not double-stop");
    }

    #[test]
    fn retargeting_stops_the_previous_capture_session() {
        let spawner = Arc::new(FakeSpawner::default());
        let sessions = Arc::new(FakeSessions::default());
        let source = source_with_sessions(spawner.clone(), sessions.clone());
        source.start(42, 1_000);
        let first = spawner.last_child();
        source.start(43, 2_000);
        assert!(first.killed.load(Ordering::SeqCst));
        assert_eq!(sessions.stops(), 1, "starting a new target stops the old session");
        assert_eq!(sessions.stops(), 1);
        source.stop();
        assert_eq!(sessions.stops(), 2);
    }

    fn process(pid: u32, parent_pid: u32, exe_path: &str, command_line: Option<&str>) -> PresentMonProcessRecord {
        PresentMonProcessRecord {
            pid,
            parent_pid,
            exe_path: exe_path.to_owned(),
            command_line: command_line.map(str::to_owned),
        }
    }

    const OUR_EXE: &str = "C:\\Users\\Yams\\Documents\\Arc Power\\dist\\arcpower-1.4.2\\win-unpacked\\resources\\presentmon\\PresentMon64.exe";
    const OUR_COMMAND: &str = "\"C:\\Users\\Yams\\Documents\\Arc Power\\dist\\arcpower-1.4.2\\win-unpacked\\resources\\presentmon\\PresentMon64.exe\" --process_id 14088 --output_stdout --qpc_time_ms --no_console_stats --exclude_dropped --terminate_on_proc_exit --session_name ArcPower --stop_existing_session";

    #[test]
    fn startup_cleanup_kills_only_verified_dead_parent_arcpower_sidecars() {
        let orphan = process(13948, 17392, OUR_EXE, Some(OUR_COMMAND));
        let live = process(20001, 1000, OUR_EXE, Some(OUR_COMMAND));
        let mut alive = HashSet::new();
        alive.insert(13948u32);
        alive.insert(20001u32);
        alive.insert(1000u32);

        let plan = plan_stale_cleanup(std::slice::from_ref(&orphan), 500, |pid| alive.contains(&pid));
        assert_eq!(plan, CleanupPlan { kill_pids: vec![13948], stop_session: true });

        let plan = plan_stale_cleanup(std::slice::from_ref(&live), 500, |pid| alive.contains(&pid));
        assert_eq!(plan, CleanupPlan { kill_pids: Vec::new(), stop_session: false },
            "a sidecar with a live parent host must not be killed or have its session stopped");

        // Both present: only the dead-parent orphan is killed; the session
        // stays because the live sidecar still owns it.
        let plan = plan_stale_cleanup(&[orphan.clone(), live.clone()], 500, |pid| alive.contains(&pid));
        assert_eq!(plan, CleanupPlan { kill_pids: vec![13948], stop_session: false });
    }

    #[test]
    fn startup_cleanup_never_touches_unrelated_or_unverified_presentmon_processes() {
        let user_exe = "C:\\Tools\\PresentMon\\PresentMon64.exe";
        let user_command = "\"C:\\Tools\\PresentMon\\PresentMon64.exe\" --process_id 14088 --session_name ArcPower";
        let default_session = "\"C:\\Tools\\PresentMon\\PresentMon64.exe\" --process_id 14088";
        let records = vec![
            process(30001, 900, user_exe, Some(user_command)),
            process(30002, 900, OUR_EXE, Some(default_session)),
            process(30003, 900, OUR_EXE, None),
        ];
        let alive: HashSet<u32> = [30001, 30002, 30003, 900].into_iter().collect();
        let plan = plan_stale_cleanup(&records, 500, |pid| alive.contains(&pid));
        assert!(plan.kill_pids.is_empty(), "never kill user/unrelated PresentMon processes");
        assert!(!plan.stop_session, "an ArcPower session user process or unreadable process keeps the session");

        // Only unrelated default-session process, no ArcPower owner: cleanup
        // may stop the stale ArcPower session but kills nothing.
        let plan = plan_stale_cleanup(&records[1..2], 500, |pid| alive.contains(&pid));
        assert!(plan.kill_pids.is_empty());
        assert!(plan.stop_session);

        // Empty process list (orphan already exited) still stops a stale session.
        let plan = plan_stale_cleanup(&[], 500, |_| false);
        assert_eq!(plan, CleanupPlan { kill_pids: Vec::new(), stop_session: true });
    }

    #[test]
    fn apply_startup_cleanup_terminates_orphan_and_stops_session_with_fakes() {
        let orphan = process(13948, 17392, OUR_EXE, Some(OUR_COMMAND));
        let live = process(20001, 1000, OUR_EXE, Some(OUR_COMMAND));
        let alive: HashSet<u32> = [13948, 20001, 1000].into_iter().collect();
        let sessions = FakeSessions::default();
        let mut killed = Vec::new();
        let plan = apply_stale_cleanup(
            &[orphan, live],
            500,
            |pid| alive.contains(&pid),
            |pid| { killed.push(pid); true },
            &sessions,
        );
        assert_eq!(killed, vec![13948]);
        assert_eq!(plan.kill_pids, vec![13948]);
        assert_eq!(sessions.stops(), 0, "live sibling owns the ArcPower session");

        let sessions = FakeSessions::default();
        let mut killed = Vec::new();
        apply_stale_cleanup(
            &[],
            500,
            |_| false,
            |pid| { killed.push(pid); true },
            &sessions,
        );
        assert!(killed.is_empty());
        assert_eq!(sessions.stops(), 1, "no owner: stale ArcPower session is stopped");
    }

    #[cfg(windows)]
    #[test]
    fn system_command_line_query_reads_the_current_process() {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, std::process::id()) };
        assert!(!handle.is_null());
        let command = query_process_command_line(handle);
        unsafe { CloseHandle(handle); }
        let command = command.expect("current process command line must be readable");
        let lower = command.to_ascii_lowercase();
        assert!(!lower.is_empty());
        assert!(lower.contains("arc_power_tauri") || lower.contains("arc-power-tauri"), "command={command}");
    }

    #[cfg(windows)]
    #[test]
    fn stopping_a_nonexistent_etw_session_is_a_safe_no_op() {
        assert!(!stop_etw_session("ArcPowerNoSuchSession-9f3a"));
    }

    #[cfg(windows)]
    #[test]
    fn presentmon_job_object_sets_kill_on_job_close() {
        use windows_sys::Win32::System::JobObjects::{
            JobObjectExtendedLimitInformation, QueryInformationJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        let job = create_kill_on_close_job().expect("kill-on-close job object");
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        let mut returned = 0u32;
        let ok = unsafe {
            QueryInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                &mut info as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION as *mut std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                &mut returned,
            )
        };
        assert_ne!(ok, 0, "QueryInformationJobObject failed");
        assert_ne!(
            info.BasicLimitInformation.LimitFlags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            0,
            "the PresentMon job must kill the child when the host handle closes",
        );
    }

    #[derive(Default)]
    struct FakeForeground {
        pid: Mutex<Option<u32>>,
        alive: Mutex<HashSet<u32>>,
    }

    impl FakeForeground {
        fn set(&self, pid: Option<u32>) { *self.pid.lock().unwrap() = pid; }
        fn set_alive(&self, pid: u32, alive: bool) {
            let mut set = self.alive.lock().unwrap();
            if alive { set.insert(pid); } else { set.remove(&pid); }
        }
    }

    impl ForegroundPidSource for FakeForeground {
        fn foreground_pid(&self) -> Option<u32> { *self.pid.lock().unwrap() }
        fn is_pid_alive(&self, pid: u32) -> bool { self.alive.lock().unwrap().contains(&pid) }
    }

    fn lane_with(spawner: Arc<FakeSpawner>, foreground: Arc<FakeForeground>, own_pid: u32) -> PresentMonLane {
        PresentMonLane::with_deps(source_with(spawner), foreground, own_pid, false)
    }

    #[test]
    fn lane_retargets_foreground_excludes_own_pid_and_kills_exited_target() {
        let spawner = Arc::new(FakeSpawner::default());
        let foreground = Arc::new(FakeForeground::default());
        foreground.set(Some(100));
        foreground.set_alive(100, true);
        let lane = lane_with(spawner.clone(), foreground.clone(), 7);

        assert!(lane.poll_fps().is_none());
        assert_eq!(spawner.spawn_count(), 1);
        assert_eq!(spawner.spawned_args()[0][1], "100");
        let first_child = spawner.last_child();

        // A new foreground pid stops the old sidecar and starts the new one.
        foreground.set(Some(200));
        foreground.set_alive(200, true);
        assert!(lane.poll_fps().is_none());
        assert_eq!(spawner.spawn_count(), 2);
        assert_eq!(spawner.spawned_args()[1][1], "200");
        assert!(first_child.killed.load(Ordering::SeqCst));
        let second_child = spawner.last_child();

        // Arc Power's own window must never be captured; the live game target
        // stays.
        foreground.set(Some(7));
        foreground.set_alive(7, true);
        assert!(lane.poll_fps().is_none());
        assert_eq!(spawner.spawn_count(), 2, "own pid must not retarget");
        assert!(!second_child.killed.load(Ordering::SeqCst));

        // Once that game exits while focus is on Arc Power, the sidecar is
        // killed instead of being kept for a dead target.
        foreground.set_alive(200, false);
        assert!(lane.poll_fps().is_none());
        assert!(second_child.killed.load(Ordering::SeqCst));

        // A foreground reading of the dead game pid likewise stays idle and
        // does not respawn on every poll.
        foreground.set(Some(200));
        assert!(lane.poll_fps().is_none());
        assert!(lane.poll_fps().is_none());
        assert_eq!(spawner.spawn_count(), 2, "a dead target must not loop spawns");
    }

    #[test]
    fn lane_restarts_a_dead_sidecar_for_a_live_target_after_backoff() {
        let spawner = Arc::new(FakeSpawner::default());
        let foreground = Arc::new(FakeForeground::default());
        foreground.set(Some(300));
        foreground.set_alive(300, true);
        let lane = lane_with(spawner.clone(), foreground, 7);
        let _ = lane.poll_fps();
        assert_eq!(spawner.spawn_count(), 1);
        // Simulate the sidecar exiting while the game still runs, with no
        // header ever seen: the same-pid restart is backoff-gated.
        let flags = spawner.last_child();
        flags.exited.store(true, Ordering::SeqCst);
        let _ = lane.poll_fps();
        assert_eq!(spawner.spawn_count(), 1, "no-header crash waits out the backoff");
        // A header proves the sidecar worked; an immediate crash restarts.
        let lane2 = lane_with(spawner.clone(), foreground2(301), 7);
        let _ = lane2.poll_fps();
        assert_eq!(spawner.spawn_count(), 2);
        let source = lane2.state.lock().unwrap().source.clone();
        source.ingest_chunk(&format!("{HEADER}\n"));
        let second = spawner.last_child();
        second.exited.store(true, Ordering::SeqCst);
        let _ = lane2.poll_fps();
        assert_eq!(spawner.spawn_count(), 3, "a proven sidecar restarts immediately");
    }

    fn foreground2(pid: u32) -> Arc<FakeForeground> {
        let foreground = Arc::new(FakeForeground::default());
        foreground.set(Some(pid));
        foreground.set_alive(pid, true);
        foreground
    }

    #[test]
    fn lane_drop_and_shutdown_kill_the_sidecar() {
        let spawner = Arc::new(FakeSpawner::default());
        let foreground = foreground2(400);
        let lane = lane_with(spawner.clone(), foreground, 7);
        let _ = lane.poll_fps();
        let flags = spawner.last_child();
        drop(lane);
        assert!(flags.killed.load(Ordering::SeqCst), "dropping the lane kills the sidecar");

        let spawner = Arc::new(FakeSpawner::default());
        let foreground = foreground2(401);
        let lane = lane_with(spawner.clone(), foreground, 7);
        let _ = lane.poll_fps();
        let flags = spawner.last_child();
        lane.shutdown();
        assert!(flags.killed.load(Ordering::SeqCst), "host shutdown kills the sidecar");
    }
}
