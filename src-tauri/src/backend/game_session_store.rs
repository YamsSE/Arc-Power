//! Per-game session history on the fixed game-sessions.json sidecar.
//! The store is a thin domain over SidecarFile: validation runs before a
//! replacement is prepared, and a malformed document is never overwritten.
use super::{game_session_tracker::MetricAggregate, sidecar_file::{Sidecar, SidecarFile}};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{collections::HashSet, path::PathBuf, sync::Arc};

const RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;
const MAX_SESSIONS: usize = 1000;
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PATH_LEN: usize = 2048;
const MAX_DEVICE_KEY_LEN: usize = 256;

/// id is a caller-generated opaque retry key, never a process identifier.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct StoredSession {
    pub id: String,
    pub catalog_path: String,
    pub end_ms: u64,
    pub duration_ms: u64,
    /// Foreground time inside `duration_ms`. Absent on rows written before
    /// process-lifetime duration existed; those rows' `duration_ms` is their
    /// focused time, so the UI never presents it as a whole-process lifetime.
    #[serde(default)]
    pub focus_ms: Option<u64>,
    pub fps_sample_count: u64,
    pub sampled_mean_fps: Option<f64>,
    pub device_key: Option<String>,
    pub sampled_min_fps: Option<f64>,
    pub sampled_max_fps: Option<f64>,
    pub sampled_low1_pct: Option<f64>,
    #[serde(default)]
    pub gpu_temp_c: MetricAggregate,
    #[serde(default)]
    pub power_w: MetricAggregate,
    #[serde(default)]
    pub gpu_util_pct: MetricAggregate,
    pub vram_peak_bytes: Option<u64>,
    pub vram_total_bytes: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Document { schema_version: u64, sessions: Vec<StoredSession> }

fn finite_nonnegative(value: Option<f64>) -> bool {
    value.map_or(true, |value| value.is_finite() && value >= 0.0)
}

