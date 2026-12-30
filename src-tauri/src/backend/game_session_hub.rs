//! Per-game session collector. The host loop calls tick; all inputs come
//! through SessionEnvironment so the collector itself has no Win32 or GPU side
//! effects and can be fixture-tested.
//!
//! A session follows one catalogued game **process**, not the foreground
//! window. The tick enumerates running processes, keeps the tracked identity
//! alive while the process exists (including while alt-tabbed, on another
//! monitor or in a loading screen), and ends it when that identity disappears.
//! Only the focus-gated inputs (FPS and telemetry) are still sampled while the
//! game owns the foreground; duration is the process lifetime.
use super::{
    game_candidate::canonical_exe_path,
    game_session_store::{SessionStore, StoredSession},
    game_session_tracker::{FpsSample, Observation, ProcessIdentity, SampleMetrics, SessionSummary, SessionTracker},
    native_store::NativeStore,
    postprocess_sharpening::ForegroundIdentity,
    process_scan::ProcessSnapshot,
};
use serde_json::Value;
use std::sync::{Arc, Mutex};

const TICK_INTERVAL_MS: u64 = 1000;
/// FILETIME counts 100 ns ticks from 1601-01-01; Unix milliseconds start 1970.
const FILETIME_UNIX_EPOCH_100NS: u64 = 11_644_473_600_000 * 10_000;

/// Everything the collector needs from the live host. Implementations may
/// read Win32 foreground state, enumerate processes, read RTSS rows or a
/// telemetry lane.
pub trait SessionEnvironment: Send + Sync {
    fn foreground(&self) -> Result<ForegroundIdentity, String>;
    /// (pid, fps, rolling-window 1% low) for the current foreground process.
    fn foreground_fps(&self) -> Option<(u32, f64, Option<f64>)>;
    /// Every running process, read-only. Includes background games.
    fn running_processes(&self) -> Vec<ProcessSnapshot>;
    fn sample(&self, device_id: u64) -> Option<Value>;
    fn catalog(&self) -> Result<Value, String>;
    fn selected_device(&self) -> u64;
    fn monotonic_ms(&self) -> u64;
    fn wall_ms(&self) -> u64;
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Tracked {
    catalog_path: String,
    identity: ProcessIdentity,
}

struct HubState {
    tracker: SessionTracker,
    last_tick_ms: Option<u64>,
    sequence: u64,
    tracked: Option<Tracked>,
}

struct Selection {
    observation: Option<Observation>,
    tracked: Option<Tracked>,
}

struct Candidate {
    catalog_path: String,
    identity: ProcessIdentity,
    age_ms: Option<u64>,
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

/// Age of a process from its creation FILETIME at `wall_ms`. `None` when the
/// stamp is missing/unparseable or lies in the future (clock skew), so the
/// session simply starts at its first observation instead of guessing.
fn process_age_ms(creation_filetime: &str, wall_ms: u64) -> Option<u64> {
    let filetime = creation_filetime.parse::<u64>().ok()?;
    if filetime <= FILETIME_UNIX_EPOCH_100NS { return None; }
    let created_ms = (filetime - FILETIME_UNIX_EPOCH_100NS) / 10_000;
    wall_ms.checked_sub(created_ms)
}

fn catalog_paths(catalog: &Value) -> Vec<String> {
    catalog.get("catalog").and_then(Value::as_array).map(|rows| {
        rows.iter()
            .filter_map(|row| row.get("exePath").and_then(Value::as_str))
            .map(str::to_owned)
            .collect()
    }).unwrap_or_default()
}

fn identity_of(snapshot: &ProcessSnapshot) -> ProcessIdentity {
    ProcessIdentity {
        pid: snapshot.pid,
        birth_token: snapshot.creation_filetime.parse::<u64>().unwrap_or(0),
    }
}

impl GameSessionHub {
    pub fn new(store: Arc<NativeStore>, environment: Arc<dyn SessionEnvironment>) -> Result<Self, String> {
        let sessions = SessionStore::new(store.root().to_path_buf())?;
        Ok(Self {
            _store: store,
            environment,
            sessions,
            state: Mutex::new(HubState {
                tracker: SessionTracker::default(),
                last_tick_ms: None,
                sequence: 0,
                tracked: None,
            }),
        })
    }

