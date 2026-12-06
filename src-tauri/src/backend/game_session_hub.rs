//! Foreground game-session collector. The host loop calls tick; all inputs
//! come through SessionEnvironment so the collector itself has no Win32 or
//! GPU side effects and can be fixture-tested.
use super::{
    game_candidate::canonical_exe_path,
    game_session_store::{SessionStore, StoredSession},
    game_session_tracker::{FpsSample, Observation, ProcessIdentity, SampleMetrics, SessionSummary, SessionTracker},
    native_store::NativeStore,
    postprocess_sharpening::ForegroundIdentity,
};
use serde_json::Value;
use std::sync::{Arc, Mutex};

const TICK_INTERVAL_MS: u64 = 1000;

/// Everything the collector needs from the live host. Implementations may
/// read Win32 foreground state, RTSS rows or a telemetry lane.
pub trait SessionEnvironment: Send + Sync {
    fn foreground(&self) -> Result<ForegroundIdentity, String>;
    /// (pid, fps, rolling-window 1% low) for the current foreground process.
    fn foreground_fps(&self) -> Option<(u32, f64, Option<f64>)>;
    fn sample(&self, device_id: u64) -> Option<Value>;
    fn catalog(&self) -> Result<Value, String>;
    fn selected_device(&self) -> u64;
    fn monotonic_ms(&self) -> u64;
    fn wall_ms(&self) -> u64;
}

struct HubState {
    tracker: SessionTracker,
    last_tick_ms: Option<u64>,
    sequence: u64,
}

pub struct GameSessionHub {
    _store: Arc<NativeStore>,
    environment: Arc<dyn SessionEnvironment>,
    sessions: SessionStore,
    state: Mutex<HubState>,
}

fn finite(value: Option<&Value>) -> Option<f64> {
    value?.as_f64().filter(|value| value.is_finite())
}

fn bytes(value: Option<&Value>) -> Option<u64> {
    if let Some(value) = value.and_then(Value::as_u64) { return Some(value); }
    value?.as_f64()
        .filter(|value| value.is_finite() && *value >= 0.0 && value.fract() == 0.0 && *value <= 9_007_199_254_740_991.0)
        .map(|value| value as u64)
}

fn metrics(sample: Option<&Value>, low1: Option<f64>) -> SampleMetrics {
    let sample = sample.unwrap_or(&Value::Null);
    SampleMetrics {
        temp_c: finite(sample.get("tempC")),
        power_w: finite(sample.get("powerW")),
        gpu_util_pct: finite(sample.get("gpuUtilPct")),
        vram_used_bytes: bytes(sample.get("gpuMemUsedBytes")),
        vram_total_bytes: bytes(sample.get("vramTotalBytes")),
        low1_pct: low1.filter(|value| value.is_finite() && *value >= 0.0),
    }
}

impl GameSessionHub {
    pub fn new(store: Arc<NativeStore>, environment: Arc<dyn SessionEnvironment>) -> Result<Self, String> {
        let sessions = SessionStore::new(store.root().to_path_buf())?;
        Ok(Self {
            _store: store,
            environment,
            sessions,
            state: Mutex::new(HubState { tracker: SessionTracker::default(), last_tick_ms: None, sequence: 0 }),
        })
    }

    #[cfg(test)]
    pub(crate) fn with_environment(store: Arc<NativeStore>, environment: Arc<dyn SessionEnvironment>) -> Result<Self, String> {
        Self::new(store, environment)
    }

    /// At most one observation per second. A completed session is persisted
    /// silently; collection failures end the current session instead of
    /// carrying it across an unknown foreground gap.
    pub fn tick(&self) {
        let Ok(mut state) = self.state.lock() else { return; };
        let now = self.environment.monotonic_ms();
        if state.last_tick_ms.is_some_and(|last| now.saturating_sub(last) < TICK_INTERVAL_MS) {
            return;
        }
        state.last_tick_ms = Some(now);
        let observation = self.observation(now);
        let summary = state.tracker.observe(observation);
        drop(state);
        if let Some(summary) = summary { self.persist(&summary); }
    }

    pub fn finish(&self) {
        let Ok(mut state) = self.state.lock() else { return; };
        let summary = state.tracker.finish();
        drop(state);
        if let Some(summary) = summary { self.persist(&summary); }
    }

    pub fn suspend(&self) {
        let Ok(mut state) = self.state.lock() else { return; };
        let summary = state.tracker.suspend();
        drop(state);
        if let Some(summary) = summary { self.persist(&summary); }
    }

