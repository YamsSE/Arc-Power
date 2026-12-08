//! Read-only Sysman device-health lane for Stability Lab.
//!
//! `zesDeviceGetState` reports a wedged or repair-required device even when no
//! TDR, D3D removal or WHEA record ever fires — the black-screen-without-reset
//! gap. This module only READS: it never calls a reset API, never runs
//! diagnostics and never creates an ETW session.
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use super::sysman::{Bdf, SysmanSession};

const POLL_MS: u64 = 1000;

pub trait SysmanLane: Send + Sync {
    fn start(&self, target: &Value) -> Result<Value, String>;
    fn snapshot(&self) -> Value;
    fn stop(&self) -> Result<Value, String>;
}

/// The BDF a resolved device target carries (`bdf: {bus, device, function}`).
pub fn bdf_from_target(target: &Value) -> Option<Bdf> {
    let bdf = target.get("bdf")?;
    let value = |key: &str| bdf.get(key).and_then(Value::as_u64);
    Some(Bdf {
        domain: value("domain").unwrap_or(0) as u32,
        bus: value("bus")? as u32,
        device: value("device")? as u32,
        function: value("function")? as u32,
    })
}

pub fn bdf_label(bdf: Bdf) -> String {
    format!("{:04x}:{:02x}:{:02x}.{}", bdf.domain, bdf.bus, bdf.device, bdf.function)
}

/// Bit 0 = cold reset (wedged), bit 1 = warm repair, plus the driver's own
/// `repaired` flag. Any of them invalidates the window.
pub fn requires_reset(reset: u32, repaired: bool) -> bool { repaired || reset & 0b11 != 0 }

struct Inner {
    state: Mutex<Value>,
    stop: Mutex<Option<Arc<AtomicBool>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

pub struct SysmanHealthMonitor { inner: Arc<Inner> }

impl Default for SysmanHealthMonitor {
    fn default() -> Self { Self::new() }
}

impl SysmanHealthMonitor {
    pub fn new() -> Self {
        Self { inner: Arc::new(Inner {
            state: Mutex::new(initial_state()),
            stop: Mutex::new(None),
            thread: Mutex::new(None),
        }) }
    }

    fn stop_polling(&self) {
        if let Ok(mut slot) = self.inner.stop.lock() {
            if let Some(stop) = slot.take() { stop.store(true, Ordering::Release); }
        }
        let handle = self.inner.thread.lock().ok().and_then(|mut slot| slot.take());
        if let Some(handle) = handle { let _ = handle.join(); }
    }
}

impl SysmanLane for SysmanHealthMonitor {
    fn start(&self, target: &Value) -> Result<Value, String> {
        self.stop_polling();
        let Some(bdf) = bdf_from_target(target) else {
            *self.inner.state.lock().map_err(|_| "Sysman monitor lock failed")? = json!({
                "available":false,"checked":true,"status":"error","error":"the device target has no BDF",
                "lastCheckedAt":now_ms(),
            });
            return Ok(self.snapshot());
        };
        *self.inner.state.lock().map_err(|_| "Sysman monitor lock failed")? = json!({
            "available":false,"checked":false,"status":"starting","bdf":bdf_label(bdf),
            "reset":0,"repaired":false,"requiresReset":false,"memoryDegraded":false,
            "memory":Value::Null,"memoryStatus":Value::Null,"memoryError":Value::Null,
            "error":Value::Null,"lastCheckedAt":Value::Null,
        });
        let stop = Arc::new(AtomicBool::new(false));
        if let Ok(mut slot) = self.inner.stop.lock() { *slot = Some(stop.clone()); }
        let inner = self.inner.clone();
        let handle = thread::Builder::new().name("arc-stability-sysman".into())
            .spawn(move || {
                let mut session = match SysmanSession::load() {
                    Ok(session) => session,
                    Err(error) => {
                        set_state(&inner, json!({
                            "available":false,"checked":true,"status":"error","bdf":bdf_label(bdf),
                            "error":truncate(&error, 240),"lastCheckedAt":now_ms(),
                        }));
                        return;
                    }
                };
                loop {
                    if stop.load(Ordering::Acquire) { return; }
                    let update = match session.device(bdf) {
                        Some(mut device) => match device.health() {
                            Ok(health) => {
                                let (memory, memory_status, memory_error) = match device.memory_health() {
                                    Ok(Some(memory)) => (Some(json!({
                                        "health":memory.health,"label":memory.label(),
                                        "freeBytes":memory.free_bytes,"sizeBytes":memory.size_bytes,
                                    })), "ok", Value::Null),
                                    Ok(None) => (None, "absent", Value::Null),
                                    Err(error) => (None, error.class.as_str(), json!(truncate(&error.detail, 240))),
                                };
                                let memory_degraded = memory.as_ref()
                                    .and_then(|memory| memory.get("health")).and_then(Value::as_u64)
                                    .is_some_and(|health| health >= 2);
                                json!({
                                    "available":true,"checked":true,"status":"ok","bdf":bdf_label(bdf),
                                    "reset":health.reset,"repaired":health.repaired,
                                    "requiresReset":requires_reset(health.reset, health.repaired),
                                    "memoryDegraded":memory_degraded,
                                    "memory":memory,"memoryStatus":memory_status,"memoryError":memory_error,
                                    "error":Value::Null,"lastCheckedAt":now_ms(),
                                })
                            }
                            Err(error) => {
                                // A driver that does not implement the query is
                                // "unsupported", not evidence of instability.
                                let class = error.class;
                                json!({
                                    "available":false,"checked":true,"status":class.as_str(),"bdf":bdf_label(bdf),
                                    "error":truncate(&error.detail, 240),
                                    "lastCheckedAt":now_ms(),
                                })
                            }
                        },
                        None => json!({
                            "available":false,"checked":true,"status":"error","bdf":bdf_label(bdf),
                            "error":"the BDF device was not found in Sysman",
                            "lastCheckedAt":now_ms(),
                        }),
                    };
                    set_state(&inner, update);
                    for _ in 0..(POLL_MS / 50) {
                        if stop.load(Ordering::Acquire) { return; }
                        thread::sleep(Duration::from_millis(50));
                    }
                }
            })
            .map_err(|error| error.to_string())?;
        if let Ok(mut slot) = self.inner.thread.lock() { *slot = Some(handle); }
        Ok(self.snapshot())
    }