    #[cfg(test)]
    pub(crate) fn with_environment(store: Arc<NativeStore>, environment: Arc<dyn SessionEnvironment>) -> Result<Self, String> {
        Self::new(store, environment)
    }

    /// At most one observation per second. A completed session is persisted
    /// silently. The tracked process identity is re-checked every tick, so a
    /// focus change only stops the focus-gated samples; it does not split the
    /// session.
    pub fn tick(&self) {
        let Ok(mut state) = self.state.lock() else { return; };
        let now = self.environment.monotonic_ms();
        if state.last_tick_ms.is_some_and(|last| now.saturating_sub(last) < TICK_INTERVAL_MS) {
            return;
        }
        state.last_tick_ms = Some(now);
        let selection = self.select(now, state.tracked.as_ref());
        let summary = state.tracker.observe(now, selection.observation);
        state.tracked = selection.tracked;
        drop(state);
        if let Some(summary) = summary { self.persist(&summary); }
    }

    /// The host is exiting while the game may still be running: finalise at
    /// the host's last instant with the full elapsed lifetime.
    pub fn finish(&self) {
        let Ok(mut state) = self.state.lock() else { return; };
        let now = self.environment.monotonic_ms();
        let summary = state.tracker.finish(now);
        state.tracked = None;
        drop(state);
        if let Some(summary) = summary { self.persist(&summary); }
    }

    /// Machine suspend. The open session is reported up to now; the tracker
    /// stops backdating the next session so the pre-suspend lifetime is not
    /// counted twice if the game process survives the sleep.
    pub fn suspend(&self) {
        let Ok(mut state) = self.state.lock() else { return; };
        let now = self.environment.monotonic_ms();
        let summary = state.tracker.suspend(now);
        state.tracked = None;
        drop(state);
        if let Some(summary) = summary { self.persist(&summary); }
    }

