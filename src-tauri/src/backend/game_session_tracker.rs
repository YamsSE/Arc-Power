//! Pure process-lifetime session tracking; callers supply all observations and time.
use serde::{Deserialize, Serialize};
use std::mem;

/// A PID plus a caller-provided process creation identity; PID alone is insufficient.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProcessIdentity {
    pub pid: u32,
    pub birth_token: u64,
}

/// The caller must independently verify the source process identity of the FPS value.
#[derive(Clone, Debug)]
pub(crate) struct FpsSample {
    pub verified_identity: Option<ProcessIdentity>,
    pub fps: f64,
}

/// Per-tick metrics. Missing, non-finite or otherwise unusable values are
/// skipped by the tracker rather than being coerced to zero.
#[derive(Clone, Debug, Default)]
pub(crate) struct SampleMetrics {
    pub temp_c: Option<f64>,
    pub power_w: Option<f64>,
    pub gpu_util_pct: Option<f64>,
    pub vram_used_bytes: Option<u64>,
    pub vram_total_bytes: Option<u64>,
    pub low1_pct: Option<f64>,
}

/// One tick for a catalogued game process that the caller observed running.
///
/// `catalog_path` must already be canonicalized by the caller; comparison is
/// exact. The observation is not gated on focus: a background game keeps its
/// session alive, while `in_focus` decides whether this tick also contributes
/// focus time, an FPS sample and a telemetry sample.
#[derive(Clone, Debug)]
pub(crate) struct Observation {
    pub monotonic_ms: u64,
    pub catalog_path: String,
    pub identity: ProcessIdentity,
    pub device_key: Option<String>,
    pub fps: Option<FpsSample>,
    pub metrics: SampleMetrics,
    /// True when this process owned the foreground at this tick.
    pub in_focus: bool,
    /// Process age at `monotonic_ms` when the caller could read its creation
    /// time. Used once to backdate the session start; `observe` caps the
    /// backdate at the host's own start (monotonic zero) through
    /// `saturating_sub`, so time before Arc Power started is never claimed.
    pub process_age_ms: Option<u64>,
}

/// Min/mean/max over every polled finite value. A zero count means the metric
/// was never present, in which case all three statistics are None.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct MetricAggregate {
    pub count: u64,
    pub min: Option<f64>,
    pub mean: Option<f64>,
    pub max: Option<f64>,
}

impl MetricAggregate {
    fn add(&mut self, value: Option<f64>) {
        let Some(value) = value.filter(|value| value.is_finite()) else { return };
        let Some(count) = self.count.checked_add(1) else { return };
        let mean = match self.mean {
            Some(mean) => mean + (value - mean) / count as f64,
            None => value,
        };
        if !mean.is_finite() { return; }
        self.count = count;
        self.min = Some(self.min.map_or(value, |min| min.min(value)));
        self.max = Some(self.max.map_or(value, |max| max.max(value)));
        self.mean = Some(mean);
    }
}

fn add_mean(value: &mut Option<f64>, count: &mut u64, next: Option<f64>) {
    let Some(next) = next.filter(|value| value.is_finite()) else { return };
    let Some(next_count) = count.checked_add(1) else { return };
    let mean = match *value {
        Some(mean) => mean + (next - mean) / next_count as f64,
        None => next,
    };
    if !mean.is_finite() { return; }
    *value = Some(mean);
    *count = next_count;
}

/// No process identity is exposed in a completed summary.
#[derive(Debug, PartialEq)]
pub(crate) struct SessionSummary {
    pub catalog_path: String,
    /// Wall-clock lifetime of the game process while the host watched it.
    pub duration_ms: u64,
    /// Time the game owned the foreground during that lifetime.
    pub focus_ms: u64,
    pub sampled_mean_fps: Option<f64>,
    pub fps_sample_count: u64,
    /// Minimum of the verified FPS samples observed during the session.
    pub sampled_min_fps: Option<f64>,
    /// Maximum of the verified FPS samples observed during the session.
    pub sampled_max_fps: Option<f64>,
    /// Mean of RTSS's rolling-window 1% low values.
    pub sampled_low1_pct: Option<f64>,
    pub gpu_temp_c: MetricAggregate,
    pub power_w: MetricAggregate,
    pub gpu_util_pct: MetricAggregate,
    pub vram_peak_bytes: Option<u64>,
    pub vram_total_bytes: Option<u64>,
    pub device_key: Option<String>,
    sampled_low1_count: u64,
}

