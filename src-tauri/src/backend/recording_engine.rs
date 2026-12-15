//! Native Ascent recording engine: runtime discovery, child process protocol,
//! machine-info probe, video/replay lifecycle, and Instant Replay save.
use super::{
    native_store::NativeStore,
    recording_apm::ApmSampler,
    recording_contract::{self as contract, ASCENT_MAX_MESSAGE_BYTES},
    recording_ffmpeg::trim_to_duration,
    wire,
};
use base64::Engine;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const IDLE_MESSAGE: &str = "Capture engine idle until recording is requested";
const ASCENT_SHUTDOWN: u64 = 1;
const ASCENT_QUERY_MACHINE_INFO: u64 = 2;
const ASCENT_START: u64 = 3;
const ASCENT_STOP: u64 = 4;
const ASCENT_START_REPLAY_CAPTURE: u64 = 8;
const ASCENT_STOP_REPLAY_CAPTURE: u64 = 9;

const EVENT_QUERY_MACHINE_INFO: u64 = 1;
const EVENT_ERR: u64 = 2;
const EVENT_READY: u64 = 3;
const EVENT_RECORDING_STARTED: u64 = 4;
const EVENT_RECORDING_STOPPED: u64 = 6;
const EVENT_REPLAY_STARTED: u64 = 9;
const EVENT_REPLAY_STOPPED: u64 = 11;
const EVENT_REPLAY_CAPTURE_VIDEO_STARTED: u64 = 13;
const EVENT_REPLAY_CAPTURE_VIDEO_READY: u64 = 14;
const EVENT_REPLAY_ERROR: u64 = 15;

const RECORDER_VIDEO: u64 = 1;
const RECORDER_REPLAY: u64 = 2;
const QSV_PREFERENCE: &[&str] = &[
    "obs_qsv_vpl_av1_tex", "obs_qsv_vpl_hevc_tex", "obs_qsv_vpl_h264_tex",
    "obs_qsv_vpl_av1", "obs_qsv_vpl_hevc", "obs_qsv_vpl_h264",
    "obs_qsv11_vpl_av1", "obs_qsv11_vpl_hevc", "obs_qsv11_vpl_h264",
    "obs_qsv11_av1", "obs_qsv11_hevc", "obs_qsv11_v2",
];
const SELECTION_PREFIX: &str = "arc-gpu-encoder:v1:";
const REPLAY_FILE_WAIT_MS: u64 = 5_000;
const REPLAY_FILE_STABLE_MS: u64 = 200;
const REPLAY_TRIM_RETRY_MS: u64 = 5_000;
const REPLAY_CAPTURE_RETRY_DELAY_MS: u64 = 500;
const REPLAY_CAPTURE_RETRY_MS: u64 = 30_000;
const REPLAY_CAPTURE_LEAD_MS: i64 = 750;
const REPLAY_CAPTURE_START_SETTLE_MS: u64 = 300;
/// A STOP acknowledgement has this long before the recorder is treated as
/// hung. Tests pass a shorter value through `stop_with_timeout`.
const ASCENT_STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// Child stderr is unbounded input; keep the unterminated remainder inside
/// this many bytes so one enormous line cannot grow the buffer without limit.
const STDERR_MAX_REMAINDER_BYTES: usize = 64 * 1024;
const ASCENT_START_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// D-R3: automatic EVENT_ERR retries stay inside one start attempt for at
/// most this long overall (per-request timeout above is retained).
const AUTOMATIC_START_DEADLINE: Duration = Duration::from_secs(45);
/// Bounded single-line child-stderr tail kept for start-failure diagnostics.
const STDERR_TAIL_MAX_CHARS: usize = 512;

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|value| value.as_millis() as i64).unwrap_or(0)
}

/// Diagnostics for start/stop failures that the UI only sees as a flicker.
/// The log is best-effort and never changes the recording outcome. Tests keep
/// their own assertions and must not append to the user's production log.
#[cfg(test)]
mod diagnostic_log {
    use std::cell::RefCell;
    thread_local!(static MESSAGES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) });
    pub(super) fn push(message: &str) { MESSAGES.with(|log| log.borrow_mut().push(message.to_owned())); }
    pub(super) fn take() -> Vec<String> { MESSAGES.with(|log| std::mem::take(&mut *log.borrow_mut())) }
}

#[cfg(test)]
fn diagnostic(message: &str) { diagnostic_log::push(message); }

#[cfg(not(test))]
fn diagnostic(message: &str) {
    let Some(appdata) = std::env::var_os("APPDATA") else { return; };
    let directory = PathBuf::from(appdata).join("ArcPower");
    let _ = std::fs::create_dir_all(&directory);
    let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true)
        .open(directory.join("recording.log")) else { return; };
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs()).unwrap_or(0);
    let _ = writeln!(file, "{seconds} {message}");
}

#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Modes {
    pub video: bool,
    pub replay: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineState {
    pub available: bool,
    pub running: bool,
    pub mode: Option<String>,
    pub active_modes: Modes,
    pub starting_modes: Modes,
    pub started_at: Option<i64>,
    pub session_id: Option<String>,
    pub error: Option<String>,
    pub encoders: Vec<Value>,
    pub audio_inputs: Vec<Value>,
    pub audio_outputs: Vec<Value>,
    pub probe_complete: bool,
    pub last_event: Value,
    pub instant_replay_save: Value,
}

impl Default for EngineState {
    fn default() -> Self {
        Self {
            available: false,
            running: false,
            mode: None,
            active_modes: Modes::default(),
            starting_modes: Modes::default(),
            started_at: None,
            session_id: None,
            error: Some(IDLE_MESSAGE.into()),
            encoders: Vec::new(),
            audio_inputs: Vec::new(),
            audio_outputs: Vec::new(),
            probe_complete: false,
            last_event: Value::Null,
            instant_replay_save: replay_save_state("idle", None, None, None),
        }
    }
}

fn replay_save_state(status: &str, error: Option<&str>, output: Option<&str>, updated: Option<i64>) -> Value {
    let status = match status { "saving" | "ready" | "error" | "idle" => status, _ => "idle" };
    json!({
        "status": status,
        "error": if status == "error" { error.filter(|value| !value.trim().is_empty()) } else { None },
        "outputPath": if status == "ready" { output.filter(|value| !value.trim().is_empty()) } else { None },
        "updatedAt": updated,
    })
}

#[derive(Clone, Debug)]
struct Recorder {
    identifier: u64,
    recorder_type: u64,
    mode: String,
    ready: bool,
    session_id: String,
    started_at: i64,
    output_path: Option<String>,
    settings: Value,
    cancel_requested: bool,
    stop_in_flight: bool,
    started_after_cancel: bool,
}

#[derive(Clone, Debug)]
struct ReplayCapture {
    buffer_identifier: u64,
    capture_identifier: u64,
    phase: String,
}

struct Pending {
    events: Vec<u64>,
    sender: mpsc::SyncSender<Result<Value, EngineError>>,
    accept_unidentified: bool,
}

struct Core {
    state: EngineState,
    active: HashMap<String, Recorder>,
    starting: HashMap<String, Recorder>,
    completed: Vec<Value>,
    demoted: HashSet<String>,
    machine_info_ready: bool,
    replay_capture: Option<ReplayCapture>,
    replay_capture_ready_at: i64,
    fresh_child_required: bool,
    stderr_tail: String,
    replay_save_in_flight: bool,
    disposed: bool,
    retiring: bool,
}

#[derive(Debug)]
pub struct EngineError {
    pub message: String,
    pub code: Option<i64>,
    pub timeout: bool,
    /// True only for an Ascent EVENT_ERR reply (any code). Spawn, pipe,
    /// timeout and process-death failures keep this false so the automatic
    /// retry loop (D-R3) can tell a retryable engine rejection apart.
    pub event_error: bool,
}

impl EngineError {
    fn message(message: impl Into<String>) -> Self {
        Self { message: message.into(), code: None, timeout: false, event_error: false }
    }
    fn timeout() -> Self {
        Self { message: "Timed out waiting for Ascent".into(), code: None, timeout: true, event_error: false }
    }
    fn event(message: String, code: Option<i64>) -> Self {
        Self { message, code, timeout: false, event_error: true }
    }
    fn is_encoder_rejection(&self) -> bool {
        matches!(self.code, Some(-6 | -8))
    }
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { formatter.write_str(&self.message) }
}

impl std::error::Error for EngineError {}

pub type EngineResult<T> = Result<T, EngineError>;

struct EngineInner {
    core: Mutex<Core>,
    stdin: Mutex<Option<ChildStdin>>,
    child: Mutex<Option<Child>>,
    pending: Mutex<HashMap<u64, Pending>>,
    next_identifier: AtomicU64,
    lifecycle: Mutex<()>,
    settings_cache: Mutex<Value>,
    demand: AtomicUsize,
    emit: Box<dyn Fn(Value) + Send + Sync>,
    crash: Box<dyn Fn(Value) + Send + Sync>,
    /// Persisted recording settings changed outside the settings-save command
    /// (encoder demotion). The UI keeps its own settings copy, so the changed
    /// document has to be pushed through the same channel as a normal save.
    settings_changed: Box<dyn Fn(Value) + Send + Sync>,
    apm: ApmSampler,
}

pub struct RecordingEngine {
    inner: Arc<EngineInner>,
}

impl RecordingEngine {
    pub fn new(emit: Box<dyn Fn(Value) + Send + Sync>, crash: Box<dyn Fn(Value) + Send + Sync>,
        settings_changed: Box<dyn Fn(Value) + Send + Sync>) -> Self {
        Self {
            inner: Arc::new(EngineInner {
                core: Mutex::new(Core {
                    state: EngineState::default(),
                    active: HashMap::new(),
                    starting: HashMap::new(),
                    completed: Vec::new(),
                    demoted: HashSet::new(),
                    machine_info_ready: false,
                    replay_capture: None,
                    replay_capture_ready_at: 0,
                    fresh_child_required: false,
                    stderr_tail: String::new(),
                    replay_save_in_flight: false,
                    disposed: false,
                    retiring: false,
                }),
                stdin: Mutex::new(None),
                child: Mutex::new(None),
                pending: Mutex::new(HashMap::new()),
                next_identifier: AtomicU64::new(1),
                lifecycle: Mutex::new(()),
                settings_cache: Mutex::new(json!({})),
                demand: AtomicUsize::new(0),
                emit,
                crash,
                settings_changed,
                apm: ApmSampler::new(),
            }),
        }
    }

    pub fn snapshot(&self) -> Value { self.inner.snapshot() }
    /// Best-effort read-only snapshot for the host cadence. Recording threads
    /// never wait behind the UI when the engine state lock is already held.
    pub fn try_snapshot(&self) -> Option<Value> { self.inner.try_snapshot() }
    pub fn set_demand(&self, demand: usize) { self.inner.demand.store(demand, Ordering::Release); }
    pub fn take_completed(&self, mode: &str) -> Option<Value> {
        let mut core = self.inner.core.lock().ok()?;
        let index = core.completed.iter().position(|capture| capture["mode"].as_str() == Some(mode))?;
        Some(core.completed.remove(index))
    }
    pub fn probe(&self, store: &NativeStore) -> EngineResult<Value> { self.inner.probe(store) }
    pub fn start(&self, store: &NativeStore, settings: &Value, mode: &str) -> EngineResult<Value> {
        self.inner.start(store, settings, mode)
    }
    pub fn stop(&self, store: &NativeStore, mode: Option<&str>) -> EngineResult<Value> {
        self.inner.stop(store, mode.map(str::to_owned).as_deref())
    }
    pub fn save_replay_clip(&self, store: &NativeStore, path: &str, head_duration: i64, thumbnail_folder: &str) -> EngineResult<Value> {
        self.inner.save_replay_clip(store, path, head_duration, thumbnail_folder)
    }
    pub fn shutdown_if_idle(&self, store: &NativeStore) -> EngineResult<Value> {
        self.inner.shutdown_if_idle(store)
    }
    pub fn shutdown(&self, store: &NativeStore) -> EngineResult<Value> { self.inner.shutdown(store) }
}

impl EngineInner {
    fn snapshot(&self) -> Value {
        let core = self.core.lock().unwrap();
        serde_json::to_value(&core.state).unwrap_or_else(|_| json!({}))
    }

    fn try_snapshot(&self) -> Option<Value> {
        let core = self.core.try_lock().ok()?;
        serde_json::to_value(&core.state).ok()
    }

    fn publish(&self) {
        (self.emit)(self.snapshot());
    }

    fn publish_instant(&self, status: &str, error: Option<&str>, output: Option<&str>) {
        {
            let mut core = self.core.lock().unwrap();
            core.state.instant_replay_save = replay_save_state(status, error, output, Some(now_ms()));
        }
        self.publish();
    }

    fn refresh_capture(core: &mut Core) {
        let active: Vec<Recorder> = core.active.values().cloned().collect();
        let started_at = active.iter().map(|recorder| recorder.started_at).min();
        let session = core.active.get("replay").or_else(|| core.active.get("video"));
        core.state.running = !active.is_empty();
        core.state.mode = if core.active.contains_key("video") { Some("video".into()) }
            else if core.active.contains_key("replay") { Some("replay".into()) } else { None };
        core.state.active_modes = Modes { video: core.active.contains_key("video"), replay: core.active.contains_key("replay") };
        core.state.starting_modes = Modes { video: core.starting.contains_key("video"), replay: core.starting.contains_key("replay") };
        core.state.started_at = started_at;
        core.state.session_id = session.map(|recorder| recorder.session_id.clone());
    }

    fn apply_cached_settings(&self, settings: &Value) {
        if let Ok(mut cache) = self.settings_cache.lock() { *cache = settings.clone(); }
    }

    fn cached_settings(&self) -> Value {
        self.settings_cache.lock().map(|value| value.clone()).unwrap_or_else(|_| json!({}))
    }

