//! Wave 2 native mock smoke test.
//!
//! Mock/fixture only: this test never runs live Sysman/IGCL/GPU probes and
//! never touches the real registry/startup/driver surfaces. It drives the
//! production dispatch (services::invoke with a mock ServiceContext) against
//! a temporary native store:
//! devices -> caps -> state -> no-op apply -> telemetry -> health -> close.

use arc_power_tauri::backend::native_store::NativeStore;
use arc_power_tauri::backend::native_system::BuildKind;
use arc_power_tauri::backend::services::{invoke, ServiceContext};
use arc_power_tauri::backend::wire::{decode, encode_json, WireValue};
use serde_json::{json, Value};

fn decode_reply(reply: Value) -> Value {
    match decode(&reply).expect("wire reply") {
        WireValue::Undefined => json!({"$undefined": true}),
        value => value.into_json().expect("ordinary JSON reply"),
    }
}

fn call(store: &NativeStore, channel: &str, args: Value) -> Value {
    let encoded = encode_json(&args).unwrap();
    let context = ServiceContext { build_kind: BuildKind::Dev, mock_mode: true, store };
    let reply = invoke(channel, &encoded, context)
        .unwrap_or_else(|| panic!("{channel} must be claimed in mock mode"))
        .unwrap_or_else(|error| panic!("{channel} failed: {error}"));
    decode_reply(reply)
}

#[test]
fn native_mock_smoke() {
    let root = std::env::temp_dir().join(format!("arc-mock-smoke-{:032x}", rand::random::<u128>()));
    std::fs::create_dir_all(&root).unwrap();
    let store = NativeStore::new(root.clone(), "advanced").unwrap();

    // 1. devices - the fixture device is the writable session row.
    let devices = call(&store, "list-devices", json!([]));
    let devices = devices.as_array().expect("device list");
    assert!(!devices.is_empty());
    assert_eq!(devices[0]["id"], json!(0));
    assert!(devices[0]["deviceKey"].as_str().is_some_and(|key| !key.is_empty()));

    // 2. caps - the fixture ranges are exposed for the selected device.
    let caps = call(&store, "get-capabilities", json!([0]));
    assert!(caps["ranges"]["powerLimitW"].is_object());
    assert_eq!(caps["ocMode"], json!("advanced"));
    assert_eq!(caps["backend"], Value::Null, "caps never carries a broker field");

    // 3. state - the golden-shaped current settings.
    let state = call(&store, "get-current-settings", json!([0]));
    assert!(state["powerLimitW"].is_number());
    assert_eq!(state["fanMode"], json!("curve"));

    // 4. no-op apply - succeeds without a hardware write.
    let applied = call(&store, "apply-settings", json!([0, {}]));
    assert_eq!(applied["result"]["ok"], json!(true));
    assert_eq!(applied["result"]["perControl"], json!({}));

    // 5. telemetry - start/latest/stop round trip.
    assert_eq!(call(&store, "telemetry-start", json!([0])), json!({"$undefined": true}));
    let sample = call(&store, "telemetry-latest", json!([0]));
    assert_eq!(sample["deviceId"], json!(0));
    assert!(sample["gpuClockMhz"].is_number());
    assert!(sample["fanRpm"].is_array());
    assert_eq!(call(&store, "telemetry-stop", json!([0])), json!({"$undefined": true}));

    // 6. health - the mock backend, never the real IGCL runtime.
    let health = call(&store, "health", json!([]));
    assert_eq!(health["backend"], json!("mock"));
    assert_eq!(health["igclLoaded"], json!(true));

    // 6a. one-shot PCIe driver check - honest unsupported, no driver load.
    let pcie = call(&store, "pcie:check-link", json!([{
        "v": 1,
        "deviceKey": "pci:0x00008086:0x0000e20b@3:0.0",
        "pnpDeviceId": "PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000",
        "bdf": {"domain": null, "bus": 3, "device": 0, "function": 0},
        "vendorId": 32902, "deviceId": 57867,
        "driverVersion": "32.0.101.9263", "generation": 1
    }]));
    assert_eq!(pcie["v"], json!(1));
    assert_eq!(pcie["kind"], json!("unsupported"));
    assert_eq!(pcie["reason"], json!("missing-symbol"));
    assert_eq!(pcie["source"], json!("mock"));
    assert_eq!(pcie["target"]["generation"], json!(1));
    assert!(pcie.get("current").is_none());

    // 7. close - dropping the store releases its locks and files.
    drop(store);
    std::fs::remove_dir_all(&root).unwrap();
}
