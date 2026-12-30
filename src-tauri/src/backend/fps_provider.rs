//! Native foreground FPS provider chain.
//!
//! Order: RTSS shared memory first (the existing `rtss_osd` behavior with its
//! 1500 ms stale bound unchanged), then the bundled PresentMon sidecar, then a
//! null sample in the shared foreground shape. The chain is the single owner
//! for every native FPS consumer: `fps-poll` (main + overlay), Stability,
//! Arc Sleep and the per-game session collector.
//!
//! The PresentMon lane is only polled when RTSS has no fresh FPS, so a running
//! RTSS never pays for an ETW sidecar spawn.

use super::fps_presentmon::PresentMonLane;
use super::rtss_osd::RtssOsdHub;
use serde_json::{json, Value};
use std::sync::Arc;

/// The RTSS foreground source seam (production: `RtssOsdHub`).
pub trait RtssForeground: Send + Sync {
    fn foreground_metrics(&self) -> Value;
}

impl RtssForeground for RtssOsdHub {
    fn foreground_metrics(&self) -> Value { RtssOsdHub::foreground_metrics(self) }
}

/// The PresentMon sidecar seam (production: `PresentMonLane`).
pub trait PresentMonFps: Send + Sync {
    fn poll_fps(&self) -> Option<Value>;
    fn shutdown(&self) {}
}

impl PresentMonFps for PresentMonLane {
    fn poll_fps(&self) -> Option<Value> { PresentMonLane::poll_fps(self) }
    fn shutdown(&self) { PresentMonLane::shutdown(self) }
}

/// The shared foreground sample shape every consumer reads.
pub fn null_foreground_sample() -> Value {
    json!({
        "pid": Value::Null,
        "fps": Value::Null,
        "frameTimeMs": Value::Null,
        "api": Value::Null,
        "avgFps": Value::Null,
        "low1Pct": Value::Null,
        "low01Pct": Value::Null,
        "p99": Value::Null,
    })
}

fn has_fresh_fps(sample: &Value) -> bool {
    sample.get("fps").and_then(Value::as_f64)
        .is_some_and(|fps| fps.is_finite() && fps > 0.0)
}

pub struct FpsProviderHub {
    rtss: Arc<dyn RtssForeground>,
    presentmon: Arc<dyn PresentMonFps>,
}

impl FpsProviderHub {
    pub fn new(rtss: Arc<RtssOsdHub>) -> Self {
        let rtss: Arc<dyn RtssForeground> = rtss;
        let presentmon: Arc<dyn PresentMonFps> = Arc::new(PresentMonLane::system());
        Self { rtss, presentmon }
    }

    #[cfg(test)]
    pub(crate) fn with_sources(rtss: Arc<dyn RtssForeground>, presentmon: Arc<dyn PresentMonFps>) -> Self {
        Self { rtss, presentmon }
    }

    /// RTSS fresh -> RTSS sample; otherwise PresentMon; otherwise the null
    /// sample shape. Never panics and never blocks on the sidecar's CSV parse
    /// (the sidecar parses on its own cadence worker).
    pub fn foreground_metrics(&self) -> Value {
        let rtss = self.rtss.foreground_metrics();
        if has_fresh_fps(&rtss) { return rtss; }
        if let Some(sample) = self.presentmon.poll_fps() { return sample; }
        null_foreground_sample()
    }

    /// Host shutdown: stop the sidecar (a presentmon child is never orphaned).
    pub fn shutdown(&self) {
        self.presentmon.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    struct FakeRtss {
        sample: Mutex<Value>,
        calls: AtomicUsize,
    }
    impl FakeRtss {
        fn new(sample: Value) -> Arc<Self> {
            Arc::new(Self { sample: Mutex::new(sample), calls: AtomicUsize::new(0) })
        }
    }
    impl RtssForeground for FakeRtss {
        fn foreground_metrics(&self) -> Value {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.sample.lock().unwrap().clone()
        }
    }

    struct FakePresentMon {
        sample: Mutex<Option<Value>>,
        calls: AtomicUsize,
        shutdowns: AtomicUsize,
    }
    impl FakePresentMon {
        fn new(sample: Option<Value>) -> Arc<Self> {
            Arc::new(Self { sample: Mutex::new(sample), calls: AtomicUsize::new(0), shutdowns: AtomicUsize::new(0) })
        }
    }
    impl PresentMonFps for FakePresentMon {
        fn poll_fps(&self) -> Option<Value> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.sample.lock().unwrap().clone()
        }
        fn shutdown(&self) { self.shutdowns.fetch_add(1, Ordering::SeqCst); }
    }

    fn rtss_sample(fps: Option<f64>) -> Value {
        json!({
            "pid": 42, "fps": fps, "frameTimeMs": 16.6, "api": "DX12",
            "avgFps": 59.0, "low1Pct": 40.0, "low01Pct": 30.0, "p99": 42.0,
        })
    }

    fn presentmon_sample(fps: f64) -> Value {
        json!({
            "pid": 99, "fps": fps, "frameTimeMs": Value::Null, "api": Value::Null,
            "avgFps": 58.0, "low1Pct": 45.0, "low01Pct": 35.0, "p99": 50.0,
        })
    }

    #[test]
    fn rtss_present_wins_without_polling_presentmon() {
        let rtss = FakeRtss::new(rtss_sample(Some(60.0)));
        let presentmon = FakePresentMon::new(Some(presentmon_sample(30.0)));
        let hub = FpsProviderHub::with_sources(rtss.clone(), presentmon.clone());
        let sample = hub.foreground_metrics();
        assert_eq!(sample["pid"], 42);
        assert_eq!(sample["fps"], 60.0);
        assert_eq!(sample["api"], "DX12");
        assert_eq!(rtss.calls.load(Ordering::SeqCst), 1);
        assert_eq!(presentmon.calls.load(Ordering::SeqCst), 0,
            "a fresh RTSS reading must not pay for a PresentMon poll");
    }

    #[test]
    fn rtss_absent_or_stale_falls_through_to_presentmon() {
        for stale in [rtss_sample(None), null_foreground_sample()] {
            let rtss = FakeRtss::new(stale);
            let presentmon = FakePresentMon::new(Some(presentmon_sample(90.0)));
            let hub = FpsProviderHub::with_sources(rtss, presentmon.clone());
            let sample = hub.foreground_metrics();
            assert_eq!(presentmon.calls.load(Ordering::SeqCst), 1);
            assert_eq!(sample["pid"], 99);
            assert_eq!(sample["fps"], 90.0);
            assert_eq!(sample["low1Pct"], 45.0);
        }
    }

    #[test]
    fn rtss_stale_with_no_presentmon_returns_the_null_sample_shape() {
        let hub = FpsProviderHub::with_sources(
            FakeRtss::new(rtss_sample(None)),
            FakePresentMon::new(None),
        );
        let sample = hub.foreground_metrics();
        for key in ["pid", "fps", "frameTimeMs", "api", "avgFps", "low1Pct", "low01Pct", "p99"] {
            assert_eq!(sample[key], Value::Null, "{key} must be null");
        }
        assert_eq!(sample.as_object().unwrap().len(), 8);
    }

    #[test]
    fn shutdown_reaches_the_presentmon_source() {
        let presentmon = FakePresentMon::new(None);
        let hub = FpsProviderHub::with_sources(FakeRtss::new(rtss_sample(Some(60.0))), presentmon.clone());
        hub.shutdown();
        assert_eq!(presentmon.shutdowns.load(Ordering::SeqCst), 1);
    }
}