    fn resolve_runtime(settings: &Value) -> Option<(PathBuf, PathBuf)> {
        let configured = settings.get("runtimePath").and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty());
        let mut roots: Vec<PathBuf> = Vec::new();
        if let Some(configured) = configured { roots.push(PathBuf::from(configured)); }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(parent) = exe.parent() {
                roots.push(parent.join("resources").join("recording-runtime"));
                roots.push(parent.join("compatibility-backend").join("resources").join("recording-runtime"));
                roots.push(parent.join("recording-runtime"));
            }
        }
        roots.push(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("recording-runtime"));
        if let Ok(cwd) = std::env::current_dir() { roots.push(cwd.join("recording-runtime")); }
        for root in roots {
            let executable = root.join("bin").join("64bit").join("ascent-obs.exe");
            if executable.is_file() { return Some((root, executable)); }
        }
        None
    }

    fn ensure_child(self: &Arc<Self>, settings: &Value) -> EngineResult<()> {
        if self.child.lock().map(|child| child.is_some()).unwrap_or(false)
            && self.stdin.lock().map(|stdin| stdin.is_some()).unwrap_or(false) {
            return Ok(());
        }
        if self.core.lock().map(|core| core.disposed).unwrap_or(true) { return Err(EngineError::message("Ascent engine is shut down")); }
        let Some((root, executable)) = Self::resolve_runtime(settings) else {
            {
                let mut core = self.core.lock().unwrap();
                core.state.available = false;
                core.state.error = Some("Bundled ascent-obs runtime is unavailable".into());
            }
            self.publish();
            return Err(EngineError::message("Bundled ascent-obs runtime is unavailable"));
        };
        let mut command = Command::new(&executable);
        command.current_dir(&root).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let mut child = command.spawn().map_err(|error| EngineError::message(error.to_string()))?;
        let stdin = child.stdin.take().ok_or_else(|| EngineError::message("Ascent stdin is unavailable"))?;
        let stdout = child.stdout.take().ok_or_else(|| EngineError::message("Ascent stdout is unavailable"))?;
        let stderr = child.stderr.take().ok_or_else(|| EngineError::message("Ascent stderr is unavailable"))?;
        *self.stdin.lock().unwrap() = Some(stdin);
        *self.child.lock().unwrap() = Some(child);
        {
            let mut core = self.core.lock().unwrap();
            core.machine_info_ready = false;
            core.state.available = true;
            core.state.error = None;
            core.state.probe_complete = false;
        }
        self.publish();
        let reader_inner = self.clone();
        std::thread::Builder::new().name("arc-ascent-stdout".into()).spawn(move || {
            reader_inner.read_stdout(stdout);
        }).ok();
        let stderr_inner = self.clone();
        std::thread::Builder::new().name("arc-ascent-stderr".into()).spawn(move || {
            stderr_inner.read_stderr(stderr);
        }).ok();
        Ok(())
    }

    fn read_stdout(self: Arc<Self>, mut stdout: impl Read) {
        let mut buffer = [0u8; 8192];
        let mut decoder = Utf8Stream::default();
        let mut remainder = String::new();
        loop {
            match stdout.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(count) => {
                    let text = decoder.push(&buffer[..count]);
                    match contract::consume_ascent_json_objects(Some(&remainder), Some(&text), ASCENT_MAX_MESSAGE_BYTES) {
                        Ok(parsed) => {
                            remainder = parsed.remainder;
                            for message in parsed.objects { self.handle_message(message); }
                        }
                        Err(error) => { self.fail_protocol(error); break; }
                    }
                }
            }
        }
        self.handle_exit();
    }

    fn stderr_tail(&self) -> String {
        self.core.lock().map(|core| core.stderr_tail.clone()).unwrap_or_default()
    }

    fn read_stderr(self: Arc<Self>, mut stderr: impl Read) {
        let mut buffer = [0u8; 4096];
        let mut lines = StderrBuffer::default();
        loop {
            match stderr.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(count) => {
                    let diagnostic = filter_recording_stderr(&lines.push(&String::from_utf8_lossy(&buffer[..count])).join("\n"));
                    if !diagnostic.is_empty() {
                        let diagnostic: String = diagnostic.chars().take(512).collect();
                        let mut core = self.core.lock().unwrap();
                        core.stderr_tail = append_stderr_tail(&core.stderr_tail, &diagnostic);
                        core.state.error = Some(diagnostic);
                        drop(core);
                        self.publish();
                    }
                }
            }
        }
        let diagnostic = filter_recording_stderr(&lines.finish());
        if !diagnostic.is_empty() {
            let diagnostic: String = diagnostic.chars().take(512).collect();
            let mut core = self.core.lock().unwrap();
            core.stderr_tail = append_stderr_tail(&core.stderr_tail, &diagnostic);
            core.state.error = Some(diagnostic);
            drop(core);
            self.publish();
        }
    }

    fn fail_protocol(&self, error: impl std::fmt::Display) {
        let message = format!("Ascent protocol error: {error}");
        {
            let mut core = self.core.lock().unwrap();
            core.state.available = false;
            core.state.error = Some(message.clone());
            core.active.clear();
            core.starting.clear();
            core.replay_capture = None;
            core.replay_capture_ready_at = 0;
            core.machine_info_ready = false;
            Self::refresh_capture(&mut core);
        }
        self.reject_pending(EngineError::message(message));
        self.kill_child();
        self.publish();
    }

    fn handle_exit(self: &Arc<Self>) {
        let status = {
            let mut child = self.child.lock().unwrap();
            let Some(mut target) = child.take() else { return };
            match target.try_wait() {
                Ok(Some(status)) => Some(status.code()),
                _ => { let _ = target.kill(); let _ = target.wait(); None }
            }
        };
        *self.stdin.lock().unwrap() = None;
        let code = status.flatten();
        let (disposed, retiring) = self.core.lock().map(|core| (core.disposed, core.retiring)).unwrap_or((false, false));
        if retiring {
            let mut core = self.core.lock().unwrap();
            core.active.clear();
            core.starting.clear();
            core.replay_capture = None;
            core.replay_capture_ready_at = 0;
            core.machine_info_ready = false;
            Self::refresh_capture(&mut core);
            return;
        }
        let crash_settings = {
            let core = self.core.lock().unwrap();
            let was_starting = core.starting.contains_key("replay");
            let crashed = !disposed && matches!(code, Some(value) if value == 0xC0000005u32 as i32 || value == -1073741819);
            if crashed && !was_starting {
                core.active.get("replay").map(|recorder| recorder.settings.clone())
            } else { None }
        };
        {
            let mut core = self.core.lock().unwrap();
            core.state.available = false;
            core.active.clear();
            core.starting.clear();
            core.replay_capture = None;
            core.replay_capture_ready_at = 0;
            core.machine_info_ready = false;
            core.state.error = if disposed { None } else { Some(format!("Ascent exited ({})", code.map(|code| code.to_string()).unwrap_or_else(|| "unknown".into()))) };
            Self::refresh_capture(&mut core);
        }
        let exit_message = match code {
            Some(value) => format!("Ascent process exited ({value})"),
            None => "Ascent process exited (unknown)".into(),
        };
        self.reject_pending(EngineError { message: exit_message, code: code.map(|value| i64::from(value)), timeout: false, event_error: false });
        self.publish();
        if let Some(settings) = crash_settings {
            (self.crash)(settings);
        }
    }

    fn kill_child(&self) {
        *self.stdin.lock().unwrap() = None;
        if let Some(mut child) = self.child.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn reject_pending(&self, error: EngineError) {
        if let Ok(mut pending) = self.pending.lock() {
            for (_, request) in pending.drain() { let _ = request.sender.send(Err(EngineError { message: error.message.clone(), code: error.code, timeout: error.timeout, event_error: error.event_error })); }
        }
    }

    fn request(self: &Arc<Self>, command: u64, recorder_type: u64, fields: Value, events: &[u64],
        timeout: Duration, requested_identifier: Option<u64>, accept_unidentified: bool) -> EngineResult<Value> {
        let settings = self.cached_settings();
        self.ensure_child(&settings)?;
        let identifier = requested_identifier.unwrap_or_else(|| self.next_identifier.fetch_add(1, Ordering::SeqCst));
        let mut payload = fields.as_object().cloned().unwrap_or_else(Map::new);
        payload.insert("cmd".into(), json!(command));
        payload.insert("identifier".into(), json!(identifier));
        payload.insert("recorder_type".into(), json!(recorder_type));
        let mut serialized = serde_json::to_vec(&Value::Object(payload)).map_err(|error| EngineError::message(error.to_string()))?;
        if serialized.len() > ASCENT_MAX_MESSAGE_BYTES { return Err(EngineError::message("Ascent command exceeded its 8096-byte safety bound")); }
        serialized.push(b'\n');
        let (sender, receiver) = mpsc::sync_channel(1);
        self.pending.lock().unwrap().insert(identifier, Pending {
            events: events.to_vec(), sender, accept_unidentified,
        });
        let write_result = {
            let mut stdin = self.stdin.lock().unwrap();
            match stdin.as_mut() {
                Some(stdin) => stdin.write_all(&serialized).and_then(|_| stdin.flush()).map_err(|error| error.to_string()),
                None => Err("Ascent stdin is unavailable".into()),
            }
        };
        if let Err(error) = write_result {
            self.pending.lock().unwrap().remove(&identifier);
            return Err(EngineError::message(error));
        }
        match receiver.recv_timeout(timeout) {
            Ok(result) => result,
            Err(_) => {
                self.pending.lock().unwrap().remove(&identifier);
                Err(EngineError::timeout())
            }
        }
    }

    fn handle_message(self: &Arc<Self>, message: Value) {
        let event = message.get("event").and_then(Value::as_u64);
        let Some(event) = event else { return };
        if matches!(event, EVENT_RECORDING_STARTED | EVENT_RECORDING_STOPPED | EVENT_ERR
            | EVENT_REPLAY_STARTED | EVENT_REPLAY_STOPPED | EVENT_REPLAY_ERROR) {
            diagnostic(&format!("event={event} id={:?} code={:?} desc={:?}",
                message.get("identifier").and_then(Value::as_u64),
                message.get("code").and_then(Value::as_i64),
                message.get("desc").and_then(Value::as_str)));
        }
        let identifier = message.get("identifier").and_then(Value::as_u64);
        let started = matches!(event, EVENT_RECORDING_STARTED | EVENT_REPLAY_STARTED);
        let stopped = matches!(event, EVENT_RECORDING_STOPPED | EVENT_REPLAY_STOPPED);
        let event_mode = if matches!(event, EVENT_REPLAY_STARTED | EVENT_REPLAY_STOPPED) { "replay" } else { "video" };
        let mut publish = false;
        let mut cancel_stop: Option<String> = None;
        {
            let mut core = self.core.lock().unwrap();
            if event == EVENT_READY {
                for recorder in core.starting.values_mut() {
                    if identifier.is_none() || identifier == Some(recorder.identifier) { recorder.ready = true; }
                }
            }
            if started {
                let found = if core.starting.contains_key(event_mode) {
                    core.starting.get(event_mode).cloned().map(|recorder| (recorder, true))
                } else {
                    core.active.get(event_mode).cloned().map(|recorder| (recorder, false))
                };
                if let Some((recorder, was_starting)) = found {
                    let mut active = recorder.clone();
                    active.started_at = if recorder.started_at > 0 { recorder.started_at } else { now_ms() };
                    core.active.insert(recorder.mode.clone(), active.clone());
                    if recorder.cancel_requested {
                        if let Some(entry) = core.starting.get_mut(&recorder.mode) { entry.started_after_cancel = true; }
                        if !recorder.stop_in_flight { cancel_stop = Some(recorder.mode.clone()); }
                    } else if was_starting {
                        core.starting.remove(&recorder.mode);
                    }
                    self.apm.start(&active.session_id, active.started_at);
                    Self::refresh_capture(&mut core);
                    core.state.error = None;
                    publish = true;
                }
            }
            if event == EVENT_REPLAY_CAPTURE_VIDEO_READY {
                if let Some(capture) = core.replay_capture.as_mut() {
                    if identifier == Some(capture.capture_identifier) || identifier == Some(capture.buffer_identifier) {
                        capture.phase = "ready".into();
                        core.replay_capture_ready_at = now_ms();
                    }
                }
            }
            if event == EVENT_REPLAY_STOPPED {
                core.replay_capture = None;
                core.replay_capture_ready_at = 0;
            }
            if stopped {
                if let Some(recorder) = core.active.get(event_mode).cloned()
                    .or_else(|| core.starting.get(event_mode).cloned()) {
                    let apm = self.apm.stop(&recorder.session_id);
                    if recorder.mode == "video" {
                        if let Some(output_path) = recorder.output_path.clone().filter(|path| !path.trim().is_empty()) {
                            let samples: Vec<Value> = apm.as_ref().and_then(|value| value["samples"].as_array()).cloned().unwrap_or_default()
                                .into_iter().map(|sample| json!({"atMs":sample["atMs"],"apm":sample["apm"]})).collect();
                            let values: Vec<f64> = samples.iter().filter_map(|sample| sample["apm"].as_f64()).collect();
                            let mut capture = json!({
                                "mode": recorder.mode,
                                "sessionId": recorder.session_id,
                                "outputPath": output_path,
                                "sourceStartMs": 0,
                                "sourceEndMs": (now_ms() - recorder.started_at).max(0),
                                "apmAvailable": apm.as_ref().and_then(|value| value["sourceReady"].as_bool()).unwrap_or(false),
                            });
                            if !samples.is_empty() {
                                capture["apmSamples"] = json!(samples);
                                capture["apmAverage"] = json!((values.iter().sum::<f64>() / values.len() as f64).round());
                                capture["apmPeak"] = json!(values.iter().cloned().fold(0.0, f64::max));
                            }
                            core.completed.push(capture);
                            if core.completed.len() > 8 { let excess = core.completed.len() - 8; core.completed.drain(0..excess); }
                        }
                    }
                    if identifier.is_none() || core.active.get(event_mode).map(|active| active.identifier) == identifier {
                        core.active.remove(event_mode);
                    }
                    if let Some(starting) = core.starting.get(event_mode) {
                        let stopped_active = core.active.get(event_mode).is_some();
                        if identifier.is_none() || identifier == Some(starting.identifier) || stopped_active {
                            core.starting.remove(event_mode);
                        }
                    }
                    Self::refresh_capture(&mut core);
                    let elapsed_ms = now_ms() - recorder.started_at;
                    if let Some(error) = early_stop_error(
                        elapsed_ms,
                        message.get("code").and_then(Value::as_i64),
                        message.get("desc").and_then(Value::as_str),
                    ) {
                        core.state.error = Some(error);
                    }
                    publish = true;
                }
            }
            core.state.last_event = {
                let mut value = message.clone();
                value["at"] = json!(now_ms());
                value
            };
        }
        if publish { self.publish(); }
        if let Some(mode) = cancel_stop {
            let engine = self.clone();
            std::thread::spawn(move || {
                if let Err(error) = engine.stop_internal(Some(&mode)) {
                    let mut core = engine.core.lock().unwrap();
                    core.state.error = Some(format!("The recording started after cancellation and could not be stopped automatically: {error}. Stop recording manually."));
                    drop(core);
                    engine.publish();
                }
            });
        }
        let pending_match = {
            let pending = self.pending.lock().unwrap();
            identifier.and_then(|id| pending.get(&id).map(|_| id))
                .or_else(|| if identifier.is_none() {
                    pending.iter().find(|(_, request)| request.accept_unidentified && request.events.contains(&event)).map(|(id, _)| *id)
                } else { None })
        };
        let Some(pending_id) = pending_match else { return };
        let request = self.pending.lock().unwrap().remove(&pending_id);
        let Some(request) = request else { return };
        if matches!(event, EVENT_ERR | EVENT_REPLAY_ERROR) {
            let code = message.get("code").and_then(Value::as_i64);
            let error = EngineError::event(engine_error_message(message.get("desc").and_then(Value::as_str), code), code);
            let _ = request.sender.send(Err(error));
        } else if request.events.contains(&event) {
            let _ = request.sender.send(Ok(message));
        } else {
            self.pending.lock().unwrap().insert(pending_id, request);
        }
    }

    fn probe(self: &Arc<Self>, store: &NativeStore) -> EngineResult<Value> {
        let _lifecycle = self.lifecycle.lock().unwrap();
        self.probe_internal(store)
    }

    fn probe_internal(self: &Arc<Self>, store: &NativeStore) -> EngineResult<Value> {
        let settings = super::services::recording_settings(store).map_err(EngineError::message)?;
        self.apply_cached_settings(&settings);
        let result = self.request(ASCENT_QUERY_MACHINE_INFO, RECORDER_VIDEO, json!({}),
            &[EVENT_QUERY_MACHINE_INFO], Duration::from_secs(15), None, true);
        match result {
            Ok(response) => {
                let encoders: Vec<Value> = response.get("vid_encs").and_then(Value::as_array).cloned().unwrap_or_default()
                    .into_iter().map(|encoder| {
                        let kind = encoder.get("type").and_then(Value::as_str).unwrap_or("").to_owned();
                        let target = encoder_adapter_target(&encoder);
                        let demoted = self.core.lock().map(|core| {
                            core.demoted.contains(&encoder_demotion_key(&kind, target.as_ref()))
                                || (target.is_none() && core.demoted.contains(&encoder_demotion_key(&kind, None)))
                        }).unwrap_or(false);
                        let valid = encoder.get("valid").and_then(Value::as_bool) == Some(true);
                        let mut output = encoder;
                        output["type"] = json!(kind);
                        output["enumerated"] = json!(true);
                        output["probeValid"] = json!(valid && !demoted);
                        output["startTested"] = json!(demoted);
                        output["startSupported"] = json!(valid && !demoted);
                        output["code"] = if demoted { json!(-8) } else { Value::Null };
                        output["status"] = json!(if demoted { "start rejected" } else if valid { "" } else { "invalid" });
                        output
                    }).collect();
                let audio_inputs = normalize_audio_devices(response.get("adio_in_devs").or_else(|| response.get("audio_in_devs")));
                let audio_outputs = normalize_audio_devices(response.get("adio_out_devs").or_else(|| response.get("audio_out_devs")));
                {
                    let mut core = self.core.lock().unwrap();
                    core.machine_info_ready = true;
                    core.state.encoders = encoders;
                    core.state.audio_inputs = audio_inputs;
                    core.state.audio_outputs = audio_outputs;
                    core.state.probe_complete = true;
                    core.state.error = None;
                }
                self.publish();
                Ok(self.snapshot())
            }
            Err(error) => {
                {
                    let mut core = self.core.lock().unwrap();
                    core.machine_info_ready = false;
                    core.state.available = false;
                    core.state.encoders.clear();
                    core.state.audio_inputs.clear();
                    core.state.audio_outputs.clear();
                    core.state.probe_complete = false;
                    core.state.error = Some(format!("Recording runtime check failed: {}", error.message));
                }
                self.publish();
                Err(error)
            }
        }
    }

    fn start(self: &Arc<Self>, store: &NativeStore, settings: &Value, mode: &str) -> EngineResult<Value> {
        let _lifecycle = self.lifecycle.lock().unwrap();
        self.start_internal(store, settings, mode)
    }

    fn start_internal(self: &Arc<Self>, store: &NativeStore, settings: &Value, mode: &str) -> EngineResult<Value> {
        if mode != "video" && mode != "replay" { return Err(EngineError::message("Recording mode must be video or replay")); }
        {
            let core = self.core.lock().unwrap();
            if core.active.contains_key(mode) || core.starting.contains_key(mode) {
                return Err(EngineError::message(if mode == "replay" { "Instant Replay is already active or a previous start is still pending" } else { "Recording is already active or a previous start is still pending" }));
            }
        }
        self.apply_cached_settings(settings);
        self.prepare_fresh_child();
        if !self.core.lock().unwrap().machine_info_ready {
            self.probe_internal(store)?;
        }
        let selection = parse_encoder_selection(settings.get("encoderId").and_then(Value::as_str).unwrap_or("automatic"))?;
        let encoders = self.core.lock().unwrap().state.encoders.clone();
        let encoder_id = resolve_encoder(settings.get("encoderId").and_then(Value::as_str).unwrap_or("automatic"), &encoders, selection.as_ref())?;
        let mut adapter_target = selection.as_ref().and_then(|value| value.target.clone());
        let mut runtime_encoder = encoder_id.clone();
        let mut display_ownership: Option<DisplayOwnership> = None;
        if let Some(target) = adapter_target.clone() {
            match resolve_encoder_target(&target, &encoder_id) {
                Ok(resolution) => {
                    // D-R2: an explicit/physical selection (incl. an Instant
                    // Replay pin) whose adapter has no resolvable DXGI LUID
                    // fails locally here; no ASCENT_START is sent.
                    let resolved_luid = resolution.target.get("luid")
                        .and_then(|value| contract::normalize_dxgi_luid(Some(value)));
                    if resolved_luid.is_none() {
                        return Err(EngineError::message(unresolved_luid_message(
                            settings.get("encoderId").and_then(Value::as_str).unwrap_or("automatic"))));
                    }
                    adapter_target = Some(resolution.target);
                    display_ownership = Some(resolution.ownership);
                    if let Some(runtime) = resolution.runtime {
                        // REQ-R4: never emit an unvalidated _soft variant.
                        match validated_runtime_encoder(&encoder_id, Some(&runtime), &encoders) {
                            Ok(validated) => runtime_encoder = validated,
                            Err(message) => return Err(EngineError::message(message)),
                        }
                    }
                }
                Err(failure) => {
                    return Err(EngineError::message(failure.message(
                        settings.get("encoderId").and_then(Value::as_str).unwrap_or("automatic"))));
                }
            }
        }
        let demoted = self.core.lock().unwrap().demoted.clone();
        if demoted.contains(&encoder_demotion_key(&encoder_id, adapter_target.as_ref()))
            || demoted.contains(&encoder_demotion_key(&encoder_id, selection.as_ref().and_then(|value| value.target.as_ref()))) {
            return Err(unsupported_encoder_error(&encoder_id, &encoders));
        }
        let capture = capture_selection(settings);
        let mut effective = settings.clone();
        effective["encoderId"] = json!(encoder_id);
        effective["runtimeEncoderId"] = json!(runtime_encoder);
        effective["encoderTarget"] = adapter_target.clone().unwrap_or(Value::Null);
        effective["runtimeAdapterTarget"] = adapter_target.clone().unwrap_or(Value::Null);
        if let Some(object) = effective.as_object_mut() {
            for (key, value) in capture.as_object().cloned().unwrap_or_default() { object.insert(key, value); }
        }
        let recorder_type = if mode == "replay" { RECORDER_REPLAY } else { RECORDER_VIDEO };
        let output_path = settings.get("outputPath").and_then(Value::as_str).map(str::to_owned);
        let requested_encoder = settings.get("encoderId").and_then(Value::as_str).unwrap_or("automatic").to_owned();
        let automatic = requested_encoder == "automatic";
        let start_started_at = Instant::now();
        let mut attempt_encoder = encoder_id.clone();
        let mut attempt_runtime = runtime_encoder.clone();
        let mut attempt_target = adapter_target.clone();
        let mut is_retry_attempt = false;
        let mut tried_encoders: HashSet<String> = HashSet::new();
        tried_encoders.insert(attempt_encoder.clone());
        if display_ownership.is_none() {
            diagnostic(&unresolved_ownership_diagnostic(&encoder_id, &requested_encoder));
        }
        // D-R3 (automatic only): an EVENT_ERR from ASCENT_START demotes the
        // failed codec+target and retries the next probe-usable candidate
        // in QSV_PREFERENCE order, bounded by candidate exhaustion and the
        // 45s overall deadline. Explicit selections keep the single-attempt
        // path below. Spawn/pipe/timeout/process-death errors never retry.
        loop {
        // O-1: a retry that starts after the 45s deadline fails instead of
        // issuing another full 15s request past it.
        let attempt_timeout = match automatic_attempt_timeout(automatic, is_retry_attempt, start_started_at.elapsed()) {
            Some(timeout) => timeout,
            None => return Err(EngineError::message(
                "automatic recording start exceeded the 45s overall deadline before retrying")),
        };
        effective["encoderId"] = json!(attempt_encoder);
        effective["runtimeEncoderId"] = json!(attempt_runtime);
        effective["encoderTarget"] = attempt_target.clone().unwrap_or(Value::Null);
        effective["runtimeAdapterTarget"] = attempt_target.clone().unwrap_or(Value::Null);
        let display_active = display_ownership.map(DisplayOwnership::label).unwrap_or("unresolved");
        let variant = if attempt_runtime != attempt_encoder { "soft" } else { "texture" };
        diagnostic(&format!("start mode={mode} requested={requested_encoder} encoder={attempt_encoder} runtime={attempt_runtime} target={attempt_target:?} displayActive={display_active} variant={variant} output={output_path:?}"));
        let payload = build_start_payload(&effective, output_path.as_deref().unwrap_or(""), recorder_type);
        let fields = payload.as_object().cloned().unwrap_or_default();
        let identifier = self.next_identifier.fetch_add(1, Ordering::SeqCst);
        let recorder = Recorder {
            identifier,
            recorder_type,
            mode: mode.into(),
            ready: false,
            session_id: format!("{mode}:{identifier}"),
            started_at: now_ms(),
            output_path: output_path.clone(),
            settings: settings.clone(),
            cancel_requested: false,
            stop_in_flight: false,
            started_after_cancel: false,
        };
        {
            let mut core = self.core.lock().unwrap();
            core.starting.insert(mode.into(), recorder.clone());
            Self::refresh_capture(&mut core);
            core.state.error = None;
        }
        self.apm.start(&recorder.session_id, recorder.started_at);
        self.publish();
        let command = Value::Object(fields);
        let expected = if mode == "replay" { EVENT_REPLAY_STARTED } else { EVENT_RECORDING_STARTED };
        match self.request(ASCENT_START, recorder_type, command, &[expected], attempt_timeout, Some(identifier), false) {
            Ok(_) => {
                diagnostic("started");
                let target = selection.as_ref().and_then(|value| value.target.clone()).or_else(|| attempt_target.clone());
                {
                    let mut core = self.core.lock().unwrap();
                    let successful = attempt_runtime.clone();
                    for encoder in core.state.encoders.iter_mut() {
                        if encoder["type"].as_str() == Some(successful.as_str()) && encoder_target_matches(encoder, target.as_ref()) {
                            encoder["startTested"] = json!(true);
                            encoder["startSupported"] = json!(true);
                            encoder["status"] = json!("started");
                        }
                    }
                    core.state.error = None;
                }
                if mode == "replay" { self.publish_instant("ready", None, None); } else { self.publish(); }
                return Ok(self.snapshot());
            }
            Err(error) => {
                diagnostic(&format!("start-error code={:?} timedOut={} message={} stderrTail={}", error.code, error.timeout, error.message, stderr_tail_for_log(&self.stderr_tail())));
                let timed_out_ready = {
                    let core = self.core.lock().unwrap();
                    core.starting.get(mode).is_some_and(|recorder| recorder.identifier == identifier && recorder.ready)
                };
                if timed_out_ready && error.timeout {
                    if let Some(recorder) = self.core.lock().unwrap().starting.get_mut(mode) { recorder.ready = true; }
                    let mut core = self.core.lock().unwrap();
                    core.state.error = Some("Recording start is still pending; stop to cancel it.".into());
                    drop(core);
                    self.publish();
                } else {
                    self.apm.stop(&recorder.session_id);
                    let mut core = self.core.lock().unwrap();
                    if core.starting.get(mode).is_some_and(|recorder| recorder.identifier == identifier) {
                        core.starting.remove(mode);
                        Self::refresh_capture(&mut core);
                    }
                    drop(core);
                    self.publish();
                }
                // A failed start on a bundled oneVPL encoder is treated the
                // same way: demote it so the automatic path falls back to the
                // built-in QSV encoder on the next attempt.
                let plugin_start_failure = attempt_encoder.starts_with("obs_qsv11_vpl_")
                    && matches!(error.code, Some(-6 | -8 | -14));
                let failed_target = selection.as_ref().and_then(|value| value.target.clone()).or_else(|| attempt_target.clone());
                let requested = settings.get("encoderId").cloned().unwrap_or_else(|| json!(attempt_encoder));
                if automatic && error.event_error && !error.timeout {
                    self.record_encoder_demotion(store, &requested, &attempt_encoder, failed_target.as_ref(), error.code);
                    let encoders_now = self.core.lock().unwrap().state.encoders.clone();
                    let next_candidate = next_automatic_candidate(&encoders_now, &tried_encoders);
                    if should_retry_automatic(&error, automatic, start_started_at.elapsed(), next_candidate.is_some()) {
                        let next = next_candidate.unwrap();
                        tried_encoders.insert(next.clone());
                        attempt_encoder = next.clone();
                        attempt_runtime = next;
                        attempt_target = None;
                        is_retry_attempt = true;
                        continue;
                    }
                    return Err(error);
                }
                if error.is_encoder_rejection() || plugin_start_failure {
                    self.record_encoder_demotion(store, &requested, &attempt_encoder, failed_target.as_ref(), error.code);
                }
                return Err(error);
            }
        }
        }
    }

    /// Latch the rejected encoder, persist `automatic` and tell the rest of
    /// the app. The persisted rewrite is needed so the automatic path falls
    /// back to the built-in QSV encoder on the next attempt; pushing the new
    /// settings is needed because the renderer keeps its own copy and the
    /// engine snapshot alone cannot show that the user's choice is gone.
    fn record_encoder_demotion(self: &Arc<Self>, store: &NativeStore, requested: &Value,
        encoder_id: &str, failed_target: Option<&Value>, code: Option<i64>) {
        {
            let mut core = self.core.lock().unwrap();
            core.demoted.insert(encoder_demotion_key(encoder_id, failed_target));
            for encoder in core.state.encoders.iter_mut() {
                if encoder["type"].as_str() == Some(encoder_id) && encoder_target_matches(encoder, failed_target) {
                    encoder["startTested"] = json!(true);
                    encoder["startSupported"] = json!(false);
                    encoder["probeValid"] = json!(false);
                    encoder["code"] = json!(code);
                    encoder["status"] = json!("start rejected");
                }
            }
        }
        let encoded = wire::encode_json(&json!([
            requested.clone(),
            failed_target.cloned().unwrap_or(Value::Null),
        ])).unwrap_or_else(|_| json!({"t":"array","v":[]}));
        let persisted = match store.invoke("recording-demote-encoder", &encoded) {
            Ok(_) => true,
            Err(error) => {
                diagnostic(&format!("encoder-demotion-persist-failed encoder={encoder_id} code={code:?} error={error}"));
                false
            }
        };
        if !persisted { return; }
        let message = encoder_demotion_message(encoder_id, code);
        diagnostic(&encoder_demotion_diagnostic(encoder_id, requested, code));
        {
            let mut core = self.core.lock().unwrap();
            core.state.error = Some(message);
        }
        self.publish();
        let Some(settings) = super::services::recording_settings(store).ok() else { return };
        // `demote_encoder` is a no-op when the user already changed the
        // selection while the start was in flight; only push a real rewrite.
        if settings.get("encoderId").and_then(Value::as_str) != Some("automatic") { return; }
        (self.settings_changed)(json!({ "settings": settings }));
    }

    fn prepare_fresh_child(self: &Arc<Self>) {
        let should_close = {
            let core = self.core.lock().unwrap();
            core.fresh_child_required && core.active.is_empty() && core.starting.is_empty()
        };
        if should_close {
            self.core.lock().unwrap().fresh_child_required = false;
            self.close_child_gracefully();
        }
    }

    fn stop(self: &Arc<Self>, _store: &NativeStore, mode: Option<&str>) -> EngineResult<Value> {
        let _lifecycle = self.lifecycle.lock().unwrap();
        self.stop_internal(mode)
    }

    fn stop_internal(self: &Arc<Self>, requested_mode: Option<&str>) -> EngineResult<Value> {
        self.stop_with_timeout(requested_mode, ASCENT_STOP_TIMEOUT)
    }

    /// `timeout` is a parameter so the escalation path stays testable without
    /// a ten-second wait; production always passes `ASCENT_STOP_TIMEOUT`.
    fn stop_with_timeout(self: &Arc<Self>, requested_mode: Option<&str>, timeout: Duration) -> EngineResult<Value> {
        if self.child.lock().map(|child| child.is_none()).unwrap_or(true) { return Ok(self.snapshot()); }
        let modes: Vec<String> = match requested_mode {
            Some("video" | "replay") => vec![requested_mode.unwrap().to_owned()],
            _ => vec!["video".into(), "replay".into()],
        };
        let recorder = {
            let core = self.core.lock().unwrap();
            modes.iter().find_map(|mode| core.active.get(mode).cloned().or_else(|| core.starting.get(mode).cloned()))
        };
        let Some(mut recorder) = recorder else { return Ok(self.snapshot()); };
        if recorder.stop_in_flight { return Ok(self.snapshot()); }
        let was_active = self.core.lock().unwrap().active.get(&recorder.mode).is_some_and(|active| active.identifier == recorder.identifier);
        if !was_active {
            let mut core = self.core.lock().unwrap();
            if let Some(starting) = core.starting.get_mut(&recorder.mode) {
                if starting.identifier == recorder.identifier { starting.cancel_requested = true; }
            }
        }
        recorder.stop_in_flight = true;
        {
            let mut core = self.core.lock().unwrap();
            if let Some(active) = core.active.get_mut(&recorder.mode) { active.stop_in_flight = true; }
            if let Some(starting) = core.starting.get_mut(&recorder.mode) { starting.stop_in_flight = true; }
        }
        let stop_event = if recorder.recorder_type == RECORDER_REPLAY { EVENT_REPLAY_STOPPED } else { EVENT_RECORDING_STOPPED };
        match self.request(ASCENT_STOP, recorder.recorder_type, json!({}), &[stop_event], timeout, Some(recorder.identifier), false) {
            Ok(_) => {}
            Err(error) => {
                self.reconcile_stop_failure(&recorder, &error, timeout);
                return Err(error);
            }
        }
        {
            let mut core = self.core.lock().unwrap();
            if was_active { core.active.remove(&recorder.mode); }
            if core.starting.get(&recorder.mode).is_some_and(|starting| starting.identifier == recorder.identifier) {
                core.starting.remove(&recorder.mode);
            }
            if was_active { core.fresh_child_required = true; }
            Self::refresh_capture(&mut core);
        }
        if recorder.mode == "replay" {
            self.publish_instant("idle", None, None);
        } else {
            self.publish();
        }
        Ok(self.snapshot())
    }

    /// A STOP that fails must not leave the recorder in `active` with
    /// `stop_in_flight` set: every later stop would short-circuit there and
    /// report a false success. Drop the recorder, clear the flag, and terminate
    /// a hung child so the next request starts a fresh runtime.
    fn reconcile_stop_failure(self: &Arc<Self>, recorder: &Recorder, error: &EngineError, timeout: Duration) {
        let escalated = error.timeout;
        let message = if escalated {
            format!("Recording stop timed out after {} s; the capture runtime did not acknowledge it and was terminated ({}).",
                timeout.as_secs_f32(), error.message)
        } else {
            format!("Recording stop failed; the recorder was removed from the active session ({}).", error.message)
        };
        diagnostic(&format!("stop-error mode={} id={} recorderType={} timeout={} code={:?} escalated={escalated} message={}",
            recorder.mode, recorder.identifier, recorder.recorder_type, error.timeout, error.code, error.message));
        self.apm.stop(&recorder.session_id);
        {
            let mut core = self.core.lock().unwrap();
            if core.active.get(&recorder.mode).is_some_and(|active| active.identifier == recorder.identifier) {
                core.active.remove(&recorder.mode);
            }
            if core.starting.get(&recorder.mode).is_some_and(|starting| starting.identifier == recorder.identifier) {
                core.starting.remove(&recorder.mode);
            }
            if let Some(active) = core.active.get_mut(&recorder.mode) { active.stop_in_flight = false; }
            if let Some(starting) = core.starting.get_mut(&recorder.mode) { starting.stop_in_flight = false; }
            core.state.error = Some(message.clone());
            Self::refresh_capture(&mut core);
        }
        if escalated {
            self.kill_child();
            let mut core = self.core.lock().unwrap();
            // The shared child is gone, so no other recorder can still be live.
            // handle_exit() cannot do this cleanup: kill_child() already took
            // the handle, and its reader threads return early when it is None.
            core.active.clear();
            core.starting.clear();
            core.replay_capture = None;
            core.replay_capture_ready_at = 0;
            core.machine_info_ready = false;
            core.fresh_child_required = false;
            core.state.available = false;
            core.state.error = Some(message);
            Self::refresh_capture(&mut core);
        }
        self.publish();
    }

    fn stop_replay_clip(self: &Arc<Self>, identifier: u64) -> EngineResult<Value> {
        self.request(ASCENT_STOP_REPLAY_CAPTURE, RECORDER_REPLAY, json!({}),
            &[EVENT_REPLAY_CAPTURE_VIDEO_READY], Duration::from_secs(10), Some(identifier), false)
    }

    fn recover_replay_capture(self: &Arc<Self>) -> bool {
        let capture = self.core.lock().unwrap().replay_capture.clone();
        let Some(capture) = capture else { return true; };
        if capture.phase == "ready" {
            self.core.lock().unwrap().replay_capture = None;
            return true;
        }
        match self.stop_replay_clip(capture.buffer_identifier) {
            Ok(_) => { self.core.lock().unwrap().replay_capture = None; true }
            Err(error) if replay_capture_not_ready(&error.message) => {
                self.core.lock().unwrap().replay_capture = None;
                true
            }
            Err(error) => {
                let mut core = self.core.lock().unwrap();
                if let Some(capture) = core.replay_capture.as_mut() { capture.phase = "unknown".into(); }
                core.state.error = Some(format!("Replay clip recovery failed: {}", error.message));
                drop(core);
                self.publish();
                false
            }
        }
    }

    fn save_replay_clip(self: &Arc<Self>, store: &NativeStore, path: &str, head_duration: i64, thumbnail_folder: &str) -> EngineResult<Value> {
        let _lifecycle = self.lifecycle.lock().unwrap();
        if self.core.lock().unwrap().replay_save_in_flight {
            return Err(EngineError::message("Instant Replay is already being saved"));
        }
        self.core.lock().unwrap().replay_save_in_flight = true;
        self.apply_cached_settings(&super::services::recording_settings(store).unwrap_or_else(|_| json!({})));
        let result = self.save_replay_internal(store, path, head_duration, thumbnail_folder, 0);
        self.core.lock().unwrap().replay_save_in_flight = false;
        result
    }

    fn save_replay_internal(self: &Arc<Self>, store: &NativeStore, path: &str, duration: i64, thumbnail_folder: &str, recovery_attempt: u32) -> EngineResult<Value> {
        let mut active = self.core.lock().unwrap().active.get("replay").cloned();
        let fail = |message: String| -> EngineError {
            self.publish_instant("error", Some(&message), None);
            EngineError::message(message)
        };
        let Some(recorder) = active.clone() else {
            return Err(fail("Start Instant Replay before saving a moment".into()));
        };
        if recorder.recorder_type != RECORDER_REPLAY { return Err(fail("Start Instant Replay before saving a moment".into())); }
        if duration <= 0 { return Err(fail("Instant Replay duration must be greater than zero".into())); }
        let has_capture = self.core.lock().unwrap().replay_capture.is_some();
        if has_capture && !self.recover_replay_capture() {
            if !self.restart_replay_buffer_after_failure(store, None) {
                return Err(fail("An Instant Replay save is still being finalized; stop and restart Instant Replay before trying again".into()));
            }
            active = self.core.lock().unwrap().active.get("replay").cloned();
            if active.is_none() { return Err(fail("Instant Replay restarted, but its buffer is not active yet".into())); }
        }
        let Some(active) = active else { return Err(fail("Instant Replay is not active".into())); };
        let buffer_identifier = active.identifier;
        let capture_identifier = self.next_identifier.fetch_add(1, Ordering::SeqCst);
        let initial_existed = usable_file(Path::new(path));
        let native_path = format!("{path}.arc-native-{capture_identifier}.mp4");
        self.publish_instant("saving", None, None);
        {
            let mut core = self.core.lock().unwrap();
            core.replay_capture = Some(ReplayCapture { buffer_identifier, capture_identifier, phase: "starting".into() });
        }
        let result = (|| -> EngineResult<Value> {
            let capture_duration = replay_capture_duration(duration, active.settings.get("replayLengthSec"));
            self.start_replay_capture_with_retry(&native_path, capture_duration, thumbnail_folder, buffer_identifier, capture_identifier)?;
            std::thread::sleep(Duration::from_millis(REPLAY_CAPTURE_START_SETTLE_MS));
            let response = self.stop_replay_clip(buffer_identifier)?;
            let source = resolve_replay_source(&response, &native_path, path, initial_existed);
            let bounded = self.enforce_duration_with_recovery(store, &source, duration, path)?;
            {
                let mut core = self.core.lock().unwrap();
                core.replay_capture = None;
            }
            if source != bounded { let _ = std::fs::remove_file(&source); }
            self.publish_instant("ready", None, Some(&bounded));
            let refreshed = self.core.lock().unwrap().active.get("replay").cloned();
            Ok(replay_ready_payload(&response, refreshed.as_ref().or(Some(&active)), &bounded, thumbnail_folder, duration, &self.apm))
        })();
        match result {
            Ok(value) => Ok(value),
            Err(error) => {
                let source = resolve_replay_source(&json!({}), &native_path, path, initial_existed);
                let completed = wait_for_file(Path::new(&source), REPLAY_FILE_WAIT_MS as u64);
                let capture = self.core.lock().unwrap().replay_capture.clone();
                if completed && capture.as_ref().is_some_and(|capture| capture.buffer_identifier == buffer_identifier && matches!(capture.phase.as_str(), "capturing" | "ready")) {
                    if let Ok(bounded) = self.enforce_duration_with_recovery(store, &source, duration, path) {
                        self.core.lock().unwrap().replay_capture = None;
                        self.publish_instant("ready", None, Some(&bounded));
                        let refreshed = self.core.lock().unwrap().active.get("replay").cloned();
                        return Ok(replay_ready_payload(&json!({"event":EVENT_REPLAY_CAPTURE_VIDEO_READY,"identifier":buffer_identifier}),
                            refreshed.as_ref().or(Some(&active)), &bounded, thumbnail_folder, duration, &self.apm));
                    }
                }
                if recovery_attempt == 0 && replay_capture_not_ready(&error.message) && active.settings.is_object() {
                    if self.restart_replay_buffer_after_failure(store, Some(&active.settings)) {
                        let _ = std::fs::remove_file(&native_path);
                        return self.save_replay_internal(store, path, duration, thumbnail_folder, recovery_attempt + 1);
                    }
                }
                if capture.as_ref().is_some_and(|capture| capture.buffer_identifier == buffer_identifier) {
                    if !self.recover_replay_capture() { let _ = self.restart_replay_buffer_after_failure(store, Some(&active.settings)); }
                } else {
                    self.core.lock().unwrap().replay_capture = None;
                }
                for candidate in [&native_path, &source] {
                    if candidate != path { let _ = std::fs::remove_file(candidate); }
                }
                if path != source { let _ = std::fs::remove_file(path); }
                Err(fail(error.message))
            }
        }
    }

    fn start_replay_capture_with_retry(self: &Arc<Self>, path: &str, duration: i64, thumbnail_folder: &str,
        buffer_identifier: u64, capture_identifier: u64) -> EngineResult<()> {
        let deadline = Instant::now() + Duration::from_millis(REPLAY_CAPTURE_RETRY_MS);
        loop {
            {
                let mut core = self.core.lock().unwrap();
                core.replay_capture = Some(ReplayCapture { buffer_identifier, capture_identifier, phase: "starting".into() });
            }
            let recent = {
                let core = self.core.lock().unwrap();
                core.replay_capture_ready_at > 0 && now_ms() - core.replay_capture_ready_at <= REPLAY_CAPTURE_RETRY_MS as i64
            };
            let timeout = if recent { Duration::from_secs(3) } else { Duration::from_secs(10) };
            match self.request(ASCENT_START_REPLAY_CAPTURE, RECORDER_REPLAY, json!({
                "path": path,
                "head_duration": duration,
                "thumbnail_folder": thumbnail_folder,
            }), &[EVENT_REPLAY_CAPTURE_VIDEO_STARTED], timeout, Some(capture_identifier), false) {
                Ok(_) => {
                    if let Some(capture) = self.core.lock().unwrap().replay_capture.as_mut() { capture.phase = "capturing".into(); }
                    self.core.lock().unwrap().replay_capture_ready_at = 0;
                    return Ok(());
                }
                Err(error) => {
                    let transient = replay_capture_already_active(&error.message)
                        || replay_capture_not_ready(&error.message)
                        || (error.timeout && recent);
                    if !transient || Instant::now() >= deadline { return Err(error); }
                    if replay_capture_already_active(&error.message) { let _ = self.stop_replay_clip(buffer_identifier); }
                    self.core.lock().unwrap().replay_capture = None;
                    std::thread::sleep(Duration::from_millis(REPLAY_CAPTURE_RETRY_DELAY_MS));
                }
            }
        }
    }

    fn restart_replay_buffer_after_failure(self: &Arc<Self>, store: &NativeStore, settings_override: Option<&Value>) -> bool {
        let replay = self.core.lock().unwrap().active.get("replay").cloned();
        let settings = replay.as_ref().map(|recorder| recorder.settings.clone()).or_else(|| settings_override.cloned());
        let Some(settings) = settings else { return false; };
        let stop_error = self.stop_internal_quiet(Some("replay"));
        if let Err(error) = stop_error {
            let video_active = {
                let core = self.core.lock().unwrap();
                core.active.contains_key("video") || core.starting.contains_key("video")
            };
            if video_active {
                let mut core = self.core.lock().unwrap();
                core.state.error = Some(format!("Replay capture recovery could not stop the shared runtime: {error}"));
                drop(core);
                self.publish();
                return false;
            }
            self.kill_child();
            let mut core = self.core.lock().unwrap();
            core.active.remove("replay");
            core.starting.remove("replay");
            core.replay_capture = None;
            core.replay_capture_ready_at = 0;
            core.fresh_child_required = false;
            core.machine_info_ready = false;
            Self::refresh_capture(&mut core);
            drop(core);
        }
        self.core.lock().unwrap().replay_capture = None;
        self.core.lock().unwrap().replay_capture_ready_at = 0;
        match self.start_internal(store, &settings, "replay") {
            Ok(_) => true,
            Err(error) => {
                let mut core = self.core.lock().unwrap();
                core.state.error = Some(format!("Instant Replay could not restart after capture finalization failed: {}", error.message));
                drop(core);
                self.publish();
                false
            }
        }
    }

    fn stop_internal_quiet(self: &Arc<Self>, mode: Option<&str>) -> Result<Value, String> {
        self.stop_internal(mode).map_err(|error| error.message)
    }

    fn enforce_duration_with_recovery(self: &Arc<Self>, store: &NativeStore, source: &str, duration: i64, destination: &str) -> EngineResult<String> {
        let deadline = Instant::now() + Duration::from_millis(REPLAY_TRIM_RETRY_MS);
        loop {
            if !wait_for_file(Path::new(source), REPLAY_FILE_WAIT_MS as u64) {
                if Instant::now() >= deadline { break; }
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
            match trim_to_duration(store, Path::new(source), duration, Path::new(destination)) {
                Ok(result) => return Ok(result.path),
                Err(error) => {
                    if Instant::now() >= deadline { return Err(EngineError::message(error)); }
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        }
        Err(EngineError::message("Replay clip could not be limited to the requested duration"))
    }

    fn shutdown_if_idle(self: &Arc<Self>, _store: &NativeStore) -> EngineResult<Value> {
        let _lifecycle = self.lifecycle.lock().unwrap();
        if self.demand.load(Ordering::Acquire) > 0 { return Ok(self.snapshot()); }
        let should_close = {
            let core = self.core.lock().unwrap();
            core.active.is_empty() && core.starting.is_empty() && core.replay_capture.is_none() && !core.replay_save_in_flight
                && (core.state.available || core.state.probe_complete || !core.state.encoders.is_empty())
        };
        if !should_close { return Ok(self.snapshot()); }
        self.close_child_gracefully();
        {
            let mut core = self.core.lock().unwrap();
            core.state.available = false;
            core.state.encoders.clear();
            core.state.audio_inputs.clear();
            core.state.audio_outputs.clear();
            core.state.probe_complete = false;
            core.state.instant_replay_save = replay_save_state("idle", None, None, None);
            core.state.error = Some(IDLE_MESSAGE.into());
            core.machine_info_ready = false;
            core.fresh_child_required = false;
            core.replay_capture = None;
            core.replay_capture_ready_at = 0;
            Self::refresh_capture(&mut core);
        }
        self.publish();
        Ok(self.snapshot())
    }

    fn shutdown(self: &Arc<Self>, _store: &NativeStore) -> EngineResult<Value> {
        let _lifecycle = self.lifecycle.lock().unwrap();
        {
            let mut core = self.core.lock().unwrap();
            core.disposed = true;
        }
        if self.child.lock().map(|child| child.is_some()).unwrap_or(false) {
            let _ = self.stop_internal(None);
            self.close_child_gracefully();
        }
        self.reject_pending(EngineError::message("Ascent engine shut down"));
        Ok(self.snapshot())
    }

    fn close_child_gracefully(self: &Arc<Self>) {
        if self.child.lock().map(|child| child.is_none()).unwrap_or(true) { return; }
        self.core.lock().unwrap().retiring = true;
        let identifier = self.next_identifier.fetch_add(1, Ordering::SeqCst);
        let payload = json!({"cmd":ASCENT_SHUTDOWN,"identifier":identifier,"recorder_type":RECORDER_VIDEO});
        if let Ok(mut serialized) = serde_json::to_vec(&payload) {
            serialized.push(b'\n');
            if let Ok(mut stdin) = self.stdin.lock() {
                if let Some(stdin) = stdin.as_mut() { let _ = stdin.write_all(&serialized).and_then(|_| stdin.flush()); }
            }
        }
        let deadline = Instant::now() + Duration::from_millis(1_500);
        loop {
            let status = self.child.lock().unwrap().as_mut().and_then(|child| child.try_wait().ok().flatten());
            if status.is_some() || Instant::now() >= deadline { break; }
            std::thread::sleep(Duration::from_millis(25));
        }
        self.kill_child();
        {
            let mut core = self.core.lock().unwrap();
            core.machine_info_ready = false;
            core.retiring = false;
        }
        self.reject_pending(EngineError::message("Ascent process restarted"));
    }
}

// Restart keeps the caller's store so encoder demotion and settings remain
// bound to the same fixed native root.

/// Line splitter for child stderr. The unterminated remainder is capped so a
/// single enormous diagnostic line cannot grow the buffer without limit; bytes
/// past the cap are dropped until the line's newline arrives, so later lines
/// still parse. Normal lines are split exactly as before.
#[derive(Default)]
struct StderrBuffer {
    /// Unterminated text; never larger than `STDERR_MAX_REMAINDER_BYTES` after
    /// a push.
    text: String,
    /// The remainder overflowed and the rest of that line is being dropped.
    truncated: bool,
}

impl StderrBuffer {
    fn push(&mut self, chunk: &str) -> Vec<String> {
        let mut output = Vec::new();
        let mut chunk = chunk;
        if self.truncated {
            let Some(newline) = chunk.find('\n') else { return output };
            self.truncated = false;
            if !self.text.is_empty() { output.push(std::mem::take(&mut self.text)); }
            chunk = &chunk[newline + 1..];
        }
        self.text.push_str(chunk);
        let Some(newline) = self.text.rfind('\n') else {
            self.cap();
            return output;
        };
        let complete: String = self.text.drain(..=newline).collect();
        self.cap();
        output.extend(complete[..complete.len() - 1].split('\n').map(str::to_owned));
        output
    }

    fn finish(&mut self) -> String { std::mem::take(&mut self.text) }

    /// Keep the head of a runaway line and remember to discard its tail.
    fn cap(&mut self) {
        if self.text.len() <= STDERR_MAX_REMAINDER_BYTES { return; }
        let mut cut = STDERR_MAX_REMAINDER_BYTES;
        while cut > 0 && !self.text.is_char_boundary(cut) { cut -= 1; }
        self.text.truncate(cut);
        self.truncated = true;
    }
}

#[derive(Default)]
struct Utf8Stream { pending: Vec<u8> }
impl Utf8Stream {
    fn push(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        match std::str::from_utf8(&self.pending) {
            Ok(text) => { let text = text.to_owned(); self.pending.clear(); text }
            Err(error) => {
                let valid = error.valid_up_to();
                let text = String::from_utf8_lossy(&self.pending[..valid]).into_owned();
                self.pending.drain(..valid);
                if error.error_len().is_some() {
                    self.pending.remove(0);
                    let extra = String::from_utf8_lossy(&self.pending).into_owned();
                    self.pending.clear();
                    return format!("{text}{extra}");
                }
                text
            }
        }
    }
}

pub fn filter_recording_stderr(text: &str) -> String {
    text.split(['\r', '\n']).map(str::trim)
        .filter(|line| !line.is_empty() && !line.to_ascii_lowercase().contains("qavg") && !line.to_ascii_lowercase().contains("frames left in the queue on closing"))
        .collect::<Vec<_>>().join("\n")
}

/// Append one filtered stderr line to the bounded tail: whitespace is
/// collapsed to a single line and only the last STDERR_TAIL_MAX_CHARS remain.
fn append_stderr_tail(tail: &str, line: &str) -> String {
    let normalized = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() { return tail.to_owned(); }
    let combined = if tail.is_empty() { normalized } else { format!("{tail} {normalized}") };
    let chars: Vec<char> = combined.chars().collect();
    if chars.len() <= STDERR_TAIL_MAX_CHARS { combined }
    else { chars[chars.len() - STDERR_TAIL_MAX_CHARS..].iter().collect() }
}

fn stderr_tail_for_log(tail: &str) -> String {
    let normalized = tail.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = normalized.chars().collect();
    if chars.len() <= STDERR_TAIL_MAX_CHARS { normalized }
    else { chars[chars.len() - STDERR_TAIL_MAX_CHARS..].iter().collect() }
}

fn is_generic_engine_desc(desc: &str) -> bool {
    let normalized = desc.trim().to_ascii_lowercase();
    normalized.is_empty() || matches!(normalized.as_str(),
        "error" | "failed" | "failure" | "command failed" | "ascent command failed"
        | "recording failed" | "recording engine command failed" | "engine error"
        | "unknown" | "unknown error")
}

/// REQ-R5: a generic/empty engine desc surfaces the numeric code; a specific
/// desc is preserved verbatim.
fn engine_error_message(desc: Option<&str>, code: Option<i64>) -> String {
    match desc {
        Some(value) if !is_generic_engine_desc(value) => value.to_owned(),
        _ => match code {
            Some(code) => format!("Recording failed (engine error {code})"),
            None => "Recording failed (engine error)".into(),
        },
    }
}

fn unresolved_luid_message(requested: &str) -> String {
    format!("Encoder selection '{requested}' could not be resolved to a DXGI adapter LUID for the selected GPU. Try Automatic instead, or select another GPU.")
}

fn normalize_audio_devices(value: Option<&Value>) -> Vec<Value> {
    let Some(items) = value.and_then(Value::as_array) else { return Vec::new() };
    items.iter().enumerate().filter_map(|(index, item)| {
        let object = item.as_object().cloned().unwrap_or_default();
        let pair = if object.len() == 1 && !object.contains_key("device_id") && !object.contains_key("deviceId") && !object.contains_key("id") && !object.contains_key("name") {
            object.iter().next().map(|(key, value)| (key.clone(), value.clone()))
        } else { None };
        let raw = object.get("device_id").or_else(|| object.get("id")).or_else(|| object.get("deviceId"))
            .and_then(Value::as_str).map(str::to_owned)
            .or_else(|| pair.as_ref().and_then(|(_, value)| value.as_str()).map(str::to_owned))
            .or_else(|| item.as_str().map(str::to_owned)).unwrap_or_default();
        let device_id = if raw.eq_ignore_ascii_case("default") { String::new() } else { raw.chars().take(512).collect() };
        let name: String = if !device_id.is_empty() {
            object.get("name").or_else(|| object.get("description")).and_then(Value::as_str)
                .map(str::to_owned).or_else(|| pair.as_ref().map(|(key, _)| key.clone()))
                .unwrap_or_else(|| format!("Audio device {}", index + 1)).chars().take(512).collect()
        } else { "Default device".into() };
        Some(json!({"id": if device_id.is_empty() { format!("audio-default-{index}") } else { device_id.clone() }, "deviceId": device_id, "name": name}))
    }).filter(|item| item["deviceId"].as_str().is_some_and(|value| !value.is_empty()) || item["name"].as_str() != Some("")).collect()
}

fn json_u64(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_f64().filter(|value| value.is_finite() && *value >= 0.0 && *value <= u32::MAX as f64).map(|value| value as u64))
}

fn capture_sources(settings: &Value) -> Value {
    let source = settings.get("captureSource").cloned().unwrap_or_else(|| json!({}));
    let cursor = settings.get("showCursor").and_then(Value::as_bool) == Some(true);
    let window_handle = source.get("windowHandle").and_then(json_u64).unwrap_or(0);
    if source.get("type").and_then(Value::as_str) == Some("window") && window_handle > 0 {
        return json!({
            "monitor": {"enable":false,"force":false,"cursor":cursor,"monitor_handle":0},
            "window_capture": {"enable":true,"force":true,"cursor":cursor,"window_handle":window_handle},
        });
    }
    let monitor = source.get("monitorHandle").and_then(json_u64).unwrap_or(0);
    json!({"monitor":{"enable":true,"force":false,"cursor":cursor,"monitor_handle":monitor}})
}

fn color_settings(settings: &Value) -> Value {
    let mode = settings.get("captureColorMode").and_then(Value::as_str).unwrap_or("auto");
    let hdr = mode == "hdr" || (mode != "sdr" && settings.get("captureHdr").and_then(Value::as_bool) == Some(true));
    if hdr { json!({"color_format":"P010","color_space":"Rec2100PQ"}) }
    else { json!({"color_format":"NV12","color_space":"Rec709"}) }
}

fn encoder_profile(encoder: &str) -> &'static str {
    if encoder.contains("qsv11_v2") || encoder.contains("qsv11_soft_v2") || encoder.contains("qsv_vpl_h264") || encoder.contains("qsv11_vpl_h264") { "high" } else { "main" }
}

pub fn build_start_payload(settings: &Value, output_path: &str, recorder_type: u64) -> Value {
    let capture_width = settings.get("captureWidth").or_else(|| settings.get("baseWidth")).and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0).map(|value| value.round().max(2.0)).unwrap_or(1920.0);
    let capture_height = settings.get("captureHeight").or_else(|| settings.get("baseHeight")).and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0).map(|value| value.round().max(2.0)).unwrap_or(1080.0);
    let resolution = settings.get("resolution").and_then(Value::as_str).unwrap_or("1080p");
    let output = contract::recording_output_dimensions(resolution, Some(&json!(capture_width)), Some(&json!(capture_height)));
    let encoder = settings.get("runtimeEncoderId").and_then(Value::as_str)
        .or_else(|| settings.get("encoderId").and_then(Value::as_str)).unwrap_or("obs_qsv11_av1");
    let selection = parse_encoder_selection(settings.get("encoderId").and_then(Value::as_str).unwrap_or("automatic")).ok().flatten();
    let runtime_target = normalized_target(settings.get("runtimeAdapterTarget"));
    let target = normalized_target(settings.get("encoderTarget")).or_else(|| selection.and_then(|value| value.target));
    // D-R2: never send a {device_key,bdf}-only adapter_target. Only a
    // resolved, normalized DXGI LUID is emitted; without one the key is
    // omitted entirely (automatic target-less start). Explicit selections
    // without a LUID fail before START in start_internal.
    let adapter_payload = runtime_target.as_ref().and_then(|value| value.get("luid"))
        .and_then(|value| contract::normalize_dxgi_luid(Some(value)))
        .or_else(|| target.as_ref().and_then(|value| value.get("luid")).and_then(|value| contract::normalize_dxgi_luid(Some(value))))
        .map(|luid| json!({"luid": luid}));
    let rate = settings.get("rateControl").and_then(Value::as_str).unwrap_or("CBR");
    let h264 = encoder.contains("qsv11_v2") || encoder.contains("qsv11_soft_v2") || encoder.contains("qsv_vpl_h264") || encoder.contains("qsv11_vpl_h264");
    let quality = settings.get("rateControlQuality").and_then(Value::as_f64).unwrap_or(23.0);
    let plugin_encoder = encoder.starts_with("obs_qsv_vpl_") || encoder.starts_with("obs_qsv11_vpl_");
    // Intel QSV encoder tuning (null = Auto). Untouched settings keep the
    // established per-codec defaults byte-identically. Plugin TU labels are
    // the bundled obs-qsvonevpl.dll vocabulary (TU1 (Veryslow) .. TU7
    // (Veryfast); same strings in its en-US.ini locale). The built-in QSV
    // path uses the obs-qsv11 preset words quality/balanced/speed (all three
    // present in obs-qsv11.dll beside target_usage), where "quality" is TU1.
    let keyframe_interval_sec = settings.get("keyframeIntervalSec").and_then(Value::as_f64)
        .filter(|value| value.fract() == 0.0 && matches!(*value, 1.0 | 2.0 | 4.0 | 6.0));
    let explicit_bframes = settings.get("bFrames").and_then(Value::as_f64)
        .filter(|value| value.fract() == 0.0 && matches!(*value, 0.0 | 1.0 | 2.0 | 3.0));
    let target_usage_setting = settings.get("targetUsage").and_then(Value::as_str)
        .filter(|value| matches!(*value, "quality" | "balanced" | "speed"));
    let keyint_sec = keyframe_interval_sec.map(|value| value as i64).unwrap_or(if h264 { 1 } else { 2 });
    let mut video_encoder = if plugin_encoder {
        // obs-qsvonevpl uses its own target-usage vocabulary and oneVPL option
        // names; the OBS-style preset/latency keys are ignored by that plugin.
        // Its B-frames equivalent is gop_ref_dist = bframes + 1 (0->1, 3->4).
        let plugin_target_usage = match target_usage_setting {
            Some("quality") => "TU1 (Veryslow)",
            Some("speed") => "TU7 (Veryfast)",
            _ => "TU4 (Balanced)",
        };
        let gop_ref_dist = explicit_bframes.map(|value| value as i64 + 1).unwrap_or(if h264 { 1 } else { 4 });
        json!({
            "id": encoder,
            "target_usage": plugin_target_usage,
            "rate_control": rate,
            "profile": encoder_profile(encoder),
            "keyint_sec": keyint_sec,
            "gop_ref_dist": gop_ref_dist,
            "async_depth": 4,
            "low_power": "ON",
        })
    } else {
        let preset = target_usage_setting.unwrap_or("quality");
        json!({
            "id": encoder,
            "preset": preset,
            "target_usage": preset,
            "rate_control": rate,
            "cbr": rate == "CBR",
            "profile": encoder_profile(encoder),
            "keyint_sec": keyint_sec,
            "latency": "normal",
            "bframes": explicit_bframes.map(|value| value as i64).unwrap_or(if h264 { 0 } else { 3 }),
            "enhancements": true,
        })
    };
    if rate == "CBR" || rate == "VBR" {
        video_encoder["bitrate"] = settings.get("bitrateKbps").cloned().unwrap_or(json!(8000));
        video_encoder["max_bitrate"] = if rate == "CBR" { settings.get("bitrateKbps").cloned().unwrap_or(json!(8000)) }
            else { settings.get("maxBitrateKbps").cloned().unwrap_or(json!(8000)) };
    }
    if rate == "CQP" { video_encoder["cqp"] = json!(quality.min(if encoder.contains("av1") { 63.0 } else { 51.0 })); }
    if rate == "ICQ" { video_encoder["icq_quality"] = json!(quality.min(51.0)); }
    if let Some(payload) = adapter_payload.clone() { video_encoder["adapter_target"] = payload.clone(); }
    let mut video_settings = json!({
        "fps": settings.get("fps").cloned().unwrap_or(json!(60)),
        "base_width": capture_width,
        "base_height": capture_height,
        "output_width": output["width"],
        "output_height": output["height"],
        "extra_options": color_settings(settings),
        "video_encoder": video_encoder,
    });
    if let Some(payload) = adapter_payload { video_settings["adapter_target"] = payload; }
    let mut payload = json!({
        "sources": capture_sources(settings),
        "video_settings": video_settings,
        "audio_settings": build_audio_settings(settings),
    });
    if recorder_type == RECORDER_VIDEO {
        payload["file_output"] = json!({"filename":output_path,"format":"mp4","max_file_size_bytes":0,"enbale_on_demand_spilt_video":false,"include_full_video":true});
    } else {
        let replay = settings.get("replayLengthSec").and_then(Value::as_f64).map(|value| value.ceil().max(1.0) + 1.0)
            .unwrap_or(31.0);
        payload["replay"] = json!({"max_time_sec": replay});
    }
    payload
}

