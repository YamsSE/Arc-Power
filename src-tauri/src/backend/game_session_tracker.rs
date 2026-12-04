//! Pure foreground session tracking; callers supply all observations and time.

use serde::{Deserialize, Serialize};
use std::mem;

const MAX_INTERVAL_MS: u64 = 10_000;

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

/// Both paths must already be canonicalized by the caller; comparison is exact.
#[derive(Clone, Debug)]
pub(crate) struct Observation {
    pub monotonic_ms: u64,
    pub catalog_path: String,
    pub foreground_path: String,
    pub identity: ProcessIdentity,
    pub device_key: Option<String>,
    pub fps: Option<FpsSample>,
    pub metrics: SampleMetrics,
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
    pub duration_ms: u64,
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
}

#[derive(Default)]
enum State {
    #[default]
    Empty,
    Candidate(Observation),
    Active { last: Observation, summary: SessionSummary },
}

fn matches(previous: &Observation, next: &Observation) -> Option<u64> {
    let delta = next.monotonic_ms.checked_sub(previous.monotonic_ms)?;
    (delta <= MAX_INTERVAL_MS
        && previous.catalog_path == next.catalog_path
        && previous.identity == next.identity
        && previous.device_key == next.device_key).then_some(delta)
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

fn confirmed(observation: &Observation, delta: u64) -> SessionSummary {
    let mut summary = SessionSummary::new(observation);
    summary.duration_ms = delta;
    // An unconfirmed first observation contributes no sample; the confirming
    // observation starts both the FPS mean and the metric aggregates.
    add_sample(&mut summary, observation);
    add_metrics(&mut summary, observation);
    summary
}

impl SessionTracker {
    /// Returns a completed session when an observation ends it. The current
    /// valid observation becomes the first candidate for a new session.
    pub(crate) fn observe(&mut self, observation: Option<Observation>) -> Option<SessionSummary> {
        let observation = observation.filter(|o| !o.catalog_path.is_empty() && o.catalog_path == o.foreground_path);
        let previous = mem::take(&mut self.state);
        match (previous, observation) {
            (State::Empty, Some(next)) => self.state = State::Candidate(next),
            (State::Candidate(last), Some(next)) => {
                if let Some(delta) = matches(&last, &next) {
                    self.state = State::Active { summary: confirmed(&next, delta), last: next };
                } else {
                    self.state = State::Candidate(next);
                }
            }
            (State::Active { last, mut summary }, Some(next)) => {
                if let Some(delta) = matches(&last, &next) {
                    summary.duration_ms = summary.duration_ms.saturating_add(delta);
                    add_sample(&mut summary, &next);
                    add_metrics(&mut summary, &next);
                    self.state = State::Active { last: next, summary };
                } else {
                    self.state = State::Candidate(next);
                    return completed(summary);
                }
            }
            (State::Active { summary, .. }, None) => return completed(summary),
            (_, None) => {}
        }
        None
    }

    /// Stop at the last observed instant; neither suspend nor shutdown adds time.
    pub(crate) fn finish(&mut self) -> Option<SessionSummary> {
        match mem::take(&mut self.state) {
            State::Active { summary, .. } => completed(summary),
            _ => None,
        }
    }

    pub(crate) fn suspend(&mut self) -> Option<SessionSummary> {
        self.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(t: u64, pid: u32, birth: u64) -> Observation {
        Observation {
            monotonic_ms: t,
            catalog_path: "C:\\games\\game.exe".into(),
            foreground_path: "C:\\games\\game.exe".into(),
            identity: ProcessIdentity { pid, birth_token: birth },
            device_key: None,
            fps: None,
            metrics: SampleMetrics::default(),
        }
    }

    #[test]
    fn confirmation_duration_and_identity_reuse() {
        let mut tracker = SessionTracker::default();
        assert_eq!(tracker.observe(Some(obs(0, 5, 1))), None);
        assert_eq!(tracker.observe(Some(obs(1000, 5, 1))), None);
        assert_eq!(tracker.observe(Some(obs(3000, 5, 2))).unwrap().duration_ms, 1000);
        assert_eq!(tracker.observe(Some(obs(4000, 5, 2))), None);
        let summary = tracker.finish().unwrap();
        assert_eq!(summary.duration_ms, 1000);
        assert_eq!(summary.catalog_path, "C:\\games\\game.exe");
        assert_eq!(summary.sampled_mean_fps, None);
        assert_eq!(summary.gpu_temp_c, MetricAggregate::default());
        assert_eq!(summary.vram_peak_bytes, None);
    }

    #[test]
    fn mismatches_missing_gap_and_clock_regression_end_sessions() {
        let mut tracker = SessionTracker::default();
        tracker.observe(Some(obs(0, 1, 1)));
        tracker.observe(Some(obs(10_000, 1, 1)));
        assert_eq!(tracker.observe(Some(obs(20_001, 1, 1))).unwrap().duration_ms, 10_000);
        tracker.observe(Some(obs(20_002, 1, 1)));
        assert_eq!(tracker.observe(Some(obs(20_001, 1, 1))).unwrap().duration_ms, 1);
        tracker.observe(Some(obs(20_002, 1, 1)));
        assert_eq!(tracker.observe(None).unwrap().duration_ms, 1);
        let mut mismatch = obs(1, 1, 1);
        mismatch.foreground_path = "c:\\games\\game.exe".into();
        tracker.observe(Some(mismatch));
        assert_eq!(tracker.finish(), None);
    }

    #[test]
    fn samples_require_identity_verification_and_finite_nonnegative_fps() {
        let mut tracker = SessionTracker::default();
        tracker.observe(Some(obs(0, 10, 4)));
        let mut second = obs(1000, 10, 4);
        second.fps = Some(FpsSample { verified_identity: Some(ProcessIdentity { pid: 10, birth_token: 4 }), fps: 60.0 });
        tracker.observe(Some(second));
        for (time, pid, fps) in [(2000, 11, 200.0), (3000, 10, f64::NAN), (4000, 10, f64::INFINITY), (5000, 10, -1.0), (6000, 10, 120.0)] {
            let mut item = obs(time, 10, 4);
            item.fps = Some(FpsSample { verified_identity: Some(ProcessIdentity { pid, birth_token: 4 }), fps });
            tracker.observe(Some(item));
        }
        let summary = tracker.finish().unwrap();
        assert_eq!(summary.sampled_mean_fps, Some(90.0));
        assert_eq!(summary.fps_sample_count, 2);
        assert_eq!(summary.duration_ms, 6000);
    }

    #[test]
    fn fps_rejects_reused_pid_and_unavailable_identity() {
        let mut tracker = SessionTracker::default();
        tracker.observe(Some(obs(0, 10, 4)));
        let mut second = obs(1000, 10, 4);
        second.fps = Some(FpsSample {
            verified_identity: Some(ProcessIdentity { pid: 10, birth_token: 3 }),
            fps: 200.0,
        });
        tracker.observe(Some(second));
        let mut third = obs(2000, 10, 4);
        third.fps = Some(FpsSample { verified_identity: None, fps: 100.0 });
        tracker.observe(Some(third));
        let summary = tracker.finish().unwrap();
        assert_eq!(summary.sampled_mean_fps, None);
        assert_eq!(summary.fps_sample_count, 0);
    }

    #[test]
    fn zero_duration_is_discarded_on_every_end_path_but_can_grow() {
        for end in 0..4 {
            let mut tracker = SessionTracker::default();
            tracker.observe(Some(obs(100, 1, 1)));
            tracker.observe(Some(obs(100, 1, 1)));
            let ended = match end {
                0 => tracker.observe(None),
                1 => tracker.observe(Some(obs(100, 1, 2))),
                2 => tracker.suspend(),
                _ => tracker.finish(),
            };
            assert_eq!(ended, None);
            if end == 1 {
                tracker.observe(Some(obs(101, 1, 2)));
                assert_eq!(tracker.finish().unwrap().duration_ms, 1);
            }
        }
        let mut tracker = SessionTracker::default();
        tracker.observe(Some(obs(100, 1, 1)));
        tracker.observe(Some(obs(100, 1, 1)));
        tracker.observe(Some(obs(101, 1, 1)));
        assert_eq!(tracker.finish().unwrap().duration_ms, 1);
    }

    #[test]
    fn extreme_finite_samples_keep_finite_mean_and_identity_proof() {
        let mut tracker = SessionTracker::default();
        tracker.observe(Some(obs(0, 10, 4)));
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
            tracker.observe(Some(observation));
        }
        let summary = tracker.finish().unwrap();
        let mean = summary.sampled_mean_fps.unwrap();
        assert!(mean.is_finite());
        assert!((mean / f64::MAX - 2.0 / 3.0).abs() < 1e-15);
        assert_eq!(summary.fps_sample_count, 3);
    }

    #[test]
    fn suspend_and_shutdown_discard_unconfirmed_and_stop_at_last_observation() {
        let mut tracker = SessionTracker::default();
        tracker.observe(Some(obs(0, 1, 1)));
        assert_eq!(tracker.suspend(), None);
        tracker.observe(Some(obs(10, 1, 1)));
        tracker.observe(Some(obs(20, 1, 1)));
        assert_eq!(tracker.suspend().unwrap().duration_ms, 10);
        assert_eq!(tracker.finish(), None);
        tracker.observe(Some(obs(100, 1, 1)));
        tracker.observe(Some(obs(110, 1, 1)));
        assert_eq!(tracker.finish().unwrap().duration_ms, 10);
    }

    #[test]
    fn metrics_aggregate_min_mean_max_skip_nan_and_track_vram_peak() {
        let mut tracker = SessionTracker::default();
        tracker.observe(Some(obs(0, 1, 1)));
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
        tracker.observe(Some(first));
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
        tracker.observe(Some(second));
        let summary = tracker.finish().unwrap();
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
        tracker.observe(Some(obs(0, 1, 1)));
        tracker.observe(Some(obs(1000, 1, 1)));
        let summary = tracker.finish().unwrap();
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
    fn device_key_change_ends_the_session_like_an_identity_mismatch() {
        let mut tracker = SessionTracker::default();
        let mut first = obs(0, 1, 1);
        first.device_key = Some("gpu-a".into());
        tracker.observe(Some(first));
        let mut second = obs(1000, 1, 1);
        second.device_key = Some("gpu-a".into());
        tracker.observe(Some(second));
        let mut third = obs(2000, 1, 1);
        third.device_key = Some("gpu-b".into());
        let summary = tracker.observe(Some(third)).unwrap();
        assert_eq!(summary.duration_ms, 1000);
        assert_eq!(summary.device_key.as_deref(), Some("gpu-a"));
        assert_eq!(tracker.finish(), None, "the new device starts an unconfirmed candidate");
    }
}