impl SessionSummary {
    fn new(observation: &Observation) -> Self {
        Self {
            catalog_path: observation.catalog_path.clone(),
            duration_ms: 0,
            focus_ms: 0,
            sampled_mean_fps: None,
            fps_sample_count: 0,
            sampled_min_fps: None,
            sampled_max_fps: None,
            sampled_low1_pct: None,
            gpu_temp_c: MetricAggregate::default(),
            power_w: MetricAggregate::default(),
            gpu_util_pct: MetricAggregate::default(),
            vram_peak_bytes: None,
            vram_total_bytes: None,
            device_key: observation.device_key.clone(),
            sampled_low1_count: 0,
        }
    }
}

#[derive(Default)]
pub(crate) struct SessionTracker {
    state: State,
    /// Set after a suspend stop: the process may still be running, but its
    /// pre-suspend lifetime was already reported, so the next session must not
    /// backdate to the process creation time and double-count it.
    no_backdate: bool,
}

#[derive(Default)]
enum State {
    #[default]
    Empty,
    Active(ActiveSession),
}

struct ActiveSession {
    summary: SessionSummary,
    identity: ProcessIdentity,
    start_ms: u64,
    last_ms: u64,
    /// Foreground state at the last observation; an interval is attributed to
    /// the state that began it, so the final partial interval is counted too.
    last_focus: bool,
}

fn completed(summary: SessionSummary) -> Option<SessionSummary> {
    (summary.duration_ms > 0).then_some(summary)
}

fn add_sample(summary: &mut SessionSummary, observation: &Observation) {
    let Some(sample) = &observation.fps else { return };
    if sample.verified_identity.as_ref() != Some(&observation.identity) || !sample.fps.is_finite() || sample.fps < 0.0 {
        return;
    }
    let Some(count) = summary.fps_sample_count.checked_add(1) else { return };
    summary.sampled_mean_fps = Some(match summary.sampled_mean_fps {
        Some(mean) => mean + (sample.fps - mean) / count as f64,
        None => sample.fps,
    });
    summary.sampled_min_fps = Some(summary.sampled_min_fps.map_or(sample.fps, |min| min.min(sample.fps)));
    summary.sampled_max_fps = Some(summary.sampled_max_fps.map_or(sample.fps, |max| max.max(sample.fps)));
    summary.fps_sample_count = count;
}

fn add_metrics(summary: &mut SessionSummary, observation: &Observation) {
    let metrics = &observation.metrics;
    summary.gpu_temp_c.add(metrics.temp_c);
    summary.power_w.add(metrics.power_w);
    summary.gpu_util_pct.add(metrics.gpu_util_pct);
    if let Some(bytes) = metrics.vram_used_bytes {
        summary.vram_peak_bytes = Some(summary.vram_peak_bytes.map_or(bytes, |peak| peak.max(bytes)));
    }
    if let Some(bytes) = metrics.vram_total_bytes {
        summary.vram_total_bytes = Some(bytes);
    }
    add_mean(&mut summary.sampled_low1_pct, &mut summary.sampled_low1_count, metrics.low1_pct);
}