pub fn build_audio_settings(settings: &Value) -> Value {
    let audio = contract::normalize_recording_audio_settings(settings.get("audio"));
    let microphone = &audio["microphone"];
    let system = &audio["system"];
    let input_id = microphone.get("deviceId").and_then(Value::as_str).filter(|value| !value.trim().is_empty()).unwrap_or("default");
    let output_id = system.get("deviceId").and_then(Value::as_str).filter(|value| !value.trim().is_empty()).unwrap_or("default");
    let custom = audio.get("sourceMode").and_then(Value::as_str) == Some("custom");
    let output_enabled = system.get("enabled").and_then(Value::as_bool) == Some(true) && !custom;
    let percent = |value: Option<&Value>| -> i64 { ((value.and_then(Value::as_f64).unwrap_or(0.0).clamp(0.0, 1.0)) * 100.0).round() as i64 };
    let input_volume = percent(microphone.get("volume"));
    let output_volume = percent(system.get("volume"));
    json!({
        "sample_rate": 48000,
        "mono": false,
        "input": {"type":"wasapi_input_capture","device_id":input_id,"enable":microphone.get("enabled").and_then(Value::as_bool).unwrap_or(false),"volume":input_volume,"mono":microphone.get("mono").and_then(Value::as_bool).unwrap_or(false)},
        "output": {"type":"wasapi_output_capture","device_id":output_id,"enable":output_enabled,"volume":output_volume,"mono":false},
        "extra_options": {
            "sample_rate": 48000,
            "source_mode": audio.get("sourceMode").cloned().unwrap_or_else(|| json!("system")),
            "audio_sources": [
                {"type":1,"device_id":input_id,"name":"input_mic","enable":microphone.get("enabled").and_then(Value::as_bool).unwrap_or(false),"volume":input_volume,"mono":microphone.get("mono").and_then(Value::as_bool).unwrap_or(false),"use_device_timing":false,"tracks":5},
                {"type":0,"device_id":output_id,"name":"output_game","enable":output_enabled,"volume":output_volume,"mono":false,"use_device_timing":true,"tracks":3},
            ],
            "audio_capture_process2": audio.get("customProcesses").and_then(Value::as_array).cloned().unwrap_or_default().into_iter().map(|process| json!({
                "process_name": process,
                "enable": custom,
                "volume": output_volume,
                "mono": false,
                "tracks": 3,
            })).collect::<Vec<_>>(),
        },
    })
}