    fn observation(&self, monotonic_ms: u64) -> Option<Observation> {
        let foreground = self.environment.foreground().ok()?;
        let foreground_path = canonical_exe_path(&Value::String(foreground.exe_path.clone()))?;
        let catalog = self.environment.catalog().ok()?;
        let catalog_path = catalog.get("catalog").and_then(Value::as_array)?
            .iter()
            .filter_map(|row| row.get("exePath").and_then(Value::as_str))
            .find(|path| path.eq_ignore_ascii_case(&foreground_path))?
            .to_owned();
        let pid = foreground.pid;
        let birth_token = foreground.creation_filetime.parse::<u64>().ok();
        let fps_row = self.environment.foreground_fps();
        let (fps, low1) = match (birth_token, fps_row) {
            (Some(birth_token), Some((fps_pid, value, low1))) if fps_pid == pid
                && value.is_finite() && value >= 0.0 =>
            {
                (Some(FpsSample {
                    verified_identity: Some(ProcessIdentity { pid, birth_token }),
                    fps: value,
                }), low1)
            }
            _ => (None, None),
        };
        let device_id = self.environment.selected_device();
        let sample = self.environment.sample(device_id);
        let device_key = sample.as_ref()
            .and_then(|sample| sample.get("deviceKey").and_then(Value::as_str))
            .map(str::to_owned)
            .or_else(|| Some(device_id.to_string()));
        Some(Observation {
            monotonic_ms,
            // The tracker requires the catalog and foreground paths to be the
            // same string. The catalog value is authoritative and already the
            // canonical form the renderer persists.
            catalog_path: catalog_path.clone(),
            foreground_path: catalog_path,
            identity: ProcessIdentity { pid, birth_token: birth_token.unwrap_or(0) },
            device_key,
            fps,
            metrics: metrics(sample.as_ref(), low1),
        })
    }