    /// Choose the one process this collector follows. An open session keeps
    /// its identity while the process exists; otherwise prefer the foreground
    /// catalogued game, then the longest-running candidate.
    fn select(&self, now_ms: u64, tracked: Option<&Tracked>) -> Selection {
        let catalog = self.environment.catalog().ok();
        let paths = catalog.as_ref().map(catalog_paths).unwrap_or_default();
        // An empty catalog with no open session has nothing to match and no
        // process to keep alive: skip the foreground read and the process
        // enumeration for this tick. An open tracked session still runs the
        // normal path so a transient catalog failure or edit cannot split it.
        if paths.is_empty() && tracked.is_none() {
            return Selection { observation: None, tracked: None };
        }
        let foreground = self.environment.foreground().ok();
        let running = self.environment.running_processes();
        let wall_ms = self.environment.wall_ms();

        let mut candidates = Vec::new();
        if !paths.is_empty() {
            for process in &running {
                let Some(path) = canonical_exe_path(&Value::String(process.exe_path.clone())) else { continue; };
                let Some(catalog_path) = paths.iter().find(|candidate| candidate.eq_ignore_ascii_case(&path)).cloned() else { continue; };
                candidates.push(Candidate {
                    catalog_path,
                    identity: identity_of(process),
                    age_ms: process_age_ms(&process.creation_filetime, wall_ms),
                });
            }
        }
        // A protected process may be missing from the enumeration; the
        // foreground identity is an independent read of the same game.
        if let Some(foreground) = foreground.as_ref() {
            if let Some(path) = canonical_exe_path(&Value::String(foreground.exe_path.clone())) {
                if let Some(catalog_path) = paths.iter().find(|candidate| candidate.eq_ignore_ascii_case(&path)).cloned() {
                    let identity = ProcessIdentity {
                        pid: foreground.pid,
                        birth_token: foreground.creation_filetime.parse::<u64>().unwrap_or(0),
                    };
                    if !candidates.iter().any(|candidate| candidate.identity == identity) {
                        candidates.push(Candidate {
                            catalog_path,
                            identity,
                            age_ms: process_age_ms(&foreground.creation_filetime, wall_ms),
                        });
                    }
                }
            }
        }
        // The open session keeps running even through a transient catalog
        // read failure or a catalog edit, as long as the same process lives.
        if let Some(tracked) = tracked {
            let still_running = running.iter().any(|process| {
                identity_of(process) == tracked.identity
                    && canonical_exe_path(&Value::String(process.exe_path.clone()))
                        .is_some_and(|path| path.eq_ignore_ascii_case(&tracked.catalog_path))
            });
            if still_running && !candidates.iter().any(|candidate| candidate.identity == tracked.identity) {
                candidates.push(Candidate {
                    catalog_path: tracked.catalog_path.clone(),
                    identity: tracked.identity.clone(),
                    age_ms: None,
                });
            }
        }

        let foreground_identity = foreground.as_ref().map(|foreground| ProcessIdentity {
            pid: foreground.pid,
            birth_token: foreground.creation_filetime.parse::<u64>().unwrap_or(0),
        });
        let chosen = tracked
            .and_then(|tracked| candidates.iter().find(|candidate| candidate.identity == tracked.identity))
            .or_else(|| foreground_identity.as_ref().and_then(|identity| {
                candidates.iter().find(|candidate| &candidate.identity == identity)
            }))
            .or_else(|| candidates.iter().max_by_key(|candidate| candidate.age_ms.unwrap_or(0)));

        let Some(chosen) = chosen else {
            return Selection { observation: None, tracked: None };
        };
        let observation = self.observation(chosen, foreground.as_ref(), now_ms);
        Selection {
            observation: Some(observation),
            tracked: Some(Tracked {
                catalog_path: chosen.catalog_path.clone(),
                identity: chosen.identity.clone(),
            }),
        }
    }

    fn observation(&self, candidate: &Candidate, foreground: Option<&ForegroundIdentity>, now_ms: u64) -> Observation {
        let identity = candidate.identity.clone();
        // A readable creation stamp is the identity proof used for FPS. When
        // the stamp is unreadable (birth token 0) the pid alone decides focus,
        // but no FPS sample can be verified.
        let verified_birth = foreground.and_then(|foreground| {
            foreground.creation_filetime.parse::<u64>().ok().map(|birth| (foreground.pid, birth))
        });
        let in_focus = verified_birth.is_some_and(|(pid, birth)| {
            pid == identity.pid && (identity.birth_token == 0 || birth == identity.birth_token)
        });
        let device_id = self.environment.selected_device();
        let sample = self.environment.sample(device_id);
        let device_key = sample.as_ref()
            .and_then(|sample| sample.get("deviceKey").and_then(Value::as_str))
            .map(str::to_owned)
            .or_else(|| Some(device_id.to_string()));
        let (fps, low1) = match (in_focus, self.environment.foreground_fps()) {
            (true, Some((fps_pid, value, low1)))
                if identity.birth_token != 0 && fps_pid == identity.pid
                    && value.is_finite() && value >= 0.0 => (
                Some(FpsSample { verified_identity: Some(identity.clone()), fps: value }),
                low1,
            ),
            _ => (None, None),
        };
        // Telemetry is a device-wide lane. Keep it on the same meaning it had
        // before: a sample of the game while it was in focus, not an average
        // over a background game's idle time.
        let metrics = if in_focus { metrics(sample.as_ref(), low1) } else { SampleMetrics::default() };
        Observation {
            monotonic_ms: now_ms,
            catalog_path: candidate.catalog_path.clone(),
            identity,
            device_key,
            fps,
            metrics,
            in_focus,
            process_age_ms: candidate.age_ms,
        }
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
            focus_ms: Some(summary.focus_ms),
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
        running: Vec<ProcessSnapshot>,
        catalog: Value,
        fps: Option<(u32, f64, Option<f64>)>,
        sample: Option<Value>,
        device: u64,
        monotonic: u64,
        foreground_calls: u64,
        running_calls: u64,
    }