fn capture_selection(settings: &Value) -> Value {
    let target = contract::normalize_recording_capture_target(settings.get("captureTarget"));
    let targets = super::capture_targets::capture_targets().unwrap_or_else(|_| json!({"displays":[],"windows":[]}));
    let displays = targets.get("displays").and_then(Value::as_array).cloned().unwrap_or_default();
    let windows = targets.get("windows").and_then(Value::as_array).cloned().unwrap_or_default();
    if target["type"] == "window" {
        let handle = target["windowHandle"].as_f64().filter(|value| value.is_finite() && *value >= 0.0).map(|value| value as u64).unwrap_or(0);
        if let Some(window) = windows.iter().find(|window| window["handle"].as_u64() == Some(handle) && window_identity_matches(window, &target)) {
            return json!({
                "captureTarget": target,
                "captureWidth": window["width"],
                "captureHeight": window["height"],
                "captureSource": {"type":"window","windowHandle":handle},
                "captureHdr": false,
            });
        }
    }
    let display = if target["displayId"].as_str() == Some("primary") {
        displays.iter().find(|display| display["primary"].as_bool() == Some(true)).or_else(|| displays.first())
    } else {
        displays.iter().find(|display| display["id"] == target["displayId"])
    };
    if let Some(display) = display {
        return json!({
            "captureTarget": {"type":"display","displayId":display["id"],"windowHandle":0,"processName":"","executablePath":"","windowTitle":"","windowClass":""},
            "captureWidth": display["width"],
            "captureHeight": display["height"],
            "captureSource": {"type":"display","monitorHandle":display["handle"]},
            "captureHdr": display["hdr"].as_bool() == Some(true),
        });
    }
    json!({
        "captureTarget": {"type":"display","displayId":"primary","windowHandle":0,"processName":"","executablePath":"","windowTitle":"","windowClass":""},
        "captureWidth": 1920,
        "captureHeight": 1080,
        "captureSource": {"type":"display","monitorHandle":0},
        "captureHdr": false,
    })
}