    fn persist(&self, summary: &SessionSummary) {
        let end_ms = self.environment.wall_ms();
        let sequence = match self.state.lock() {
            Ok(mut state) => {
                let sequence = state.sequence;
                state.sequence = state.sequence.wrapping_add(1);
                sequence
            }
            Err(_) => 0,
        };
        let session = StoredSession {
            id: format!("{:016x}{:016x}{:016x}{:016x}", end_ms, summary.duration_ms, sequence, rand::random::<u64>()),
            catalog_path: summary.catalog_path.clone(),
            end_ms,
            duration_ms: summary.duration_ms,
            fps_sample_count: summary.fps_sample_count,
            sampled_mean_fps: summary.sampled_mean_fps,
            device_key: summary.device_key.clone(),
            sampled_min_fps: summary.sampled_min_fps,
            sampled_max_fps: summary.sampled_max_fps,
            sampled_low1_pct: summary.sampled_low1_pct,
            gpu_temp_c: summary.gpu_temp_c,
            power_w: summary.power_w,
            gpu_util_pct: summary.gpu_util_pct,
            vram_peak_bytes: summary.vram_peak_bytes,
            vram_total_bytes: summary.vram_total_bytes,
        };
        if let Err(error) = self.sessions.append(&session) {
            eprintln!("[game-session] completed session could not be saved: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{path::PathBuf, sync::Arc};

    const WALL: u64 = 1_700_000_000_000;

    struct FakeState {
        foreground: Result<ForegroundIdentity, String>,
        fps: Option<(u32, f64, Option<f64>)>,
        sample: Option<Value>,
        device: u64,
        monotonic: u64,
        foreground_calls: u64,
    }

    struct FakeEnvironment { state: Mutex<FakeState> }
    impl FakeEnvironment {
        fn new() -> Self {
            Self { state: Mutex::new(FakeState {
                foreground: Ok(game_identity("C:\\Games\\Game.exe")),
                fps: None,
                sample: None,
                device: 7,
                monotonic: 0,
                foreground_calls: 0,
            }) }
        }
        fn set_foreground(&self, identity: Result<ForegroundIdentity, String>) {
            self.state.lock().unwrap().foreground = identity;
        }
        fn set_monotonic(&self, value: u64) { self.state.lock().unwrap().monotonic = value; }
        fn set_fps(&self, fps: Option<(u32, f64, Option<f64>)>) { self.state.lock().unwrap().fps = fps; }
        fn set_sample(&self, sample: Option<Value>) { self.state.lock().unwrap().sample = sample; }
        fn foreground_calls(&self) -> u64 { self.state.lock().unwrap().foreground_calls }
    }
    impl SessionEnvironment for FakeEnvironment {
        fn foreground(&self) -> Result<ForegroundIdentity, String> {
            let mut state = self.state.lock().unwrap();
            state.foreground_calls += 1;
            state.foreground.clone()
        }
        fn foreground_fps(&self) -> Option<(u32, f64, Option<f64>)> { self.state.lock().unwrap().fps }
        fn sample(&self, _device_id: u64) -> Option<Value> { self.state.lock().unwrap().sample.clone() }
        fn catalog(&self) -> Result<Value, String> {
            Ok(json!({"catalog":[{"exePath":"c:\\games\\game.exe"},{"exePath":"c:\\games\\other.exe"}],"settings":[]}))
        }
        fn selected_device(&self) -> u64 { self.state.lock().unwrap().device }
        fn monotonic_ms(&self) -> u64 { self.state.lock().unwrap().monotonic }
        fn wall_ms(&self) -> u64 { WALL }
    }

    fn game_identity(exe: &str) -> ForegroundIdentity {
        ForegroundIdentity { pid: 4242, exe_path: exe.into(), creation_filetime: "1234".into(), host_descendant: false }
    }

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("arc-game-session-hub-{:032x}", rand::random::<u128>()));
            std::fs::create_dir(&root).unwrap();
            Self(root)
        }
        fn store(&self) -> Arc<NativeStore> { Arc::new(NativeStore::new(self.0.clone(), "advanced").unwrap()) }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            if self.0.parent() == Some(std::env::temp_dir().as_path()) { let _ = std::fs::remove_dir_all(&self.0); }
        }
    }

    fn hub(temp: &Temp, environment: Arc<FakeEnvironment>) -> GameSessionHub {
        GameSessionHub::with_environment(temp.store(), environment).unwrap()
    }

    fn stored(temp: &Temp) -> Vec<StoredSession> {
        SessionStore::new(temp.0.clone()).unwrap().list().unwrap()
    }

    #[test]
    fn completed_session_is_appended_without_identity_fields() {
        let temp = Temp::new();
        let environment = Arc::new(FakeEnvironment::new());
        environment.set_sample(Some(json!({"tempC":55.0,"powerW":120.0,"gpuUtilPct":88.0,"gpuMemUsedBytes":1024,"vramTotalBytes":2048})));
        environment.set_fps(Some((4242, 60.0, Some(40.0))));
        let hub = hub(&temp, environment.clone());
        hub.tick();
        environment.set_monotonic(1000);
        hub.tick();
        environment.set_monotonic(2000);
        hub.tick();
        environment.set_foreground(Err("no foreground".into()));
        environment.set_monotonic(3000);
        hub.tick();
        let rows = stored(&temp);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].catalog_path, "c:\\games\\game.exe");
        assert_eq!(rows[0].duration_ms, 2000);
        assert_eq!(rows[0].end_ms, WALL);
        assert_eq!(rows[0].fps_sample_count, 2);
        assert_eq!(rows[0].sampled_low1_pct, Some(40.0));
        assert_eq!(rows[0].gpu_temp_c.count, 2);
        assert_eq!(rows[0].vram_peak_bytes, Some(1024));
        let raw = serde_json::to_string(&rows[0]).unwrap();
        assert!(!raw.contains("pid") && !raw.contains("birth"));
    }

    #[test]
    fn a_different_executable_ends_the_previous_session() {
        let temp = Temp::new();
        let environment = Arc::new(FakeEnvironment::new());
        let hub = hub(&temp, environment.clone());
        hub.tick();
        environment.set_monotonic(1000);
        hub.tick();
        environment.set_foreground(Ok(game_identity("C:\\Games\\Other.exe")));
        environment.set_monotonic(2000);
        hub.tick();
        assert_eq!(stored(&temp).len(), 1);
        assert_eq!(stored(&temp)[0].catalog_path, "c:\\games\\game.exe");
        environment.set_monotonic(3000);
        hub.tick();
        hub.finish();
        let rows = stored(&temp);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].catalog_path, "c:\\games\\other.exe");
    }

    #[test]
    fn a_non_catalog_foreground_records_nothing() {
        let temp = Temp::new();
        let environment = Arc::new(FakeEnvironment::new());
        environment.set_foreground(Ok(game_identity("C:\\Games\\Unknown.exe")));
        let hub = hub(&temp, environment.clone());
        hub.tick();
        environment.set_monotonic(1000);
        hub.tick();
        environment.set_monotonic(2000);
        hub.tick();
        hub.finish();
        assert!(stored(&temp).is_empty());
    }

    #[test]
    fn suspend_persists_the_active_session_once() {
        let temp = Temp::new();
        let environment = Arc::new(FakeEnvironment::new());
        let hub = hub(&temp, environment.clone());
        hub.tick();
        environment.set_monotonic(1000);
        hub.tick();
        environment.set_monotonic(2000);
        hub.tick();
        hub.finish();
        hub.finish();
        let rows = stored(&temp);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].duration_ms, 2000);
    }

    #[test]
    fn ticks_inside_the_throttle_window_are_skipped() {
        let temp = Temp::new();
        let environment = Arc::new(FakeEnvironment::new());
        let hub = hub(&temp, environment.clone());
        hub.tick();
        environment.set_monotonic(999);
        hub.tick();
        environment.set_monotonic(1000);
        hub.tick();
        assert_eq!(environment.foreground_calls(), 2);
    }

    #[test]
    fn invalid_creation_filetime_still_tracks_duration_without_fps() {
        let temp = Temp::new();
        let environment = Arc::new(FakeEnvironment::new());
        let mut identity = game_identity("C:\\Games\\Game.exe");
        identity.creation_filetime = "not-a-number".into();
        environment.set_foreground(Ok(identity));
        environment.set_fps(Some((4242, 60.0, Some(40.0))));
        let hub = hub(&temp, environment.clone());
        hub.tick();
        environment.set_monotonic(1000);
        hub.tick();
        hub.finish();
        let rows = stored(&temp);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].duration_ms, 1000);
        assert_eq!(rows[0].fps_sample_count, 0);
    }
}