impl ActiveSession {
    /// The first observation starts the session. `process_age_ms` backdates
    /// the start to the process creation time, capped at the host's own start
    /// because monotonic zero is the host start and the subtraction saturates.
    fn start(observation: &Observation, no_backdate: bool) -> Self {
        let backdate_ms = if no_backdate { 0 } else { observation.process_age_ms.unwrap_or(0) };
        let start_ms = observation.monotonic_ms.saturating_sub(backdate_ms);
        let mut summary = SessionSummary::new(observation);
        summary.duration_ms = observation.monotonic_ms.saturating_sub(start_ms);
        // Focus time needs an interval; the first tick only proves the state
        // at that instant. FPS and telemetry are instantaneous samples, so
        // they count immediately.
        add_sample(&mut summary, observation);
        add_metrics(&mut summary, observation);
        Self {
            summary,
            identity: observation.identity.clone(),
            start_ms,
            last_ms: observation.monotonic_ms,
            last_focus: observation.in_focus,
        }
    }

    fn matches(&self, next: &Observation) -> bool {
        // The process identity is the session key. The catalog path is only
        // the display/store key and is resolved by the caller; a catalog edit
        // mid-session must not split one process lifetime.
        self.identity == next.identity
    }

    fn update(&mut self, next: &Observation) {
        // A monotonic clock regression must never shrink the recorded
        // lifetime; it only stops adding.
        let delta = next.monotonic_ms.saturating_sub(self.last_ms);
        if self.last_focus {
            self.summary.focus_ms = self.summary.focus_ms.saturating_add(delta);
        }
        self.last_ms = self.last_ms.max(next.monotonic_ms);
        self.last_focus = next.in_focus;
        let elapsed = next.monotonic_ms.saturating_sub(self.start_ms);
        self.summary.duration_ms = self.summary.duration_ms.max(elapsed);
        self.summary.focus_ms = self.summary.focus_ms.min(self.summary.duration_ms);
        add_sample(&mut self.summary, next);
        add_metrics(&mut self.summary, next);
    }

    /// The session ends at the tick that noticed it, not at the last sample
    /// that happened to match; the process was still running in between.
    fn finish(mut self, end_ms: u64) -> Option<SessionSummary> {
        let end_ms = end_ms.max(self.last_ms).max(self.start_ms);
        if self.last_focus {
            self.summary.focus_ms = self.summary.focus_ms.saturating_add(end_ms.saturating_sub(self.last_ms));
        }
        self.summary.duration_ms = self.summary.duration_ms.max(end_ms.saturating_sub(self.start_ms));
        self.summary.focus_ms = self.summary.focus_ms.min(self.summary.duration_ms);
        completed(self.summary)
    }
}

impl SessionTracker {
    /// `now_ms` is the tick time used to finalise a session whose process is
    /// gone. `None` means no catalogued game process was observed running.
    /// Returns a completed session when this tick ends one.
    pub(crate) fn observe(&mut self, now_ms: u64, observation: Option<Observation>) -> Option<SessionSummary> {
        let next = observation.filter(|observation| !observation.catalog_path.is_empty());
        let previous = mem::take(&mut self.state);
        match (previous, next) {
            (State::Empty, Some(next)) => {
                self.state = State::Active(ActiveSession::start(&next, self.no_backdate));
                self.no_backdate = false;
                None
            }
            (State::Active(mut active), Some(next)) if active.matches(&next) => {
                active.update(&next);
                self.state = State::Active(active);
                None
            }
            (State::Active(active), Some(next)) => {
                let summary = active.finish(now_ms);
                self.state = State::Active(ActiveSession::start(&next, self.no_backdate));
                self.no_backdate = false;
                summary
            }
            (State::Active(active), None) => active.finish(now_ms),
            (State::Empty, None) => None,
        }
    }

    /// App exit: the process was still running at `now_ms` (or the host lost
    /// it), so the lifetime ends here rather than at the last observation.
    pub(crate) fn finish(&mut self, now_ms: u64) -> Option<SessionSummary> {
        match mem::take(&mut self.state) {
            State::Active(active) => active.finish(now_ms),
            State::Empty => None,
        }
    }