fn window_identity_matches(window: &Value, target: &Value) -> bool {
    let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).unwrap_or("").trim().to_ascii_lowercase();
    let path = |value: &Value, key: &str| text(value, key).replace('/', "\\");
    let has_identity = !text(target, "executablePath").is_empty() || !text(target, "processName").is_empty();
    if has_identity {
        if !target["executablePath"].as_str().unwrap_or("").is_empty() && !window["executablePath"].as_str().unwrap_or("").is_empty() {
            if path(target, "executablePath") != path(window, "executablePath") { return false; }
        } else if !text(target, "processName").is_empty() && text(target, "processName") != text(window, "processName") {
            return false;
        }
    } else if text(target, "windowTitle").is_empty() || text(target, "windowTitle") != text(window, "title") {
        return false;
    }
    text(target, "windowClass").is_empty() || text(window, "windowClass").is_empty() || text(target, "windowClass") == text(window, "windowClass")
}

#[derive(Clone)]
struct EncoderSelection { codec: String, target: Option<Value> }

fn parse_encoder_selection(value: &str) -> EngineResult<Option<EncoderSelection>> {
    let Some(encoded) = value.strip_prefix(SELECTION_PREFIX) else { return Ok(None) };
    let parsed: Value = (|| {
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded.trim_end_matches('=')).ok()?;
        serde_json::from_slice(&bytes).ok()
    })().or_else(|| {
        percent_decode(encoded).and_then(|text| serde_json::from_str(&text).ok())
    }).ok_or_else(|| EngineError::message(format!("Encoder selection '{value}' is malformed or does not contain a stable physical adapter target.")))?;
    let codec = parsed.get("codec").or_else(|| parsed.get("c")).and_then(Value::as_str)
        .ok_or_else(|| EngineError::message(format!("Encoder selection '{value}' is malformed or does not contain a stable physical adapter target.")))?;
    if !QSV_PREFERENCE.contains(&codec) {
        return Err(EngineError::message(format!("Encoder selection '{value}' is malformed or does not contain a stable physical adapter target.")));
    }
    let compact = json!({
        "deviceKey": parsed.get("k").filter(|value| value.is_string()),
        "bdf": parsed.get("b").filter(|value| value.is_array()),
        "luid": parsed.get("l").cloned().unwrap_or(Value::Null),
    });
    let target = normalized_target(Some(parsed.get("target").filter(|value| !value.is_null()).unwrap_or(&compact)))
        .ok_or_else(|| EngineError::message(format!("Encoder selection '{value}' is malformed or does not contain a stable physical adapter target.")))?;
    Ok(Some(EncoderSelection { codec: codec.to_owned(), target: Some(target) }))
}

fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut output = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() { return None; }
            let high = (bytes[index + 1] as char).to_digit(16)?;
            let low = (bytes[index + 2] as char).to_digit(16)?;
            output.push((high * 16 + low) as u8);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(output).ok()
}

fn normalized_target(value: Option<&Value>) -> Option<Value> {
    let value = value?;
    if !value.is_object() && !value.is_array() { return None; }
    let key = value.get("deviceKey").or_else(|| value.get("device_key")).or_else(|| value.get("k"))
        .and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty());
    let bdf_raw = value.get("bdf").or_else(|| value.get("b"));
    let bdf = if let Some(array) = bdf_raw.and_then(Value::as_array) {
        Some(json!({"domain":array.first().and_then(Value::as_u64).unwrap_or(0),"bus":array.get(1).and_then(Value::as_u64),"device":array.get(2).and_then(Value::as_u64),"function":array.get(3).and_then(Value::as_u64)}))
    } else if let Some(object) = bdf_raw.filter(|value| value.is_object()) {
        Some(json!({"domain":object.get("domain").and_then(Value::as_u64).unwrap_or(0),"bus":object.get("bus").and_then(Value::as_u64),"device":object.get("device").and_then(Value::as_u64),"function":object.get("function").or_else(|| object.get("func")).and_then(Value::as_u64).unwrap_or(0)}))
    } else { None };
    let os_controller_luid = value.get("osController").and_then(|controller| controller.get("luid"));
    let luid_keys = ["luid", "adapterLuid", "adapter_luid", "utilizationLuid", "l", "osLuid"];
    // O-2: normalize per key in precedence order so a malformed earlier key
    // never shadows a valid later one (osController.luid is last).
    let luid = luid_keys.iter().find_map(|name| {
        value.get(*name).and_then(|raw| contract::normalize_dxgi_luid(Some(raw)))
    }).or_else(|| os_controller_luid.and_then(|raw| contract::normalize_dxgi_luid(Some(raw))));
    if key.is_none() && bdf.is_none() && luid.is_none() { return None; }
    let mut output = Map::new();
    if let Some(key) = key { output.insert("deviceKey".into(), json!(key)); }
    if let Some(bdf) = bdf { output.insert("bdf".into(), bdf); }
    if let Some(luid) = luid { output.insert("luid".into(), json!(luid)); }
    Some(Value::Object(output))
}

fn encoder_adapter_target(encoder: &Value) -> Option<Value> {
    normalized_target(encoder.get("adapter_target").or_else(|| encoder.get("adapterTarget")).or_else(|| encoder.get("target")))
        .or_else(|| normalized_target(Some(encoder)))
}

fn encoder_demotion_key(codec: &str, target: Option<&Value>) -> String {
    format!("{codec}|{}", target.map(|value| value.to_string()).unwrap_or_else(|| "legacy".into()))
}

fn encoder_demotion_message(encoder_id: &str, code: Option<i64>) -> String {
    let code = code.map(|value| value.to_string()).unwrap_or_else(|| "unknown".into());
    format!("Encoder '{encoder_id}' start was rejected (code {code}). Recording settings were reset to Automatic - press record again to start.")
}

fn encoder_demotion_diagnostic(encoder_id: &str, requested: &Value, code: Option<i64>) -> String {
    format!("encoder-demoted encoder={encoder_id} requested={} code={code:?}",
        requested.as_str().unwrap_or("automatic"))
}

fn encoder_target_matches(encoder: &Value, target: Option<&Value>) -> bool {
    let runtime = encoder_adapter_target(encoder);
    match runtime {
        Some(runtime) => target.and_then(|value| normalized_target(Some(value))).is_some_and(|target| targets_match(&runtime, &target)),
        None => target.and_then(|value| normalized_target(Some(value))).is_none(),
    }
}

fn targets_match(left: &Value, right: &Value) -> bool {
    let mut compared = false;
    if let (Some(left), Some(right)) = (left.get("deviceKey").and_then(Value::as_str), right.get("deviceKey").and_then(Value::as_str)) {
        compared = true;
        if left != right { return false; }
    }
    if left.get("bdf").is_some() && right.get("bdf").is_some() {
        compared = true;
        if left["bdf"] != right["bdf"] { return false; }
    }
    if let (Some(left), Some(right)) = (left.get("luid").filter(|value| !value.is_null()), right.get("luid").filter(|value| !value.is_null())) {
        compared = true;
        if left != right { return false; }
    }
    compared
}

fn is_usable(encoder: &Value) -> bool {
    encoder["enumerated"].as_bool() == Some(true) && encoder["probeValid"].as_bool() == Some(true) && encoder["startSupported"].as_bool() == Some(true)
}

/// Probe-usable ids (vid_encs valid==true, or processed probeValid rows),
/// excluding start-rejected rows. Used to validate _soft variants (REQ-R4)
/// and to enumerate automatic retry candidates (REQ-R3).
fn probe_usable_encoder_ids(encoders: &[Value]) -> HashSet<String> {
    encoders.iter().filter_map(|encoder| {
        let kind = encoder["type"].as_str()?;
        if encoder["startTested"].as_bool() == Some(true) && encoder["startSupported"].as_bool() == Some(false) { return None; }
        if encoder["probeValid"].as_bool() == Some(false) { return None; }
        (encoder["valid"].as_bool() == Some(true) || encoder["probeValid"].as_bool() == Some(true))
            .then(|| kind.to_owned())
    }).collect()
}

/// REQ-R4: a resolved _soft runtime id is emitted only when probe-usable;
/// otherwise keep the canonical texture id when usable, else fail specifically.
fn validated_runtime_encoder(canonical: &str, proposed: Option<&str>, encoders: &[Value]) -> Result<String, String> {
    let proposed = proposed.unwrap_or(canonical);
    let usable = probe_usable_encoder_ids(encoders);
    if usable.contains(proposed) { return Ok(proposed.to_owned()); }
    if proposed != canonical && usable.contains(canonical) { return Ok(canonical.to_owned()); }
    let mut available: Vec<&str> = usable.iter().map(String::as_str).collect();
    available.sort();
    Err(format!("Runtime encoder '{proposed}' is not reported usable by the recording runtime (probe-valid encoders: {}).", if available.is_empty() { "none".to_owned() } else { available.join(", ") }))
}

/// REQ-R3: next probe-usable candidate in QSV_PREFERENCE order that has not
/// already been tried in this start attempt.
fn next_automatic_candidate(encoders: &[Value], tried: &HashSet<String>) -> Option<String> {
    let usable = probe_usable_encoder_ids(encoders);
    QSV_PREFERENCE.iter()
        .find(|candidate| !tried.contains(**candidate) && usable.contains(**candidate))
        .map(|candidate| (*candidate).to_owned())
}