    fn snapshot(&self) -> Value {
        self.inner.state.lock().map(|state| state.clone()).unwrap_or_else(|_| initial_state())
    }

    fn stop(&self) -> Result<Value, String> {
        self.stop_polling();
        Ok(self.snapshot())
    }
}

fn set_state(inner: &Inner, update: Value) {
    if let Ok(mut state) = inner.state.lock() {
        if let (Some(target), Some(update)) = (state.as_object_mut(), update.as_object()) {
            for (key, value) in update { target.insert(key.clone(), value.clone()); }
        } else {
            *state = update;
        }
    }
}

fn initial_state() -> Value {
    json!({
        "available":false,"checked":false,"status":"starting","bdf":Value::Null,"reset":0,
        "repaired":false,"requiresReset":false,"memoryDegraded":false,
        "memory":Value::Null,"memoryStatus":Value::Null,"memoryError":Value::Null,
        "error":Value::Null,"lastCheckedAt":Value::Null,
    })
}

fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_millis() as f64).unwrap_or(0.0)
}

fn truncate(text: &str, max: usize) -> String {
    String::from_utf16(&text.encode_utf16().take(max).collect::<Vec<_>>())
        .unwrap_or_else(|_| String::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bdf_parsing_names_the_device_and_rejects_a_missing_bdf() {
        let bdf = bdf_from_target(&json!({"bdf":{"bus":3,"device":0,"function":0}})).unwrap();
        assert_eq!(bdf, Bdf { domain: 0, bus: 3, device: 0, function: 0 });
        assert_eq!(bdf_label(bdf), "0000:03:00.0");
        assert!(bdf_from_target(&json!({})).is_none());
        assert!(bdf_from_target(&json!({"bdf":{"device":0}})).is_none());
    }

    #[test]
    fn reset_bits_and_the_repaired_flag_invalidate_a_window() {
        assert!(!requires_reset(0, false));
        assert!(requires_reset(0b01, false), "bit 0 is the wedged form");
        assert!(requires_reset(0b10, false), "bit 1 is the repair form");
        assert!(requires_reset(0, true), "the driver's repaired flag stands alone");
        assert!(!requires_reset(0b100, false), "an unrelated bit is not a reset");
    }

    #[test]
    fn the_lane_never_writes_or_starts_an_etw_session() {
        const SOURCE: &str = include_str!("stability_sysman.rs");
        // Production only: this test's own forbidden list must not match itself.
        let production = SOURCE.split("#[cfg(test)]").next().unwrap_or(SOURCE);
        for forbidden in ["zesDeviceReset", "zesDiagnosticsRunTests", "StartTrace", "logman"] {
            assert!(!production.contains(forbidden), "read-only lane must not mention {forbidden}");
        }
    }
}