    struct FakeEnvironment { state: Mutex<FakeState> }
    impl FakeEnvironment {
        fn new() -> Self {
            Self { state: Mutex::new(FakeState {
                foreground: Ok(game_identity("C:\\Games\\Game.exe")),
                running: vec![snapshot(4242, "C:\\Games\\Game.exe", "1234")],
                catalog: json!({"catalog":[{"exePath":"c:\\games\\game.exe"},{"exePath":"c:\\games\\other.exe"}],"settings":[]}),
                fps: None,
                sample: None,
                device: 7,
                monotonic: 0,
                foreground_calls: 0,
                running_calls: 0,
            }) }
        }
        fn set_foreground(&self, identity: Result<ForegroundIdentity, String>) {
            self.state.lock().unwrap().foreground = identity;
        }
        fn set_running(&self, running: Vec<ProcessSnapshot>) {
            self.state.lock().unwrap().running = running;
        }
        fn set_catalog(&self, catalog: Value) { self.state.lock().unwrap().catalog = catalog; }
        fn set_monotonic(&self, value: u64) { self.state.lock().unwrap().monotonic = value; }
        fn set_fps(&self, fps: Option<(u32, f64, Option<f64>)>) { self.state.lock().unwrap().fps = fps; }
        fn set_sample(&self, sample: Option<Value>) { self.state.lock().unwrap().sample = sample; }
        fn foreground_calls(&self) -> u64 { self.state.lock().unwrap().foreground_calls }
        fn running_calls(&self) -> u64 { self.state.lock().unwrap().running_calls }
    }
    impl SessionEnvironment for FakeEnvironment {
        fn foreground(&self) -> Result<ForegroundIdentity, String> {
            let mut state = self.state.lock().unwrap();
            state.foreground_calls += 1;
            state.foreground.clone()
        }
        fn foreground_fps(&self) -> Option<(u32, f64, Option<f64>)> { self.state.lock().unwrap().fps }
        fn running_processes(&self) -> Vec<ProcessSnapshot> {
            let mut state = self.state.lock().unwrap();
            state.running_calls += 1;
            state.running.clone()
        }
        fn sample(&self, _device_id: u64) -> Option<Value> { self.state.lock().unwrap().sample.clone() }
        fn catalog(&self) -> Result<Value, String> { Ok(self.state.lock().unwrap().catalog.clone()) }
        fn selected_device(&self) -> u64 { self.state.lock().unwrap().device }
        fn monotonic_ms(&self) -> u64 { self.state.lock().unwrap().monotonic }
        fn wall_ms(&self) -> u64 { WALL + self.state.lock().unwrap().monotonic }
    }

    fn game_identity(exe: &str) -> ForegroundIdentity {
        ForegroundIdentity { pid: 4242, exe_path: exe.into(), creation_filetime: "1234".into(), host_descendant: false }
    }

    fn identity_with_creation(exe: &str, creation: &str) -> ForegroundIdentity {
        ForegroundIdentity { pid: 4242, exe_path: exe.into(), creation_filetime: creation.into(), host_descendant: false }
    }

    fn filetime_at(wall_ms: u64) -> String {
        ((wall_ms + FILETIME_UNIX_EPOCH_100NS / 10_000) * 10_000).to_string()
    }

    fn filetime_ago(age_ms: u64) -> String {
        filetime_at(WALL.saturating_sub(age_ms))
    }