fn automatic_retry_timeout(elapsed: Duration) -> Option<Duration> {
    let remaining = AUTOMATIC_START_DEADLINE.checked_sub(elapsed)?;
    if remaining.is_zero() { return None; }
    Some(remaining.min(ASCENT_START_REQUEST_TIMEOUT))
}

/// O-1: attempt timeout for the automatic start loop. First attempts keep
/// the pre-existing full request timeout past the deadline; retry attempts
/// must never issue a fresh full request once the 45s D-R3 deadline is
/// exhausted (None tells the caller to fail with the deadline error).
fn automatic_attempt_timeout(automatic: bool, is_retry: bool, elapsed: Duration) -> Option<Duration> {
    if !automatic { return Some(ASCENT_START_REQUEST_TIMEOUT); }
    match automatic_retry_timeout(elapsed) {
        Some(timeout) => Some(timeout),
        None if is_retry => None,
        None => Some(ASCENT_START_REQUEST_TIMEOUT),
    }
}

/// D-R3 gate: automatic mode, any EVENT_ERR (never timeout/spawn/death),
/// a next candidate exists, and the 45s overall deadline has not passed.
fn should_retry_automatic(error: &EngineError, automatic: bool, elapsed: Duration, has_next_candidate: bool) -> bool {
    automatic && error.event_error && !error.timeout && has_next_candidate
        && automatic_retry_timeout(elapsed).is_some()
}

/// A stop within this window is treated as an engine-side failure when the
/// event carries an error code or description. This is what the user otherwise
/// perceives as a recording that "just flickers".
const EARLY_STOP_GRACE_MS: i64 = 5_000;
const EARLY_STOP_MAX_CHARS: usize = 480;

fn early_stop_error(elapsed_ms: i64, code: Option<i64>, desc: Option<&str>) -> Option<String> {
    if !(0..=EARLY_STOP_GRACE_MS).contains(&elapsed_ms) { return None; }
    // An explicit success code means a deliberate stop; do not turn a short
    // manual recording into an error merely because a desc is attached.
    let error_code = code.filter(|value| *value != 0);
    if error_code.is_none() && code.is_some() { return None; }
    let desc: Option<String> = desc.map(str::trim).filter(|value| !value.is_empty())
        .map(|value| value.chars().filter(|character| !character.is_control()).collect());
    let detail = match (&desc, error_code) {
        (Some(desc), Some(code)) => format!("{desc} (code {code})"),
        (Some(desc), None) => desc.clone(),
        (None, Some(code)) => format!("code {code}"),
        (None, None) => return None,
    };
    let mut message = format!("Recording stopped by the engine after {elapsed_ms} ms: {detail}");
    if message.chars().count() > EARLY_STOP_MAX_CHARS {
        message = message.chars().take(EARLY_STOP_MAX_CHARS - 1).collect::<String>() + "…";
    }
    Some(message)
}

fn unsupported_encoder_error(requested: &str, encoders: &[Value]) -> EngineError {
    let available: Vec<&str> = encoders.iter().filter(|encoder| is_usable(encoder)).filter_map(|encoder| encoder["type"].as_str()).collect();
    let suffix = if available.is_empty() { " The runtime did not report a usable Intel QSV encoder.".to_owned() } else { format!(" Usable encoders: {}.", available.join(", ")) };
    EngineError::message(if requested == "automatic" {
        format!("Intel AV1 is not available from the bundled ascent-obs runtime. Select Intel H264 or Intel HEVC explicitly if you want to use another codec.{suffix}")
    } else {
        format!("Encoder '{requested}' is not valid or start-supported by the bundled ascent-obs runtime. Select a valid H264, HEVC, or AV1 encoder.{suffix}")
    })
}

fn resolve_encoder(requested: &str, encoders: &[Value], selection: Option<&EncoderSelection>) -> EngineResult<String> {
    let codec = selection.map(|value| value.codec.as_str()).unwrap_or(requested);
    let usable = |candidate: &str| encoders.iter().any(|encoder| encoder["type"].as_str() == Some(candidate) && is_usable(encoder));
    if codec == "automatic" {
        // Prefer the bundled oneVPL encoders (they register under ids the
        // Ascent host accepts); fall back to the built-in QSV encoders.
        for candidate in [
            "obs_qsv11_vpl_av1", "obs_qsv11_vpl_hevc", "obs_qsv11_vpl_h264",
            "obs_qsv11_av1", "obs_qsv11_hevc", "obs_qsv11_v2",
        ] {
            if usable(candidate) { return Ok(candidate.into()); }
        }
        return Err(unsupported_encoder_error(codec, encoders));
    }
    // Map the bundled obs-qsvonevpl texture ids onto the built-in QSV ids: the
    // Ascent host rejects third-party texture ids outright. The plugin's frame
    // encoders are registered under whitelisted obs_qsv11_vpl_* ids and are
    // selected explicitly.
    let mapped = match codec {
        "obs_qsv_vpl_av1_tex" | "obs_qsv_vpl_av1" => "obs_qsv11_av1",
        "obs_qsv_vpl_hevc_tex" | "obs_qsv_vpl_hevc" => "obs_qsv11_hevc",
        "obs_qsv_vpl_h264_tex" | "obs_qsv_vpl_h264" => "obs_qsv11_v2",
        other => other,
    };
    if !QSV_PREFERENCE.contains(&mapped) || !usable(mapped) {
        return Err(unsupported_encoder_error(codec, encoders));
    }
    Ok(mapped.to_owned())
}

/// Display ownership of the adapter that will back the QSV encoder.
///
/// The merged GPU inventory does not reliably carry `displayActive` (IGCL rows
/// omit it and OS-only rows set null), so ownership is derived from the active
/// display LUID set instead. `Unknown` (query unavailable or no LUID match) and
/// `Headless` (query succeeded with no active path) both keep the conservative
/// texture encoder; the distinct labels only make the state diagnosable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplayOwnership { Active, Inactive, Headless, Unknown }

impl DisplayOwnership {
    fn label(self) -> &'static str {
        match self {
            Self::Active => "true",
            Self::Inactive => "false",
            // A successful query with no active path (RDP/headless) is kept
            // conservative like an unavailable query, but stays diagnosable.
            Self::Headless => "headless",
            Self::Unknown => "unknown",
        }
    }
}

/// Automatic picks and legacy plain ids carry no adapter target, so there is
/// no LUID to test against the active display set. Keep the choice unchanged
/// and record why ownership is unresolved.
fn unresolved_ownership_diagnostic(encoder: &str, requested: &str) -> String {
    let reason = if requested == "automatic" { "automatic-selection" } else { "selection-without-adapter-target" };
    format!("display-ownership unresolved encoder={encoder} requested={requested} reason={reason} displayActive=unknown")
}

fn headless_ownership_diagnostic(encoder: &str) -> String {
    format!("display-ownership headless encoder={encoder} activeLuidSet=empty action=keep-texture")
}

/// The stable adapter identity that was searched in the inventory.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TargetProbe { device_key: Option<String>, bdf: Option<String>, luid: Option<String> }

impl TargetProbe {
    fn from_target(target: &Value) -> Self {
        Self {
            device_key: target.get("deviceKey").and_then(Value::as_str).map(str::to_owned),
            bdf: target.get("bdf").and_then(bdf_text),
            luid: target.get("luid").and_then(|value| contract::normalize_dxgi_luid(Some(value))),
        }
    }
    fn describe(&self) -> String {
        let field = |value: &Option<String>| value.clone().unwrap_or_else(|| "<none>".into());
        format!("deviceKey={} bdf={} luid={}", field(&self.device_key), field(&self.bdf), field(&self.luid))
    }
}

#[derive(Clone, Debug, PartialEq)]
struct EncoderTargetResolution {
    target: Value,
    /// The cross-adapter runtime id, only present when it differs from the
    /// canonical encoder id (i.e. the soft/non-display variant was selected).
    runtime: Option<String>,
    ownership: DisplayOwnership,
}

#[derive(Clone, Debug, PartialEq)]
enum EncoderTargetFailure {
    NoMatch { searched: TargetProbe },
    Ambiguous { matches: usize, searched: TargetProbe },
}

impl EncoderTargetFailure {
    fn diagnostic(&self, encoder: &str) -> String {
        match self {
            Self::NoMatch { searched } =>
                format!("target-resolution no-match encoder={encoder} matches=0 searched {}", searched.describe()),
            Self::Ambiguous { matches, searched } =>
                format!("target-resolution ambiguous encoder={encoder} matches={matches} searched {}", searched.describe()),
        }
    }
    fn message(&self, requested: &str) -> String {
        match self {
            Self::NoMatch { searched } => {
                let message = format!(
                    "Encoder selection '{requested}' did not match any adapter in the recording runtime inventory ({}).",
                    searched.describe());
                if searched.luid.is_none() {
                    format!("{message} The selected adapter could not be resolved to a DXGI LUID. Try Automatic instead, or select another GPU.")
                } else { message }
            }
            Self::Ambiguous { matches, searched } => format!(
                "Encoder selection '{requested}' matched {matches} adapters in the recording runtime inventory; the physical identity is ambiguous ({}).",
                searched.describe()),
        }
    }
}

fn display_ownership(device: &Value, active_luids: Option<&HashSet<String>>) -> DisplayOwnership {
    // A successful query with no active path (headless/RDP) cannot be told
    // apart from a failed probe, so it keeps the conservative texture encoder.
    let Some(active) = active_luids else { return DisplayOwnership::Unknown };
    if active.is_empty() { return DisplayOwnership::Headless; }
    let Some(luid) = device_luid(device) else { return DisplayOwnership::Unknown };
    // `display_active_luids` formats lowercase; `normalize_dxgi_luid` uppercases.
    if active.contains(&luid.to_ascii_lowercase()) { DisplayOwnership::Active } else { DisplayOwnership::Inactive }
}

/// Pure, injectable target resolution: inventory rows and the active display
/// LUID set go in; the concrete target and QSV variant come out. Keeping this
/// free of GPU/IGCL/display calls is what makes the routing testable.
fn resolve_encoder_target_from(
    devices: &[Value],
    target: &Value,
    encoder: &str,
    active_luids: Option<&HashSet<String>>,
) -> Result<EncoderTargetResolution, EncoderTargetFailure> {
    let probe = TargetProbe::from_target(target);
    let wanted_key = probe.device_key.as_deref();
    let wanted_bdf = probe.bdf.as_deref();
    let wanted_luid = probe.luid.as_deref();
    let matches: Vec<&Value> = devices.iter().filter(|device| {
        let key_match = wanted_key.is_some() && device.get("deviceKey").and_then(Value::as_str) == wanted_key;
        let bdf_match = wanted_bdf.is_some() && device.get("bdf").and_then(bdf_text).as_deref() == wanted_bdf;
        let luid_match = wanted_luid.is_some() && device_luid(device).as_deref() == wanted_luid;
        key_match || bdf_match || luid_match
    }).collect();
    if matches.is_empty() { return Err(EncoderTargetFailure::NoMatch { searched: probe }); }
    if matches.len() > 1 { return Err(EncoderTargetFailure::Ambiguous { matches: matches.len(), searched: probe }); }
    let device = matches[0];
    let ownership = display_ownership(device, active_luids);
    let display_active = ownership != DisplayOwnership::Inactive;
    let runtime = contract::recording_runtime_encoder_id_for_target(&json!(encoder), Some(&json!(display_active)));
    let luid = device_luid(device);
    let mut resolved = Map::new();
    if let Some(key) = device.get("deviceKey").and_then(Value::as_str) { resolved.insert("deviceKey".into(), json!(key)); }
    if let Some(bdf) = device.get("bdf").filter(|value| !value.is_null()) { resolved.insert("bdf".into(), bdf.clone()); }
    if let Some(luid) = luid { resolved.insert("luid".into(), json!(luid)); }
    if resolved.is_empty() { return Err(EncoderTargetFailure::NoMatch { searched: probe }); }
    Ok(EncoderTargetResolution {
        target: Value::Object(resolved),
        runtime: runtime.as_str().filter(|value| *value != encoder).map(str::to_owned),
        ownership,
    })
}

fn resolve_encoder_target(target: &Value, encoder: &str) -> Result<EncoderTargetResolution, EncoderTargetFailure> {
    let devices = super::gpu_devices::list_devices_merged();
    let rows = devices.as_array().cloned().unwrap_or_default();
    let active_luids = super::device_selection::display_active_luids();
    if active_luids.as_ref().is_some_and(|luids| luids.is_empty()) {
        diagnostic(&headless_ownership_diagnostic(encoder));
    }
    let outcome = resolve_encoder_target_from(&rows, target, encoder, active_luids.as_ref());
    if let Err(failure) = &outcome {
        diagnostic(&failure.diagnostic(encoder));
    }
    outcome
}

fn bdf_text(value: &Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        let text = text.trim();
        if let Some((bus_device, function)) = text.rsplit_once('.') {
            let mut parts = bus_device.rsplitn(2, ':');
            let device = parts.next()?;
            let bus = parts.next()?.rsplit(':').next()?;
            return Some(format!("{}:{}.{}", u64::from_str_radix(bus.trim_start_matches("0x"), 16).ok()?, u64::from_str_radix(device, 16).ok()?, function.parse::<u64>().ok()?));
        }
    }
    let object = value.as_object()?;
    Some(format!("{}:{}.{}", object.get("bus")?.as_u64()?, object.get("device")?.as_u64()?, object.get("function").or_else(|| object.get("func")).and_then(Value::as_u64).unwrap_or(0)))
}

fn device_luid(device: &Value) -> Option<String> {
    // Unified precedence, first normalizable wins (malformed skipped):
    // osLuid/osController.luid -> luid -> adapterLuid -> utilizationLuid.
    // OS-only adapters may only carry utilizationLuid.
    let os_controller_luid = device.get("osController").and_then(|value| value.get("luid"));
    let candidates = [
        device.get("osLuid"),
        os_controller_luid,
        device.get("luid"),
        device.get("adapterLuid"),
        device.get("utilizationLuid"),
    ];
    candidates.into_iter()
        .find_map(|value| value.and_then(|value| contract::normalize_dxgi_luid(Some(value))))
}

fn usable_file(path: &Path) -> bool {
    std::fs::metadata(path).map(|metadata| metadata.is_file() && metadata.len() > 0).unwrap_or(false)
}