    /// Machine suspend: report the lifetime up to now, then start any session
    /// after resume at its first observation so the pre-suspend span is never
    /// counted twice.
    pub(crate) fn suspend(&mut self, now_ms: u64) -> Option<SessionSummary> {
        let summary = self.finish(now_ms);
        self.no_backdate = true;
        summary
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(t: u64, pid: u32, birth: u64) -> Observation {
        Observation {
            monotonic_ms: t,
            catalog_path: "C:\\games\\game.exe".into(),
            identity: ProcessIdentity { pid, birth_token: birth },
            device_key: None,
            fps: None,
            metrics: SampleMetrics::default(),
            in_focus: true,
            process_age_ms: None,
        }
    }

    fn background(mut observation: Observation) -> Observation {
        observation.in_focus = false;
        observation
    }

    #[test]
    fn session_starts_from_process_creation_time() {
        let mut tracker = SessionTracker::default();
        let mut first = obs(30_000, 5, 1);
        first.process_age_ms = Some(20_000);
        assert_eq!(tracker.observe(30_000, Some(first)), None);
        assert_eq!(tracker.finish(40_000).unwrap().duration_ms, 30_000);
    }

    #[test]
    fn a_game_already_running_is_capped_at_the_host_start() {
        let mut tracker = SessionTracker::default();
        let mut first = obs(2_000, 5, 1);
        first.process_age_ms = Some(3 * 60 * 60 * 1000);
        tracker.observe(2_000, Some(first));
        let summary = tracker.finish(10_000).unwrap();
        assert_eq!(summary.duration_ms, 10_000, "never claims time before Arc Power started");
    }

    #[test]
    fn alt_tab_does_not_shorten_duration_and_focus_stays_separate() {
        let mut tracker = SessionTracker::default();
        tracker.observe(0, Some(obs(0, 5, 1)));
        tracker.observe(1_000, Some(obs(1_000, 5, 1)));
        tracker.observe(2_000, Some(background(obs(2_000, 5, 1))));
        tracker.observe(60_000, Some(background(obs(60_000, 5, 1))));
        tracker.observe(60_500, Some(obs(60_500, 5, 1)));
        let summary = tracker.finish(61_000).unwrap();
        assert_eq!(summary.duration_ms, 61_000);
        assert_eq!(summary.focus_ms, 2_500);
    }

    #[test]
    fn process_exit_finalises_with_lifetime_not_last_sample() {
        let mut tracker = SessionTracker::default();
        tracker.observe(0, Some(obs(0, 5, 1)));
        tracker.observe(1_000, Some(obs(1_000, 5, 1)));
        let summary = tracker.observe(130_000, None).unwrap();
        assert_eq!(summary.duration_ms, 130_000);
    }

    #[test]
    fn app_exit_and_suspend_finalise_at_the_reported_time() {
        let mut tracker = SessionTracker::default();
        tracker.observe(0, Some(obs(0, 5, 1)));
        assert_eq!(tracker.finish(90_000).unwrap().duration_ms, 90_000);

        tracker.observe(100_000, Some(obs(100_000, 5, 1)));
        assert_eq!(tracker.suspend(140_000).unwrap().duration_ms, 40_000);
        // The process survived the sleep and is still running. Its pre-suspend
        // lifetime was already reported, so the new session starts now.
        let mut resumed = obs(500_000, 5, 1);
        resumed.process_age_ms = Some(400_000);
        tracker.observe(500_000, Some(resumed));
        assert_eq!(tracker.finish(501_000).unwrap().duration_ms, 1_000);
    }

    #[test]
    fn identity_change_ends_the_previous_session_at_the_detection_tick() {
        let mut tracker = SessionTracker::default();
        tracker.observe(0, Some(obs(0, 5, 1)));
        tracker.observe(1_000, Some(obs(1_000, 5, 1)));
        let summary = tracker.observe(50_000, Some(obs(50_000, 5, 2))).unwrap();
        assert_eq!(summary.duration_ms, 50_000);
        assert_eq!(tracker.finish(51_000).unwrap().duration_ms, 1_000);
    }

    #[test]
    fn device_changes_do_not_split_one_process_lifetime() {
        let mut tracker = SessionTracker::default();
        let mut first = obs(0, 5, 1);
        first.device_key = Some("gpu-a".into());
        tracker.observe(0, Some(first));
        let mut second = obs(1_000, 5, 1);
        second.device_key = Some("gpu-b".into());
        tracker.observe(1_000, Some(second));
        let summary = tracker.finish(2_000).unwrap();
        assert_eq!(summary.duration_ms, 2_000);
        assert_eq!(summary.device_key.as_deref(), Some("gpu-a"));
    }

    #[test]
    fn samples_require_identity_verification_and_finite_nonnegative_fps() {
        let mut tracker = SessionTracker::default();
        let mut first = obs(0, 10, 4);
        first.fps = Some(FpsSample { verified_identity: Some(ProcessIdentity { pid: 10, birth_token: 4 }), fps: 60.0 });
        tracker.observe(0, Some(first));
        for (time, pid, fps) in [(2000, 11, 200.0), (3000, 10, f64::NAN), (4000, 10, f64::INFINITY), (5000, 10, -1.0), (6000, 10, 120.0)] {
            let mut item = obs(time, 10, 4);
            item.fps = Some(FpsSample { verified_identity: Some(ProcessIdentity { pid, birth_token: 4 }), fps });
            tracker.observe(time, Some(item));
        }
        let summary = tracker.finish(6000).unwrap();
        assert_eq!(summary.sampled_mean_fps, Some(90.0));
        assert_eq!(summary.fps_sample_count, 2);
        assert_eq!(summary.duration_ms, 6000);
    }

    #[test]
    fn fps_rejects_reused_pid_and_unavailable_identity() {
        let mut tracker = SessionTracker::default();
        tracker.observe(0, Some(obs(0, 10, 4)));
        let mut second = obs(1000, 10, 4);
        second.fps = Some(FpsSample {
            verified_identity: Some(ProcessIdentity { pid: 10, birth_token: 3 }),
            fps: 200.0,
        });
        tracker.observe(1000, Some(second));
        let mut third = obs(2000, 10, 4);
        third.fps = Some(FpsSample { verified_identity: None, fps: 100.0 });
        tracker.observe(2000, Some(third));
        let summary = tracker.finish(2000).unwrap();
        assert_eq!(summary.sampled_mean_fps, None);
        assert_eq!(summary.fps_sample_count, 0);
    }

    #[test]
    fn zero_duration_is_discarded_on_every_end_path_but_can_grow() {
        for end in 0..4 {
            let mut tracker = SessionTracker::default();
            tracker.observe(100, Some(obs(100, 1, 1)));
            let ended = match end {
                0 => tracker.observe(100, None),
                1 => tracker.observe(100, Some(obs(100, 1, 2))),
                2 => tracker.suspend(100),
                _ => tracker.finish(100),
            };
            assert_eq!(ended, None);
            if end == 1 {
                tracker.observe(101, Some(obs(101, 1, 2)));
                assert_eq!(tracker.finish(102).unwrap().duration_ms, 2);
            }
        }
        let mut tracker = SessionTracker::default();
        tracker.observe(100, Some(obs(100, 1, 1)));
        tracker.observe(101, Some(obs(101, 1, 1)));
        assert_eq!(tracker.finish(102).unwrap().duration_ms, 2);
    }

    #[test]
    fn extreme_finite_samples_keep_finite_mean_and_identity_proof() {
        let mut tracker = SessionTracker::default();
        tracker.observe(0, Some(obs(0, 10, 4)));
        for (time, value, birth) in [
            (1, f64::MAX, 4),
            (2, f64::MAX, 3),
            (3, 0.0, 4),
            (4, f64::MAX, 4),
        ] {
            let mut observation = obs(time, 10, 4);
            observation.fps = Some(FpsSample {
                verified_identity: Some(ProcessIdentity { pid: 10, birth_token: birth }),
                fps: value,
            });
            tracker.observe(time, Some(observation));
        }
        let summary = tracker.finish(4).unwrap();
        let mean = summary.sampled_mean_fps.unwrap();
        assert!(mean.is_finite());
        assert!((mean / f64::MAX - 2.0 / 3.0).abs() < 1e-15);
        assert_eq!(summary.fps_sample_count, 3);
    }

    #[test]
    fn metrics_aggregate_min_mean_max_skip_nan_and_track_vram_peak() {
        let mut tracker = SessionTracker::default();
        tracker.observe(0, Some(obs(0, 1, 1)));
        let mut first = obs(1000, 1, 1);
        first.metrics = SampleMetrics {
            temp_c: Some(50.0),
            power_w: Some(100.0),
            gpu_util_pct: Some(10.0),
            vram_used_bytes: Some(100),
            vram_total_bytes: Some(1000),
            low1_pct: Some(20.0),
        };
        first.fps = Some(FpsSample { verified_identity: Some(ProcessIdentity { pid: 1, birth_token: 1 }), fps: 60.0 });
        tracker.observe(1000, Some(first));
        let mut second = obs(2000, 1, 1);
        second.metrics = SampleMetrics {
            temp_c: Some(70.0),
            power_w: None,
            gpu_util_pct: Some(f64::NAN),
            vram_used_bytes: Some(50),
            vram_total_bytes: Some(2000),
            low1_pct: None,
        };
        second.fps = Some(FpsSample { verified_identity: Some(ProcessIdentity { pid: 1, birth_token: 1 }), fps: 120.0 });
        tracker.observe(2000, Some(second));
        let summary = tracker.finish(2000).unwrap();
        assert_eq!(summary.gpu_temp_c, MetricAggregate { count: 2, min: Some(50.0), mean: Some(60.0), max: Some(70.0) });
        assert_eq!(summary.power_w, MetricAggregate { count: 1, min: Some(100.0), mean: Some(100.0), max: Some(100.0) });
        assert_eq!(summary.gpu_util_pct, MetricAggregate { count: 1, min: Some(10.0), mean: Some(10.0), max: Some(10.0) });
        assert_eq!(summary.vram_peak_bytes, Some(100));
        assert_eq!(summary.vram_total_bytes, Some(2000));
        assert_eq!(summary.sampled_min_fps, Some(60.0));
        assert_eq!(summary.sampled_max_fps, Some(120.0));
        assert_eq!(summary.sampled_low1_pct, Some(20.0));
    }

    #[test]
    fn absent_metrics_keep_zero_counts_and_none_statistics() {
        let mut tracker = SessionTracker::default();
        tracker.observe(0, Some(obs(0, 1, 1)));
        tracker.observe(1000, Some(obs(1000, 1, 1)));
        let summary = tracker.finish(1000).unwrap();
        for aggregate in [summary.gpu_temp_c, summary.power_w, summary.gpu_util_pct] {
            assert_eq!(aggregate, MetricAggregate::default());
            assert_eq!(aggregate.count, 0);
            assert_eq!(aggregate.min, None);
            assert_eq!(aggregate.mean, None);
            assert_eq!(aggregate.max, None);
        }
        assert_eq!(summary.sampled_min_fps, None);
        assert_eq!(summary.sampled_max_fps, None);
        assert_eq!(summary.sampled_low1_pct, None);
        assert_eq!(summary.vram_peak_bytes, None);
        assert_eq!(summary.vram_total_bytes, None);
    }

    #[test]
    fn background_observations_do_not_add_focus_time() {
        let mut tracker = SessionTracker::default();
        tracker.observe(0, Some(background(obs(0, 1, 1))));
        for time in [1_000, 40_000, 80_000] {
            tracker.observe(time, Some(background(obs(time, 1, 1))));
        }
        let summary = tracker.finish(81_000).unwrap();
        assert_eq!(summary.duration_ms, 81_000);
        assert_eq!(summary.focus_ms, 0);
    }
}