    fn snapshot(pid: u32, exe: &str, creation: &str) -> ProcessSnapshot {
        ProcessSnapshot { pid, exe_path: exe.into(), creation_filetime: creation.into() }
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
        environment.set_running(Vec::new());
        environment.set_foreground(Err("no foreground".into()));
        environment.set_monotonic(3000);
        hub.tick();
        let rows = stored(&temp);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].catalog_path, "c:\\games\\game.exe");
        assert_eq!(rows[0].duration_ms, 3000);
        assert_eq!(rows[0].focus_ms, Some(3000));
        assert_eq!(rows[0].end_ms, WALL + 3000);
        assert_eq!(rows[0].fps_sample_count, 3);
        assert_eq!(rows[0].sampled_low1_pct, Some(40.0));
        assert_eq!(rows[0].gpu_temp_c.count, 3);
        assert_eq!(rows[0].vram_peak_bytes, Some(1024));
        let raw = serde_json::to_string(&rows[0]).unwrap();
        assert!(!raw.contains("pid") && !raw.contains("birth"));
    }

    #[test]
    fn alt_tab_keeps_one_session_and_duration_running() {
        let temp = Temp::new();
        let environment = Arc::new(FakeEnvironment::new());
        environment.set_fps(Some((4242, 144.0, Some(120.0))));
        let hub = hub(&temp, environment.clone());
        hub.tick();
        environment.set_monotonic(1000);
        hub.tick();
        // Alt-tab: the game is no longer foreground, but the process lives.
        environment.set_foreground(Err("no foreground".into()));
        environment.set_monotonic(2000);
        hub.tick();
        environment.set_monotonic(60_000);
        hub.tick();
        environment.set_foreground(Ok(game_identity("C:\\Games\\Game.exe")));
        environment.set_monotonic(61_000);
        hub.tick();
        environment.set_monotonic(62_000);
        hub.finish();
        let rows = stored(&temp);
        assert_eq!(rows.len(), 1, "alt-tabbing must not split the session");
        assert_eq!(rows[0].duration_ms, 62_000);
        assert_eq!(rows[0].focus_ms, Some(3000));
        assert_eq!(rows[0].fps_sample_count, 3);
    }

