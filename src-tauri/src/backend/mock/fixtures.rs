//! Static mock fixtures for the hardware-facing surfaces.
//!
//! Mock mode must never call the real native modules (TD4 isolation): the
//! Display, Graphics, sysinfo and registry catalog replies come from these
//! recorded fixture tables instead. They are ports of the JS mock's own
//! fixture constants ('DISPLAY_FIXTURE', 'GRAPHICS_FIXTURE', the mock
//! sysinfo adapter, 'REGISTRY_CATALOG' + the mock registry state), not
//! responses invented for the Rust port.

use serde_json::Value;
use std::sync::OnceLock;

fn parsed(source: &'static str) -> Value {
    serde_json::from_str(source).expect("embedded mock fixture is valid JSON")
}

pub fn sysinfo() -> &'static Value {
    static VALUE: OnceLock<Value> = OnceLock::new();
    VALUE.get_or_init(|| parsed(include_str!("fixtures/sysinfo.json")))
}

pub fn display() -> &'static Value {
    static VALUE: OnceLock<Value> = OnceLock::new();
    VALUE.get_or_init(|| parsed(include_str!("fixtures/display.json")))
}

pub fn graphics() -> &'static Value {
    static VALUE: OnceLock<Value> = OnceLock::new();
    VALUE.get_or_init(|| parsed(include_str!("fixtures/graphics.json")))
}

pub fn registry_catalog() -> &'static Value {
    static VALUE: OnceLock<Value> = OnceLock::new();
    VALUE.get_or_init(|| parsed(include_str!("fixtures/registry-catalog.json")))
}

/// The canonical stock Intel fan curve (pure/curve.ts STOCK_FAN_CURVE).
pub const DEFAULT_FAN_CURVE: &[(f64, f64)] = &[
    (20.0, 20.0), (30.0, 22.0), (40.0, 25.0), (50.0, 28.0), (60.0, 32.0),
    (65.0, 35.0), (70.0, 40.0), (75.0, 44.0), (80.0, 47.0), (85.0, 50.0),
];

pub fn default_fan_curve() -> Value {
    Value::Array(DEFAULT_FAN_CURVE.iter().map(|(t, speed)| {
        serde_json::json!({"t": t, "speedPct": speed})
    }).collect())
}