fn valid_aggregate(aggregate: &MetricAggregate) -> bool {
    if aggregate.count == 0 {
        return aggregate.min.is_none() && aggregate.mean.is_none() && aggregate.max.is_none();
    }
    [aggregate.min, aggregate.mean, aggregate.max].into_iter().all(|value| {
        value.is_some_and(|value| value.is_finite())
    })
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn validate(session: &StoredSession) -> Result<(), String> {
    let catalog_ok = !session.catalog_path.is_empty()
        && session.catalog_path.len() <= MAX_PATH_LEN
        && !session.catalog_path.contains('\0');
    let device_ok = session.device_key.as_ref().map_or(true, |key| {
        !key.is_empty() && key.len() <= MAX_DEVICE_KEY_LEN && !key.contains('\0')
    });
    let fps_ok = match session.sampled_mean_fps {
        Some(fps) => fps.is_finite() && fps >= 0.0 && session.fps_sample_count > 0,
        None => session.fps_sample_count == 0,
    };
    if !valid_id(&session.id) || !catalog_ok || !device_ok
        || session.duration_ms == 0 || session.duration_ms > session.end_ms
        || session.focus_ms.is_some_and(|focus| focus > session.duration_ms)
        || !fps_ok
        || !finite_nonnegative(session.sampled_min_fps)
        || !finite_nonnegative(session.sampled_max_fps)
        || matches!((session.sampled_min_fps, session.sampled_max_fps), (Some(min), Some(max)) if min > max)
        || !finite_nonnegative(session.sampled_low1_pct)
        || !valid_aggregate(&session.gpu_temp_c)
        || !valid_aggregate(&session.power_w)
        || !valid_aggregate(&session.gpu_util_pct)
    {
        return Err("Invalid session summary".into());
    }
    Ok(())
}

fn sort(sessions: &mut [StoredSession]) {
    sessions.sort_by(|left, right| {
        left.end_ms.cmp(&right.end_ms).then_with(|| left.id.cmp(&right.id))
    });
}

fn data(raw: Option<Value>) -> Result<Vec<StoredSession>, String> {
    let Some(raw) = raw else { return Ok(Vec::new()); };
    let document: Document = serde_json::from_value(raw)
        .map_err(|error| format!("Invalid game-sessions.json; refusing overwrite: {error}"))?;
    if document.schema_version != 1 || document.sessions.len() > MAX_SESSIONS {
        return Err("Unsupported or invalid game-sessions.json".into());
    }
    let mut ids = HashSet::new();
    for session in &document.sessions {
        validate(session)?;
        if !ids.insert(&session.id) { return Err("Duplicate session id".into()); }
    }
    let mut sessions = document.sessions;
    sort(&mut sessions);
    Ok(sessions)
}

fn document(sessions: &[StoredSession]) -> Value {
    json!({"schemaVersion": 1, "sessions": sessions})
}

fn document_size(sessions: &[StoredSession]) -> Result<u64, String> {
    let mut bytes = serde_json::to_vec_pretty(&document(sessions)).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    Ok(bytes.len() as u64)
}

fn prune_to_size(mut sessions: Vec<StoredSession>) -> Result<Vec<StoredSession>, String> {
    while sessions.len() > 1 && document_size(&sessions)? > MAX_FILE_BYTES {
        sessions.remove(0);
    }
    if document_size(&sessions)? > MAX_FILE_BYTES {
        return Err("Session sidecar too large".into());
    }
    Ok(sessions)
}

pub(crate) struct SessionStore {
    file: Arc<SidecarFile>,
}

impl SessionStore {
    pub(crate) fn new(root: PathBuf) -> Result<Self, String> {
        Ok(Self::from_file(Arc::new(SidecarFile::new(root, Sidecar::GameSessions)?)))
    }

    pub(crate) fn from_file(file: Arc<SidecarFile>) -> Self {
        Self { file }
    }

    /// Stored sessions in ascending end-time order.
    pub(crate) fn list(&self) -> Result<Vec<StoredSession>, String> {
        data(self.file.read()?)
    }

    /// One newest-by-endMs session per catalog path.
    pub(crate) fn latest_by_path(&self) -> Result<Value, String> {
        let mut latest = Map::new();
        for session in self.list()? {
            latest.insert(session.catalog_path.clone(), serde_json::to_value(session)
                .map_err(|error| error.to_string())?);
        }
        Ok(Value::Object(latest))
    }

    /// Append idempotently by id. Retention is evaluated against the newest
    /// session time in the resulting document, so no separate clock input is
    /// required and unit tests remain deterministic.
    pub(crate) fn append(&self, session: &StoredSession) -> Result<(), String> {
        validate(session)?;
        self.file.transaction_optional(|raw| {
            let mut sessions = data(raw)?;
            if let Some(previous) = sessions.iter().find(|previous| previous.id == session.id) {
                return if previous == session {
                    Ok((None, ()))
                } else {
                    Err("Conflicting session retry".into())
                };
            }
            sessions.push(session.clone());
            let newest = sessions.iter().map(|session| session.end_ms).max().unwrap_or(session.end_ms);
            let floor = newest.saturating_sub(RETENTION_MS);
            sessions.retain(|session| session.end_ms >= floor);
            sort(&mut sessions);
            if sessions.len() > MAX_SESSIONS {
                sessions.drain(..sessions.len() - MAX_SESSIONS);
            }
            let sessions = prune_to_size(sessions)?;
            Ok((Some(document(&sessions)), ()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const BASE: u64 = 1_700_000_000_000;

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("arc-game-session-test-{:032x}", rand::random::<u128>()));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            if self.0.parent() == Some(std::env::temp_dir().as_path()) { let _ = fs::remove_dir_all(&self.0); }
        }
    }

    fn session(id: &str, end_ms: u64) -> StoredSession {
        StoredSession {
            id: id.into(),
            catalog_path: "c:\\games\\game.exe".into(),
            end_ms,
            duration_ms: 1000,
            focus_ms: Some(1000),
            fps_sample_count: 2,
            sampled_mean_fps: Some(60.0),
            device_key: Some("gpu-a".into()),
            sampled_min_fps: Some(55.0),
            sampled_max_fps: Some(65.0),
            sampled_low1_pct: Some(40.0),
            gpu_temp_c: MetricAggregate { count: 2, min: Some(50.0), mean: Some(55.0), max: Some(60.0) },
            power_w: MetricAggregate::default(),
            gpu_util_pct: MetricAggregate { count: 1, min: Some(10.0), mean: Some(10.0), max: Some(10.0) },
            vram_peak_bytes: Some(1024),
            vram_total_bytes: Some(2048),
        }
    }

    #[test]
    fn roundtrip_and_reload_keep_the_documented_shape() {
        let temp = Temp::new();
        let store = SessionStore::new(temp.0.clone()).unwrap();
        store.append(&session("a", BASE)).unwrap();
        store.append(&session("b", BASE + 1)).unwrap();
        let list = store.list().unwrap();
        assert_eq!(list.iter().map(|session| session.id.as_str()).collect::<Vec<_>>(), vec!["a", "b"]);
        let reopened = SessionStore::new(temp.0.clone()).unwrap();
        assert_eq!(reopened.list().unwrap(), list);
        let raw: Value = serde_json::from_slice(&fs::read(temp.0.join("game-sessions.json")).unwrap()).unwrap();
        assert_eq!(raw["schemaVersion"], 1);
        assert_eq!(raw["sessions"][0]["gpuTempC"]["mean"], 55.0);
        assert_eq!(raw["sessions"][0]["deviceKey"], "gpu-a");
        assert_eq!(raw["sessions"][0]["fpsSampleCount"], 2);
        assert_eq!(raw["sessions"][0]["focusMs"], 1000);
        let text = fs::read_to_string(temp.0.join("game-sessions.json")).unwrap();
        assert!(!text.contains("pid") && !text.contains("birth"));
    }

    #[test]
    fn legacy_rows_without_focus_ms_still_load_with_their_focused_duration() {
        let temp = Temp::new();
        let store = SessionStore::new(temp.0.clone()).unwrap();
        // The pre-process-lifetime shape: durationMs was the foreground time.
        fs::write(temp.0.join("game-sessions.json"), serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "sessions": [{
                "id": "legacy", "catalogPath": "c:\\games\\game.exe", "endMs": BASE,
                "durationMs": 70_000, "fpsSampleCount": 0, "sampledMeanFps": null,
                "sampledMinFps": null, "sampledMaxFps": null, "sampledLow1Pct": null,
                "gpuTempC": {"count": 0, "min": null, "mean": null, "max": null},
                "powerW": {"count": 0, "min": null, "mean": null, "max": null},
                "gpuUtilPct": {"count": 0, "min": null, "mean": null, "max": null},
                "vramPeakBytes": null, "vramTotalBytes": null,
            }],
        })).unwrap()).unwrap();
        let rows = store.list().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].duration_ms, 70_000);
        assert_eq!(rows[0].focus_ms, None, "no focus time was ever stored");
        store.append(&session("new", BASE + 1)).unwrap();
        assert_eq!(store.list().unwrap().len(), 2);
    }

    #[test]
    fn retention_and_row_bound_prune_oldest_first() {
        let temp = Temp::new();
        let store = SessionStore::new(temp.0.clone()).unwrap();
        let mut seeded: Vec<StoredSession> = (0..MAX_SESSIONS)
            .map(|index| session(&format!("{index}"), BASE + index as u64)).collect();
        sort(&mut seeded);
        fs::write(temp.0.join("game-sessions.json"), serde_json::to_vec(&document(&seeded)).unwrap()).unwrap();
        store.append(&session("1000", BASE + 1000)).unwrap();
        let list = store.list().unwrap();
        assert_eq!(list.len(), MAX_SESSIONS);
        assert_eq!(list.first().unwrap().id, "1");
        assert_eq!(list.last().unwrap().id, "1000");

        let expired = session("expired", BASE - RETENTION_MS - 1);
        fs::write(temp.0.join("game-sessions.json"), serde_json::to_vec(&json!({
            "schemaVersion": 1, "sessions": [expired, session("fresh", BASE)],
        })).unwrap()).unwrap();
        store.append(&session("new", BASE + 1)).unwrap();
        let ids = store.list().unwrap().into_iter().map(|session| session.id).collect::<Vec<_>>();
        assert_eq!(ids, vec!["fresh", "new"]);
    }

    #[test]
    fn duplicate_ids_are_idempotent_or_rejected_without_writing() {
        let temp = Temp::new();
        let store = SessionStore::new(temp.0.clone()).unwrap();
        store.append(&session("a", BASE)).unwrap();
        let before = fs::read(temp.0.join("game-sessions.json")).unwrap();
        store.append(&session("a", BASE)).unwrap();
        assert_eq!(fs::read(temp.0.join("game-sessions.json")).unwrap(), before);
        let mut conflict = session("a", BASE);
        conflict.duration_ms = 5;
        assert!(store.append(&conflict).is_err());
        assert_eq!(fs::read(temp.0.join("game-sessions.json")).unwrap(), before);
    }

    #[test]
    fn latest_by_path_uses_the_newest_end_time() {
        let temp = Temp::new();
        let store = SessionStore::new(temp.0.clone()).unwrap();
        let mut older = session("older", BASE);
        older.catalog_path = "c:\\games\\one.exe".into();
        let mut newer = session("newer", BASE + 10);
        newer.catalog_path = "c:\\games\\one.exe".into();
        let mut other = session("other", BASE + 5);
        other.catalog_path = "c:\\games\\two.exe".into();
        store.append(&older).unwrap();
        store.append(&other).unwrap();
        store.append(&newer).unwrap();
        let latest = store.latest_by_path().unwrap();
        assert_eq!(latest["c:\\games\\one.exe"]["id"], "newer");
        assert_eq!(latest["c:\\games\\two.exe"]["id"], "other");
    }

    #[test]
    fn malformed_future_and_unknown_documents_are_never_overwritten() {
        let temp = Temp::new();
        let store = SessionStore::new(temp.0.clone()).unwrap();
        let path = temp.0.join("game-sessions.json");
        for bytes in [
            b"broken".as_slice(),
            br#"{"schemaVersion":2,"sessions":[]}"#.as_slice(),
            br#"{"schemaVersion":1,"sessions":[{"pid":7}]}"#.as_slice(),
            br#"{"schemaVersion":1,"sessions":[{"id":"a","catalogPath":"c:\\games\\a.exe","endMs":1000,"durationMs":1000,"fpsSampleCount":0,"sampledMeanFps":null,"birthToken":1}]}"#.as_slice(),
        ] {
            fs::write(&path, bytes).unwrap();
            assert!(store.append(&session("x", BASE)).is_err());
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
        fs::remove_file(&path).unwrap();
        let mut invalid = session("a", BASE);
        invalid.gpu_temp_c.mean = Some(f64::NAN);
        assert!(store.append(&invalid).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn pid_and_birth_fields_are_rejected_by_construction() {
        let raw = json!({
            "id": "a", "catalogPath": "c:\\games\\a.exe", "endMs": BASE, "durationMs": 1,
            "fpsSampleCount": 0, "sampledMeanFps": null, "pid": 42,
        });
        assert!(serde_json::from_value::<StoredSession>(raw).is_err());
        let raw = json!({
            "id": "a", "catalogPath": "c:\\games\\a.exe", "endMs": BASE, "durationMs": 1,
            "fpsSampleCount": 0, "sampledMeanFps": null, "birthToken": 42,
        });
        assert!(serde_json::from_value::<StoredSession>(raw).is_err());
    }

    #[test]
    fn invalid_inputs_are_rejected_before_any_write() {
        let temp = Temp::new();
        let store = SessionStore::new(temp.0.clone()).unwrap();
        let path = temp.0.join("game-sessions.json");
        let mutations: Vec<Box<dyn FnOnce(&mut StoredSession)>> = vec![
            Box::new(|session: &mut StoredSession| session.id = String::new()),
            Box::new(|session: &mut StoredSession| session.catalog_path = "\0".into()),
            Box::new(|session: &mut StoredSession| session.duration_ms = 0),
            Box::new(|session: &mut StoredSession| session.duration_ms = session.end_ms + 1),
            Box::new(|session: &mut StoredSession| session.focus_ms = Some(session.duration_ms + 1)),
            Box::new(|session: &mut StoredSession| session.fps_sample_count = 0),
            Box::new(|session: &mut StoredSession| session.sampled_min_fps = Some(f64::INFINITY)),
            Box::new(|session: &mut StoredSession| { session.sampled_min_fps = Some(90.0); session.sampled_max_fps = Some(10.0); }),
            Box::new(|session: &mut StoredSession| session.power_w = MetricAggregate { count: 1, min: None, mean: None, max: None }),
        ];
        for mutate in mutations {
            let mut invalid = session("a", BASE);
            mutate(&mut invalid);
            assert!(store.append(&invalid).is_err());
            assert!(!path.exists());
        }
    }
}