    #[test]
    fn process_exit_finalises_with_the_elapsed_lifetime() {
        let temp = Temp::new();
        let environment = Arc::new(FakeEnvironment::new());
        let hub = hub(&temp, environment.clone());
        for time in [0, 1_000, 2_000] {
            environment.set_monotonic(time);
            hub.tick();
        }
        environment.set_running(Vec::new());
        environment.set_foreground(Err("no foreground".into()));
        environment.set_monotonic(120_000);
        hub.tick();
        let rows = stored(&temp);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].duration_ms, 120_000);
    }

    #[test]
    fn a_game_already_running_at_app_start_is_capped_at_the_host_start() {
        let temp = Temp::new();
        let environment = Arc::new(FakeEnvironment::new());
        let creation = filetime_ago(60 * 60 * 1000);
        environment.set_running(vec![snapshot(4242, "C:\\Games\\Game.exe", &creation)]);
        environment.set_foreground(Ok(identity_with_creation("C:\\Games\\Game.exe", &creation)));
        let hub = hub(&temp, environment.clone());
        environment.set_monotonic(1_000);
        hub.tick();
        environment.set_monotonic(2_000);
        hub.tick();
        environment.set_monotonic(3_000);
        hub.finish();
        let rows = stored(&temp);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].duration_ms, 3_000, "an hour before Arc Power started is never claimed");
    }

    #[test]
    fn a_game_started_before_the_first_sighting_keeps_its_process_start() {
        let temp = Temp::new();
        let environment = Arc::new(FakeEnvironment::new());
        // Created 20 s before the first sighting at monotonic 30 s.
        let creation = filetime_at(WALL + 10_000);
        environment.set_running(vec![snapshot(4242, "C:\\Games\\Game.exe", &creation)]);
        environment.set_foreground(Ok(identity_with_creation("C:\\Games\\Game.exe", &creation)));
        let hub = hub(&temp, environment.clone());
        environment.set_monotonic(30_000);
        hub.tick();
        environment.set_monotonic(35_000);
        hub.finish();
        let rows = stored(&temp);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].duration_ms, 25_000);
    }

    #[test]
    fn a_different_executable_ends_the_previous_session() {
        let temp = Temp::new();
        let environment = Arc::new(FakeEnvironment::new());
        let hub = hub(&temp, environment.clone());
        environment.set_monotonic(0);
        hub.tick();
        environment.set_monotonic(1000);
        hub.tick();
        environment.set_running(vec![snapshot(5252, "C:\\Games\\Other.exe", "5678")]);
        environment.set_foreground(Ok(ForegroundIdentity {
            pid: 5252,
            exe_path: "C:\\Games\\Other.exe".into(),
            creation_filetime: "5678".into(),
            host_descendant: false,
        }));
        environment.set_monotonic(2000);
        hub.tick();
        assert_eq!(stored(&temp).len(), 1);
        assert_eq!(stored(&temp)[0].catalog_path, "c:\\games\\game.exe");
        assert_eq!(stored(&temp)[0].duration_ms, 2000);
        environment.set_monotonic(3000);
        hub.tick();
        hub.finish();
        let rows = stored(&temp);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].catalog_path, "c:\\games\\other.exe");
        assert_eq!(rows[1].duration_ms, 1000);
    }

    #[test]
    fn a_non_catalog_foreground_records_nothing() {
        let temp = Temp::new();
        let environment = Arc::new(FakeEnvironment::new());
        environment.set_running(vec![snapshot(9999, "C:\\Games\\Unknown.exe", "9999")]);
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
        environment.set_running(vec![snapshot(4242, "C:\\Games\\Game.exe", "not-a-number")]);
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
        assert_eq!(rows[0].gpu_temp_c.count, 0);
    }

    #[test]
    fn empty_catalog_tick_skips_foreground_and_process_enumerations() {
        let temp = Temp::new();
        let environment = Arc::new(FakeEnvironment::new());
        environment.set_catalog(json!({"catalog": [], "settings": []}));
        let hub = hub(&temp, environment.clone());
        hub.tick();
        assert_eq!(environment.foreground_calls(), 0, "no foreground probe without catalog entries");
        assert_eq!(environment.running_calls(), 0, "no process enumeration without catalog entries");
        assert_eq!(environment.monotonic_ms(), 0);

        // Restoring a catalog entry resumes the ordinary 1 s tracking cadence.
        environment.set_catalog(json!({"catalog": [{"exePath": "c:\\games\\game.exe"}], "settings": []}));
        environment.set_monotonic(1_000);
        hub.tick();
        assert_eq!(environment.foreground_calls(), 1);
        assert_eq!(environment.running_calls(), 1);
        environment.set_monotonic(2_000);
        hub.finish();
        let rows = stored(&temp);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].catalog_path, "c:\\games\\game.exe");
        assert_eq!(rows[0].duration_ms, 1_000);
    }

    #[test]
    fn an_open_session_survives_a_transient_empty_catalog() {
        let temp = Temp::new();
        let environment = Arc::new(FakeEnvironment::new());
        let hub = hub(&temp, environment.clone());
        hub.tick();
        environment.set_catalog(json!({"catalog": [], "settings": []}));
        environment.set_monotonic(1_000);
        hub.tick();
        assert_eq!(environment.running_calls(), 2, "an open session still checks its process");
        assert_eq!(environment.foreground_calls(), 2, "focus-gated sampling stays accurate");
        environment.set_monotonic(2_000);
        hub.finish();
        let rows = stored(&temp);
        assert_eq!(rows.len(), 1, "a catalog edit must not split the session");
        assert_eq!(rows[0].duration_ms, 2_000);
    }
}