fn wait_for_file(path: &Path, timeout_ms: u64) -> bool {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut previous: Option<(u64, SystemTime)> = None;
    let mut stable_since = Instant::now();
    loop {
        let current = std::fs::metadata(path).ok().filter(|metadata| metadata.is_file() && metadata.len() > 0)
            .and_then(|metadata| metadata.modified().ok().map(|modified| (metadata.len(), modified)));
        if let Some(current) = current {
            if previous != Some(current) {
                previous = Some(current);
                stable_since = Instant::now();
            } else if stable_since.elapsed() >= Duration::from_millis(REPLAY_FILE_STABLE_MS) {
                return true;
            }
        } else {
            previous = None;
            stable_since = Instant::now();
        }
        if Instant::now() >= deadline { return previous.is_some(); }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn replay_capture_duration(requested_ms: i64, replay_length: Option<&Value>) -> i64 {
    let duration = requested_ms.max(1);
    let buffer = replay_length.and_then(Value::as_f64).map(|value| (value * 1000.0).round().max(0.0) as i64).unwrap_or(0);
    if buffer > 0 && duration >= buffer { duration + REPLAY_CAPTURE_LEAD_MS } else { duration }
}

fn replay_capture_already_active(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("already capturing") || lower.contains("already started") || lower.contains("already active") || lower.contains("capture is already active")
}

fn replay_capture_not_ready(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("not capturing") || lower.contains("replay is offline") || lower.contains("replays are offline")
        || (lower.contains("replay buffer") && (lower.contains("not active") || lower.contains("not ready") || lower.contains("isn't")))
        || lower.contains("not active")
}

fn resolve_replay_source(response: &Value, native_path: &str, requested_path: &str, requested_existed: bool) -> String {
    let response_path = response.get("path").and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty());
    let response_is_requested = requested_existed && response_path.is_some_and(|value| same_path(value, requested_path));
    let mut candidates: Vec<&str> = Vec::new();
    if let Some(path) = response_path.filter(|_| !response_is_requested) { candidates.push(path); }
    candidates.push(native_path);
    if !requested_existed { candidates.push(requested_path); }
    candidates.into_iter().find(|candidate| usable_file(Path::new(candidate))).unwrap_or(native_path).to_owned()
}

fn same_path(left: &str, right: &str) -> bool {
    Path::new(left).to_string_lossy().eq_ignore_ascii_case(&Path::new(right).to_string_lossy())
}

fn replay_ready_payload(response: &Value, active: Option<&Recorder>, clip_path: &str, thumbnail_folder: &str,
    requested_duration: i64, apm: &ApmSampler) -> Value {
    let source_session = response.get("sourceSessionId").and_then(Value::as_str).map(str::to_owned)
        .or_else(|| active.map(|recorder| recorder.session_id.clone()));
    let native_duration = response.get("durationMs").and_then(Value::as_i64).map(|value| value.max(0));
    let replay_started = active.map(|recorder| recorder.started_at).unwrap_or(0);
    let native_video_start = response.get("video_start_time").and_then(Value::as_i64).map(|value| (value - replay_started).max(0));
    let native_start = response.get("sourceStartMs").and_then(Value::as_i64).map(|value| value.max(0)).or(native_video_start);
    let native_end = response.get("sourceEndMs").and_then(Value::as_i64).map(|value| value.max(0))
        .or_else(|| native_start.zip(native_duration).map(|(start, duration)| start + duration));
    let elapsed = (now_ms() - replay_started).max(0);
    let requested = requested_duration.max(1);
    let interval_valid = native_start.zip(native_end).is_some_and(|(start, end)| {
        end >= start && start <= elapsed + 5_000 && end <= elapsed + 5_000
            && (end > start || elapsed < 1_000) && (end - start) <= requested + 5_000
            && native_duration.is_none_or(|duration| ((end - start) - duration).abs() <= 5_000)
    });
    let interval_duration = if interval_valid { (native_end.unwrap() - native_start.unwrap()).max(1) } else { 0 };
    let duration = if interval_valid { requested.min(interval_duration) } else { requested.min((elapsed.max(1)).max(1)) };
    let end = if interval_valid { native_end.unwrap() } else { duration.max(elapsed) };
    let start = if interval_valid { native_start.unwrap().max(end - duration) } else { (end - duration).max(0) };
    let interval = source_session.as_deref().map(|session| apm.interval(session, start, end)).unwrap_or(Value::Null);
    let mut output = response.clone();
    output["event"] = json!("replay_ready");
    output["type"] = json!("replay_ready");
    output["nativeEvent"] = response.get("event").cloned().unwrap_or(json!(EVENT_REPLAY_CAPTURE_VIDEO_READY));
    output["sessionId"] = json!(source_session);
    output["sourceSessionId"] = json!(source_session);
    output["identifier"] = response.get("identifier").cloned().or_else(|| active.map(|recorder| json!(recorder.identifier))).unwrap_or(Value::Null);
    output["path"] = json!(clip_path);
    output["durationMs"] = json!((end - start).max(0));
    output["sourceStartMs"] = json!(start);
    output["sourceEndMs"] = json!(end);
    output["thumbnailFolder"] = json!(response.get("thumbnailFolder").and_then(Value::as_str).unwrap_or(thumbnail_folder));
    if let Some(samples) = interval.get("samples").and_then(Value::as_array).filter(|samples| !samples.is_empty()) {
        output["apmSamples"] = json!(samples);
        output["apmAverage"] = interval.get("averageApm").cloned().unwrap_or(Value::Null);
        output["apmPeak"] = interval.get("peakApm").cloned().unwrap_or(Value::Null);
    }
    if let Some(available) = interval.get("available").and_then(Value::as_bool) { output["apmAvailable"] = json!(available); }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_payload_matches_the_ascent_contract() {
        let settings = json!({
            "resolution":"1080p","fps":60,"encoderId":"obs_qsv11_av1","runtimeEncoderId":"obs_qsv11_av1",
            "rateControl":"CBR","bitrateKbps":6000,"maxBitrateKbps":8000,"rateControlQuality":23,
            "captureWidth":2560,"captureHeight":1440,"captureColorMode":"sdr","captureHdr":false,
            "captureSource":{"type":"display","monitorHandle":42},"showCursor":true,
            "replayLengthSec":30,
            "audio":{"microphone":{"enabled":true,"deviceId":"mic","volume":0.5,"mono":false},"system":{"enabled":true,"deviceId":"out","volume":1},"sourceMode":"system","customProcesses":[]},
        });
        let payload = build_start_payload(&settings, "C:\\clips\\out.mp4", RECORDER_VIDEO);
        assert_eq!(payload["video_settings"]["base_width"], 2560.0);
        assert_eq!(payload["video_settings"]["output_height"], 1080.0);
        assert_eq!(payload["video_settings"]["video_encoder"]["id"], "obs_qsv11_av1");
        assert_eq!(payload["video_settings"]["video_encoder"]["bitrate"], 6000);
        assert_eq!(payload["audio_settings"]["extra_options"]["audio_sources"][0]["volume"], 50);
        assert_eq!(payload["file_output"]["filename"], "C:\\clips\\out.mp4");
        assert!(payload.get("replay").is_none());
        assert_eq!(payload["sources"]["monitor"]["monitor_handle"], 42);
    }

    #[test]
    fn start_payload_intel_tuning_defaults_and_explicit_overrides() {
        let base = |encoder: &str| json!({
            "resolution":"1080p","fps":60,"encoderId":encoder,"runtimeEncoderId":encoder,
            "rateControl":"CBR","bitrateKbps":6000,"audio":{},
        });
        let encoder_of = |settings: &Value| build_start_payload(settings, "C:\\clips\\out.mp4", RECORDER_VIDEO)["video_settings"]["video_encoder"].clone();
        // Untouched (null/Auto) settings keep the established defaults.
        let plugin_av1 = encoder_of(&base("obs_qsv11_vpl_av1"));
        assert_eq!(plugin_av1["target_usage"], "TU4 (Balanced)");
        assert_eq!(plugin_av1["keyint_sec"], 2);
        assert_eq!(plugin_av1["gop_ref_dist"], 4);
        let plugin_h264 = encoder_of(&base("obs_qsv11_vpl_h264"));
        assert_eq!(plugin_h264["keyint_sec"], 1);
        assert_eq!(plugin_h264["gop_ref_dist"], 1);
        let builtin_av1 = encoder_of(&base("obs_qsv11_av1"));
        assert_eq!(builtin_av1["preset"], "quality");
        assert_eq!(builtin_av1["target_usage"], "quality");
        assert_eq!(builtin_av1["keyint_sec"], 2);
        assert_eq!(builtin_av1["bframes"], 3);
        let builtin_h264 = encoder_of(&base("obs_qsv11_v2"));
        assert_eq!(builtin_h264["keyint_sec"], 1);
        assert_eq!(builtin_h264["bframes"], 0);
        // Explicit values override per family.
        let mut explicit = base("obs_qsv11_vpl_av1");
        explicit["keyframeIntervalSec"] = json!(4);
        explicit["targetUsage"] = json!("quality");
        explicit["bFrames"] = json!(0);
        let plugin_explicit = encoder_of(&explicit);
        assert_eq!(plugin_explicit["target_usage"], "TU1 (Veryslow)");
        assert_eq!(plugin_explicit["keyint_sec"], 4);
        assert_eq!(plugin_explicit["gop_ref_dist"], 1);
        assert!(plugin_explicit.get("bframes").is_none());
        let mut explicit = base("obs_qsv11_av1");
        explicit["keyframeIntervalSec"] = json!(6);
        explicit["targetUsage"] = json!("speed");
        explicit["bFrames"] = json!(2);
        let builtin_explicit = encoder_of(&explicit);
        assert_eq!(builtin_explicit["preset"], "speed");
        assert_eq!(builtin_explicit["target_usage"], "speed");
        assert_eq!(builtin_explicit["keyint_sec"], 6);
        assert_eq!(builtin_explicit["bframes"], 2);
        // Explicit nulls are Auto, exactly like absent keys.
        let mut nulls = base("obs_qsv11_av1");
        nulls["keyframeIntervalSec"] = Value::Null;
        nulls["targetUsage"] = Value::Null;
        nulls["bFrames"] = Value::Null;
        let builtin_nulls = encoder_of(&nulls);
        assert_eq!(builtin_nulls["target_usage"], "quality");
        assert_eq!(builtin_nulls["keyint_sec"], 2);
        assert_eq!(builtin_nulls["bframes"], 3);
        // Plugin explicit speed/balanced on H.264 and AV1: TU7/TU4, and
        // gop_ref_dist is always bFrames + 1 with no bframes key emitted.
        let mut explicit = base("obs_qsv11_vpl_h264");
        explicit["keyframeIntervalSec"] = json!(2);
        explicit["targetUsage"] = json!("speed");
        explicit["bFrames"] = json!(3);
        let plugin_h264_explicit = encoder_of(&explicit);
        assert_eq!(plugin_h264_explicit["target_usage"], "TU7 (Veryfast)");
        assert_eq!(plugin_h264_explicit["keyint_sec"], 2);
        assert_eq!(plugin_h264_explicit["gop_ref_dist"], 4);
        assert!(plugin_h264_explicit.get("bframes").is_none());
        let mut explicit = base("obs_qsv11_vpl_av1");
        explicit["targetUsage"] = json!("balanced");
        explicit["bFrames"] = json!(1);
        let plugin_balanced = encoder_of(&explicit);
        assert_eq!(plugin_balanced["target_usage"], "TU4 (Balanced)");
        assert_eq!(plugin_balanced["gop_ref_dist"], 2);
        // Built-in explicit balanced on H.264 keeps the semantic word.
        let mut explicit = base("obs_qsv11_v2");
        explicit["keyframeIntervalSec"] = json!(6);
        explicit["targetUsage"] = json!("balanced");
        explicit["bFrames"] = json!(1);
        let builtin_h264_explicit = encoder_of(&explicit);
        assert_eq!(builtin_h264_explicit["preset"], "balanced");
        assert_eq!(builtin_h264_explicit["target_usage"], "balanced");
        assert_eq!(builtin_h264_explicit["keyint_sec"], 6);
        assert_eq!(builtin_h264_explicit["bframes"], 1);
        // Invalid explicit values fall back to the Auto defaults.
        let mut invalid = base("obs_qsv11_vpl_h264");
        invalid["keyframeIntervalSec"] = json!(3);
        invalid["targetUsage"] = json!("turbo");
        invalid["bFrames"] = json!(9);
        let fallback = encoder_of(&invalid);
        assert_eq!(fallback["target_usage"], "TU4 (Balanced)");
        assert_eq!(fallback["keyint_sec"], 1);
        assert_eq!(fallback["gop_ref_dist"], 1);
    }

    #[test]
    fn replay_payload_uses_the_rolling_buffer_without_a_file_output() {
        let settings = json!({"resolution":"720p","fps":30,"encoderId":"obs_qsv11_hevc","replayLengthSec":10,"audio":{}});
        let payload = build_start_payload(&settings, "", RECORDER_REPLAY);
        assert!(payload.get("file_output").is_none());
        assert_eq!(payload["replay"]["max_time_sec"], 11.0);
    }

    #[test]
    fn encoder_selection_decodes_base64url_and_targets() {
        let value = json!({"codec":"obs_qsv11_av1","target":{"deviceKey":"gpu-a","bdf":{"domain":0,"bus":3,"device":0,"function":0}}});
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&value).unwrap());
        let parsed = parse_encoder_selection(&format!("{SELECTION_PREFIX}{encoded}")).unwrap().unwrap();
        assert_eq!(parsed.codec, "obs_qsv11_av1");
        assert_eq!(parsed.target.as_ref().unwrap()["deviceKey"], "gpu-a");
        assert!(parse_encoder_selection("automatic").unwrap().is_none());
        assert!(parse_encoder_selection(&format!("{SELECTION_PREFIX}not-json")).is_err());
    }

    #[test]
    fn stderr_filter_drops_non_actionable_muxer_lines() {
        assert_eq!(filter_recording_stderr("Qavg: 123\nframes left in the queue on closing\nEncoder failed"), "Encoder failed");
    }

    #[test]
    fn oversized_stderr_line_is_capped_and_later_lines_still_parse() {
        let mut buffer = StderrBuffer::default();
        assert!(buffer.push(&"E".repeat(STDERR_MAX_REMAINDER_BYTES * 3)).is_empty());
        assert!(buffer.text.len() <= STDERR_MAX_REMAINDER_BYTES, "the remainder must stay bounded");
        let lines = buffer.push("\nEncoder failed: real problem\n");
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0].len(), STDERR_MAX_REMAINDER_BYTES);
        assert!(lines[0].chars().all(|character| character == 'E'));
        assert_eq!(lines[1], "Encoder failed: real problem");
        assert!(buffer.text.is_empty());
    }

    #[test]
    fn read_stderr_survives_a_runaway_line_with_a_bounded_diagnostic() {
        struct Chunks { chunks: Vec<Vec<u8>>, index: usize }
        impl Read for Chunks {
            fn read(&mut self, target: &mut [u8]) -> std::io::Result<usize> {
                if self.index >= self.chunks.len() { return Ok(0); }
                let chunk = &self.chunks[self.index];
                let count = chunk.len().min(target.len());
                target[..count].copy_from_slice(&chunk[..count]);
                if count == chunk.len() { self.index += 1; } else { self.chunks[self.index] = chunk[count..].to_vec(); }
                Ok(count)
            }
        }
        let engine = RecordingEngine::new(Box::new(|_| {}), Box::new(|_| {}), Box::new(|_| {}));
        engine.inner.clone().read_stderr(Chunks {
            chunks: vec![vec![b'E'; STDERR_MAX_REMAINDER_BYTES * 2], b"\nEncoder failed\n".to_vec()],
            index: 0,
        });
        let error = engine.snapshot()["error"].as_str().unwrap_or_default().to_owned();
        assert!(!error.is_empty());
        assert!(error.chars().count() <= 512, "the diagnostic stays bounded: {} chars", error.chars().count());
    }

    #[test]
    fn replay_transient_messages_are_classified() {
        assert!(replay_capture_already_active("capture is already active"));
        assert!(replay_capture_not_ready("Replay buffer is not active"));
        assert!(replay_capture_not_ready("not capturing"));
        assert!(!replay_capture_not_ready("encoder failed"));
    }

    #[test]
    fn float_json_window_handles_remain_usable() {
        assert_eq!(json_u64(&json!(42.0)), Some(42));
        assert_eq!(json_u64(&json!(42)), Some(42));
        assert_eq!(json_u64(&json!(-1.0)), None);
    }

    fn recording_inventory() -> Vec<Value> {
        vec![
            // The A310: IGCL rows do not populate displayActive at all.
            json!({"deviceKey":"pci:0x8086:0x56a0@3:0.0","name":"Arc A310","bdf":{"bus":3,"device":0,"function":0},"luid":"0x00000000:0x0000a310"}),
            // The B580 owns the display; its row happens to carry a stale bool.
            json!({"deviceKey":"pci:0x8086:0xe20b@4:0.0","name":"Arc B580","bdf":{"bus":4,"device":0,"function":0},"luid":"0x00000000:0x0000b580","displayActive":true}),
        ]
    }

    fn active_luids(values: &[&str]) -> HashSet<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn non_display_adapter_selects_the_soft_cross_adapter_encoder() {
        let devices = recording_inventory();
        let active = active_luids(&["0x00000000:0x0000b580"]);
        let target = json!({"luid":"0x00000000:0x0000a310"});
        let resolution = resolve_encoder_target_from(&devices, &target, "obs_qsv11_av1", Some(&active)).unwrap();
        assert_eq!(resolution.ownership, DisplayOwnership::Inactive);
        assert_eq!(resolution.ownership.label(), "false");
        assert_eq!(resolution.runtime.as_deref(), Some("obs_qsv11_av1_soft"));
        assert_eq!(resolution.target["luid"], "0x00000000:0x0000A310");
    }

    #[test]
    fn display_owning_adapter_keeps_the_texture_encoder() {
        let devices = recording_inventory();
        let active = active_luids(&["0x00000000:0x0000a310", "0x00000000:0x0000b580"]);
        let target = json!({"deviceKey":"pci:0x8086:0x56a0@3:0.0"});
        let resolution = resolve_encoder_target_from(&devices, &target, "obs_qsv11_av1", Some(&active)).unwrap();
        assert_eq!(resolution.ownership, DisplayOwnership::Active);
        assert_eq!(resolution.ownership.label(), "true");
        assert_eq!(resolution.runtime, None);
    }

    #[test]
    fn unavailable_display_lookup_preserves_the_texture_encoder() {
        let devices = recording_inventory();
        let target = json!({"luid":"0x00000000:0x0000a310"});
        let resolution = resolve_encoder_target_from(&devices, &target, "obs_qsv11_hevc", None).unwrap();
        assert_eq!(resolution.ownership, DisplayOwnership::Unknown);
        assert_eq!(resolution.ownership.label(), "unknown");
        assert_eq!(resolution.runtime, None);
    }

    #[test]
    fn headless_display_lookup_keeps_the_texture_encoder() {
        // A successful QueryDisplayConfig that reports no active path (RDP or a
        // headless session) stays conservative: the texture encoder is kept and
        // the state is labelled "headless" instead of guessing ownership.
        let devices = recording_inventory();
        let target = json!({"luid":"0x00000000:0x0000a310"});
        let empty = active_luids(&[]);
        let resolution = resolve_encoder_target_from(&devices, &target, "obs_qsv11_hevc", Some(&empty)).unwrap();
        assert_eq!(resolution.ownership, DisplayOwnership::Headless);
        assert_eq!(resolution.ownership.label(), "headless");
        assert_eq!(resolution.runtime, None);
        assert!(headless_ownership_diagnostic("obs_qsv11_hevc").contains("headless"));
    }

    #[test]
    fn automatic_encoder_ownership_stays_unresolved() {
        let automatic = unresolved_ownership_diagnostic("obs_qsv11_av1", "automatic");
        assert!(automatic.contains("unresolved"), "{automatic}");
        assert!(automatic.contains("reason=automatic-selection"), "{automatic}");
        let legacy = unresolved_ownership_diagnostic("obs_qsv11_av1", "obs_qsv11_av1");
        assert!(legacy.contains("reason=selection-without-adapter-target"), "{legacy}");
        assert_eq!(DisplayOwnership::label(DisplayOwnership::Headless), "headless");
    }

    #[test]
    fn target_with_no_inventory_match_fails_with_the_searched_identity() {
        let devices = recording_inventory();
        let target = json!({"deviceKey":"pci:0x8086:0xffff@9:0.0","luid":"0x00000000:0x0000c999"});
        let failure = resolve_encoder_target_from(&devices, &target, "obs_qsv11_v2", None).unwrap_err();
        assert_eq!(failure, EncoderTargetFailure::NoMatch { searched: TargetProbe {
            device_key: Some("pci:0x8086:0xffff@9:0.0".into()),
            bdf: None,
            luid: Some("0x00000000:0x0000C999".into()),
        }});
        let diagnostic = failure.diagnostic("obs_qsv11_v2");
        assert!(diagnostic.contains("no-match"), "{diagnostic}");
        assert!(diagnostic.contains("matches=0"), "{diagnostic}");
        assert!(diagnostic.contains("deviceKey=pci:0x8086:0xffff@9:0.0"), "{diagnostic}");
        assert!(diagnostic.contains("luid=0x00000000:0x0000C999"), "{diagnostic}");
        assert!(failure.message("auto").contains("did not match any adapter"));
    }

    #[test]
    fn ambiguous_target_match_fails_with_the_match_count() {
        let devices = vec![
            json!({"deviceKey":"pci:0x8086:0x56a0@3:0.0","bdf":{"bus":3,"device":0,"function":0},"luid":"0x00000000:0x0000a310"}),
            json!({"deviceKey":"pci:0x8086:0x56a0@3:0.0","bdf":{"bus":5,"device":0,"function":0},"luid":"0x00000000:0x0000a311"}),
        ];
        let target = json!({"deviceKey":"pci:0x8086:0x56a0@3:0.0"});
        let failure = resolve_encoder_target_from(&devices, &target, "obs_qsv11_av1", None).unwrap_err();
        assert!(matches!(failure, EncoderTargetFailure::Ambiguous { matches: 2, .. }), "{failure:?}");
        let diagnostic = failure.diagnostic("obs_qsv11_av1");
        assert!(diagnostic.contains("ambiguous"), "{diagnostic}");
        assert!(diagnostic.contains("matches=2"), "{diagnostic}");
        assert!(failure.message("auto").contains("matched 2 adapters"));
    }

    #[test]
    fn early_stop_message_is_bounded_and_requires_a_failure_signal() {
        assert!(early_stop_error(6_000, Some(-8), Some("boom")).is_none());
        assert!(early_stop_error(1_000, Some(0), Some("stopped")).is_none());
        assert!(early_stop_error(1_000, None, None).is_none());
        let message = early_stop_error(1_200, Some(-8), Some("encoder failed")).unwrap();
        assert!(message.contains("after 1200 ms"), "{message}");
        assert!(message.contains("encoder failed (code -8)"), "{message}");
        let long = "x".repeat(2_000);
        assert!(early_stop_error(1_000, None, Some(&long)).unwrap().chars().count() <= EARLY_STOP_MAX_CHARS);
    }

    #[test]
    fn early_stop_sets_one_error_and_a_later_stop_does_not_repeat_it() {
        let emissions: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = emissions.clone();
        let engine = RecordingEngine::new(Box::new(move |state| sink.lock().unwrap().push(state)), Box::new(|_| {}), Box::new(|_| {}));
        {
            let mut core = engine.inner.core.lock().unwrap();
            core.active.insert("video".into(), Recorder {
                identifier: 7, recorder_type: RECORDER_VIDEO, mode: "video".into(), ready: true,
                session_id: "video:7".into(), started_at: now_ms() - 1_200, output_path: None,
                settings: json!({}), cancel_requested: false, stop_in_flight: false, started_after_cancel: false,
            });
            EngineInner::refresh_capture(&mut core);
        }
        assert_eq!(engine.snapshot()["running"], true);
        engine.inner.handle_message(json!({"event":EVENT_RECORDING_STOPPED,"identifier":7,"code":-8,"desc":"encoder failed"}));
        let state = engine.snapshot();
        assert_eq!(state["running"], false);
        let error = state["error"].as_str().expect("early stop must explain itself").to_owned();
        assert!(error.contains("Recording stopped by the engine after"), "{error}");
        assert!(error.contains("encoder failed (code -8)"), "{error}");
        assert_eq!(error.matches("Recording stopped by the engine").count(), 1);
        // A second STOPPED event has no recorder to reconcile and must not rewrite the error.
        engine.inner.handle_message(json!({"event":EVENT_RECORDING_STOPPED,"identifier":7,"code":-8,"desc":"second stop"}));
        assert_eq!(engine.snapshot()["error"].as_str(), Some(error.as_str()));
    }

    #[test]
    fn stop_timeout_clears_the_latch_removes_the_recorder_and_kills_a_hung_child() {
        let engine = RecordingEngine::new(Box::new(|_| {}), Box::new(|_| {}), Box::new(|_| {}));
        // A child that never speaks the protocol and ignores the STOP command.
        let mut child = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", "Start-Sleep -Seconds 60"])
            .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())
            .spawn().expect("hung child fixture");
        let stdin = child.stdin.take().expect("hung child stdin");
        *engine.inner.stdin.lock().unwrap() = Some(stdin);
        *engine.inner.child.lock().unwrap() = Some(child);
        let recorder = Recorder {
            identifier: 42, recorder_type: RECORDER_VIDEO, mode: "video".into(), ready: true,
            session_id: "video:42".into(), started_at: now_ms(), output_path: None,
            settings: json!({}), cancel_requested: false, stop_in_flight: false, started_after_cancel: false,
        };
        {
            let mut core = engine.inner.core.lock().unwrap();
            core.active.insert("video".into(), recorder.clone());
            EngineInner::refresh_capture(&mut core);
        }
        assert_eq!(engine.snapshot()["running"], true);
        let error = engine.inner.stop_with_timeout(Some("video"), Duration::from_millis(150)).unwrap_err();
        assert!(error.timeout, "{error}");
        let state = engine.snapshot();
        assert_eq!(state["running"], false, "a timed-out stop must not leave the recorder active: {state}");
        assert_eq!(state["activeModes"]["video"], false);
        assert!(state["error"].as_str().unwrap_or_default().contains("timed out"), "{state}");
        assert!(engine.inner.core.lock().unwrap().active.is_empty());
        assert!(engine.inner.core.lock().unwrap().starting.is_empty());
        assert!(engine.inner.child.lock().unwrap().is_none(), "the hung child must be terminated");
        assert!(engine.inner.stdin.lock().unwrap().is_none());
        // A second stop must not report success for a recorder that is still active.
        let second = engine.inner.stop_with_timeout(Some("video"), Duration::from_millis(150)).unwrap();
        assert_eq!(second["running"], false);
        assert_eq!(second["activeModes"]["video"], false);
        engine.inner.kill_child();
    }

    #[test]
    fn encoder_demotion_persists_automatic_and_pushes_the_changed_settings() {
        let root = std::env::temp_dir().join(format!("arc-recording-demotion-{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&root).unwrap();
        let store = NativeStore::new(root.clone(), "advanced").unwrap();
        store.invoke("recording-save-settings",
            &wire::encode_json(&json!([{"encoderId":"obs_qsv11_vpl_hevc"}])).unwrap()).unwrap();
        assert_eq!(super::super::services::recording_settings(&store).unwrap()["encoderId"], "obs_qsv11_vpl_hevc");
        let pushes: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = pushes.clone();
        let engine = RecordingEngine::new(Box::new(|_| {}), Box::new(|_| {}),
            Box::new(move |payload| sink.lock().unwrap().push(payload)));
        let _ = diagnostic_log::take();
        engine.inner.record_encoder_demotion(&store, &json!("obs_qsv11_vpl_hevc"),
            "obs_qsv11_vpl_hevc", None, Some(-8));
        let settings = super::super::services::recording_settings(&store).unwrap();
        assert_eq!(settings["encoderId"], "automatic", "the persisted rewrite must stay");
        let pushed = pushes.lock().unwrap().clone();
        assert_eq!(pushed.len(), 1, "the changed settings must be pushed: {pushed:?}");
        assert_eq!(pushed[0]["settings"]["encoderId"], "automatic");
        assert!(pushed[0].get("demotedEncoder").is_none(), "the push carries only the settings document: {pushed:?}");
        assert!(engine.inner.core.lock().unwrap().demoted
            .contains(&encoder_demotion_key("obs_qsv11_vpl_hevc", None)));
        let state = engine.snapshot();
        let error = state["error"].as_str().unwrap_or_default();
        assert!(error.contains("code -8"), "{state}");
        assert!(error.contains("press record again"), "the demotion message must say the user has to start again: {state}");
        assert!(!error.contains("switched to Automatic"), "nothing starts automatically after a demotion: {state}");
        let log = diagnostic_log::take();
        assert!(log.iter().any(|line| line.contains("encoder-demoted") && line.contains("-8")), "{log:?}");
        std::fs::remove_dir_all(root).unwrap();
    }


    #[test]
    fn device_luid_threads_utilization_with_unified_precedence() {
        let os_only = json!({"luid":null,"osLuid":null,"utilizationLuid":"0x00000000:0x0000B390"});
        assert_eq!(device_luid(&os_only).as_deref(), Some("0x00000000:0x0000B390"));
        let malformed_first = json!({"osLuid":"junk","osController":{"luid":"bad"},"luid":"0x00000000:0x0000aaaa","utilizationLuid":"0x00000000:0x0000bbbb"});
        assert_eq!(device_luid(&malformed_first).as_deref(), Some("0x00000000:0x0000AAAA"));
        let os_controller = json!({"osLuid":null,"osController":{"luid":"0x00000000:0x00001111"},"luid":"0x00000000:0x00002222"});
        assert_eq!(device_luid(&os_controller).as_deref(), Some("0x00000000:0x00001111"));
        let adapter_luid = json!({"luid":"nope","adapterLuid":"0x00000000:0x00003333","utilizationLuid":"0x00000000:0x00004444"});
        assert_eq!(device_luid(&adapter_luid).as_deref(), Some("0x00000000:0x00003333"));
        let none = json!({"osLuid":42,"utilizationLuid":"nope"});
        assert_eq!(device_luid(&none), None);
    }

    #[test]
    fn os_only_resolution_target_carries_the_luid() {
        let devices = vec![json!({"deviceKey":"pci:0x8086:0xb390@0:2.0","name":"Arc B390","bdf":{"bus":0,"device":2,"function":0},"luid":null,"osLuid":null,"utilizationLuid":"0x00000000:0x0000B390"})];
        let target = json!({"deviceKey":"pci:0x8086:0xb390@0:2.0"});
        let resolution = resolve_encoder_target_from(&devices, &target, "obs_qsv11_av1", None).unwrap();
        assert_eq!(resolution.target["luid"], "0x00000000:0x0000B390");
    }

    #[test]
    fn start_payload_never_emits_a_bdf_only_adapter_target() {
        let base = |target: Value| json!({
            "resolution":"1080p","fps":60,"encoderId":"automatic","runtimeEncoderId":"obs_qsv11_av1",
            "rateControl":"CBR","bitrateKbps":6000,"maxBitrateKbps":6000,"rateControlQuality":23,
            "encoderTarget":target.clone(),"runtimeAdapterTarget":target,
            "audio":{},
        });
        let bdf_only = base(json!({"deviceKey":"pci:0x8086:0xb390@0:2.0","bdf":{"domain":0,"bus":0,"device":2,"function":0}}));
        let payload = build_start_payload(&bdf_only, "C:\\clips\\out.mp4", RECORDER_VIDEO);
        assert!(payload["video_settings"].get("adapter_target").is_none(), "{payload}");
        assert!(payload["video_settings"]["video_encoder"].get("adapter_target").is_none(), "{payload}");
        let malformed = base(json!({"deviceKey":"k","bdf":{"domain":0,"bus":0,"device":2,"function":0},"luid":"junk"}));
        let payload = build_start_payload(&malformed, "C:\\clips\\out.mp4", RECORDER_VIDEO);
        assert!(payload["video_settings"].get("adapter_target").is_none(), "{payload}");
        let with_luid = base(json!({"deviceKey":"pci:0x8086:0xb390@0:2.0","luid":"0x00000000:0x0000B390"}));
        let payload = build_start_payload(&with_luid, "C:\\clips\\out.mp4", RECORDER_VIDEO);
        assert_eq!(payload["video_settings"]["adapter_target"], json!({"luid":"0x00000000:0x0000B390"}));
        assert_eq!(payload["video_settings"]["video_encoder"]["adapter_target"], json!({"luid":"0x00000000:0x0000B390"}));
    }

    #[test]
    fn explicit_unresolved_luid_message_mentions_try_automatic() {
        assert!(unresolved_luid_message("arc-gpu-encoder:v1:xxx").contains("Try Automatic"));
        let failure = EncoderTargetFailure::NoMatch { searched: TargetProbe { device_key: Some("k".into()), bdf: None, luid: None } };
        assert!(failure.message("sel").contains("Try Automatic"), "{}", failure.message("sel"));
    }

    #[test]
    fn soft_variant_is_emitted_only_when_probe_usable() {
        let texture_only = vec![json!({"type":"obs_qsv11_av1","valid":true})];
        assert_eq!(validated_runtime_encoder("obs_qsv11_av1", Some("obs_qsv11_av1_soft"), &texture_only).unwrap(), "obs_qsv11_av1");
        let with_soft = vec![json!({"type":"obs_qsv11_av1","valid":true}), json!({"type":"obs_qsv11_av1_soft","valid":true})];
        assert_eq!(validated_runtime_encoder("obs_qsv11_av1", Some("obs_qsv11_av1_soft"), &with_soft).unwrap(), "obs_qsv11_av1_soft");
        let demoted_soft = vec![
            json!({"type":"obs_qsv11_av1_soft","valid":true,"probeValid":false,"startTested":true,"startSupported":false}),
            json!({"type":"obs_qsv11_av1","probeValid":true}),
        ];
        assert_eq!(validated_runtime_encoder("obs_qsv11_av1", Some("obs_qsv11_av1_soft"), &demoted_soft).unwrap(), "obs_qsv11_av1");
        let error = validated_runtime_encoder("obs_qsv11_av1", Some("obs_qsv11_av1_soft"), &[]).unwrap_err();
        assert!(error.contains("obs_qsv11_av1_soft") && error.contains("not reported usable"), "{error}");
    }

    #[test]
    fn generic_engine_desc_surfaces_the_numeric_code() {
        assert_eq!(engine_error_message(Some(""), Some(-8)), "Recording failed (engine error -8)");
        assert_eq!(engine_error_message(Some("command failed"), Some(-8)), "Recording failed (engine error -8)");
        assert_eq!(engine_error_message(None, Some(-6)), "Recording failed (engine error -6)");
        assert_eq!(engine_error_message(Some("Encoder hardware busy"), Some(-8)), "Encoder hardware busy");
    }

    #[test]
    fn automatic_retry_candidates_follow_qsv_preference_and_deadline() {
        let encoders = vec![
            json!({"type":"obs_qsv_vpl_hevc_tex","valid":true}),
            json!({"type":"obs_qsv_vpl_av1","valid":true}),
            json!({"type":"obs_qsv11_av1","valid":true}),
            json!({"type":"obs_qsv_vpl_h264_tex","valid":false}),
        ];
        let tried: HashSet<String> = ["obs_qsv_vpl_hevc_tex".to_owned()].into_iter().collect();
        assert_eq!(next_automatic_candidate(&encoders, &tried).as_deref(), Some("obs_qsv_vpl_av1"));
        let tried_all: HashSet<String> = QSV_PREFERENCE.iter().map(|value| (*value).to_owned()).collect();
        assert_eq!(next_automatic_candidate(&encoders, &tried_all), None);
        let event_error = EngineError::event("boom".into(), Some(-999));
        assert!(should_retry_automatic(&event_error, true, Duration::from_secs(1), true));
        assert!(!should_retry_automatic(&event_error, true, Duration::from_secs(46), true), "the 45s deadline must stop retries");
        assert!(!should_retry_automatic(&event_error, false, Duration::from_secs(1), true), "explicit selections never retry in-loop");
        assert!(!should_retry_automatic(&event_error, true, Duration::from_secs(1), false));
        assert!(!should_retry_automatic(&EngineError::timeout(), true, Duration::from_secs(1), true));
        assert!(!should_retry_automatic(&EngineError::message("Ascent process exited (1)"), true, Duration::from_secs(1), true));
        assert_eq!(automatic_retry_timeout(Duration::from_secs(10)), Some(Duration::from_secs(15)));
        assert_eq!(automatic_retry_timeout(Duration::from_secs(40)), Some(Duration::from_secs(5)));
        assert_eq!(automatic_retry_timeout(Duration::from_secs(45)), None);
        // O-1 boundary: retries never start past the 45s deadline, while the
        // first attempt and explicit selections keep the full timeout.
        assert_eq!(automatic_attempt_timeout(true, true, Duration::from_secs(45)), None);
        assert_eq!(automatic_attempt_timeout(true, true, Duration::from_secs(46)), None);
        assert_eq!(automatic_attempt_timeout(true, true, Duration::from_secs(40)), Some(Duration::from_secs(5)));
        assert_eq!(automatic_attempt_timeout(true, true, Duration::from_secs(10)), Some(Duration::from_secs(15)));
        assert_eq!(automatic_attempt_timeout(true, false, Duration::from_secs(45)), Some(ASCENT_START_REQUEST_TIMEOUT));
        assert_eq!(automatic_attempt_timeout(false, true, Duration::from_secs(45)), Some(ASCENT_START_REQUEST_TIMEOUT));
    }

    #[test]
    fn normalized_target_skips_malformed_luid_keys() {
        // O-2: a malformed earlier LUID key must not shadow a valid later key.
        let valid = "0x00000000:0x0000B390";
        let target = normalized_target(Some(&json!({"luid": "garbage", "osLuid": valid})))
            .expect("valid osLuid wins over malformed luid");
        assert_eq!(target["luid"], json!(valid));
        let target = normalized_target(Some(&json!({"osLuid": "garbage", "utilizationLuid": valid})))
            .expect("valid utilizationLuid wins over malformed osLuid");
        assert_eq!(target["luid"], json!(valid));
        let target = normalized_target(Some(&json!({"luid": "garbage", "osController": {"luid": valid}})))
            .expect("osController luid wins when direct keys are malformed");
        assert_eq!(target["luid"], json!(valid));
        assert_eq!(normalized_target(Some(&json!({"luid": "garbage", "osLuid": "also-bad"}))), None,
            "all-malformed LUID keys yield no target");
        // Precedence preserved: the first valid key still wins.
        let target = normalized_target(Some(&json!({
            "luid": "0x00000000:0x00000001", "osLuid": valid }))).unwrap();
        assert_eq!(target["luid"], json!("0x00000000:0x00000001"));
    }

    #[test]
    fn stderr_tail_is_single_line_and_bounded() {
        let tail = append_stderr_tail("", &"word ".repeat(300));
        assert!(!tail.contains('\n') && !tail.contains('\r'), "tail must be single-line");
        assert!(tail.chars().count() <= STDERR_TAIL_MAX_CHARS, "tail must stay bounded");
        assert!(tail.ends_with("word"));
        let tail = append_stderr_tail(&tail, "final\nline\there");
        assert!(!tail.contains('\n') && !tail.contains('\t'));
        assert!(tail.ends_with("final line here"));
        assert_eq!(stderr_tail_for_log(&tail), tail);
    }

    #[test]
    #[ignore = "live read-only ascent-obs machine-info probe"]
    fn live_ascent_probe_reports_encoders_and_audio() {
        let root = std::env::var_os("APPDATA").map(PathBuf::from).unwrap().join("ArcPower");
        let store = NativeStore::new(root, "advanced").unwrap();
        let engine = RecordingEngine::new(Box::new(|_| {}), Box::new(|_| {}), Box::new(|_| {}));
        let state = engine.probe(&store).unwrap();
        assert_eq!(state["available"], true);
        assert_eq!(state["probeComplete"], true);
        assert!(!state["encoders"].as_array().unwrap().is_empty());
        let _ = engine.shutdown(&store);
    }

    #[test]
    #[ignore = "live Instant Replay start/stop check; captures the desktop for two seconds"]
    fn live_replay_start_and_stop() {
        let root = std::env::var_os("APPDATA").map(PathBuf::from).unwrap().join("ArcPower");
        let store = NativeStore::new(root, "advanced").unwrap();
        let engine = RecordingEngine::new(Box::new(|_| {}), Box::new(|_| {}), Box::new(|_| {}));
        let mut settings = super::super::services::recording_settings(&store).unwrap();
        settings["encoderId"] = json!("automatic");
        settings["replayLengthSec"] = json!(5);
        settings["captureTarget"] = json!({"type":"display","displayId":"primary","windowHandle":0,"processName":"","executablePath":"","windowTitle":"","windowClass":""});
        let state = engine.start(&store, &settings, "replay").expect("live replay start");
        assert_eq!(state["activeModes"]["replay"], true);
        std::thread::sleep(Duration::from_millis(2_000));
        let stopped = engine.stop(&store, Some("replay")).expect("live replay stop");
        assert_eq!(stopped["activeModes"]["replay"], false);
        let _ = engine.shutdown(&store);
    }
}
