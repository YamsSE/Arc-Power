//! Native-only file channels for profile transfer:
//! `profiles-export-file` and `profiles-import-file`.
//!
//! These channels are wired through the generated bridge contract, preload
//! bridge, and renderer Profiles export/import dialogs. The renderer supplies
//! no path or payload (arguments must be an empty wire array); native dialogs
//! issue the file capabilities and responses never echo the selected path.
//!
//! Export preserves the current `profiles-export` size semantics: there is no
//! new 5 MiB export refusal. An export larger than the 5 MiB import read bound
//! may therefore fail to re-import; handling that mismatch is a separate
//! product decision outside these file channels.
//!
//! `write_export_json` verifies the bytes it reads back after replacing the
//! destination. A read-back mismatch rejects without reporting success, but
//! replacement has already happened and there is NO rollback guarantee. This
//! module propagates that error and does not promise restoration.
//!
//! Mock mode never dispatches these channels. The services match arms require
//! `!mock_mode`, and the existing mock fallback answers the explicit
//! unavailable error before any dialog, file, clock, device, or store work.

use super::{
    dialogs::NativeDialogPath,
    native_store::NativeStore,
    wire::{decode, WireValue},
};
use serde_json::{json, Value};

const EXPORT_CHANNEL: &str = "profiles-export-file";
const IMPORT_CHANNEL: &str = "profiles-import-file";

/// File channels accept no renderer payload: only an empty wire array is valid.
fn no_args(channel: &str, args: &Value) -> Result<(), String> {
    let WireValue::Array(items) = decode(args)? else {
        return Err("Expected argument array".into());
    };
    if !items.is_empty() {
        return Err(format!("{channel} takes no payload"));
    }
    Ok(())
}

fn serialize_export(envelope: &Value) -> Result<Vec<u8>, String> {
    serde_json::to_vec_pretty(envelope)
        .map_err(|error| format!("Cannot serialize profile export: {error}"))
}

fn flatten_import_reply(imported: Value) -> Result<Value, String> {
    let Value::Object(mut fields) = imported else {
        return Err("Profile import returned an invalid result".into());
    };
    let profiles = fields
        .remove("profiles")
        .ok_or("Profile import result is missing profiles")?;
    let settings = fields
        .remove("settings")
        .ok_or("Profile import result is missing settings")?;
    let applied = fields
        .remove("applied")
        .ok_or("Profile import result is missing applied")?;
    let skipped = fields
        .remove("skipped")
        .ok_or("Profile import result is missing skipped")?;
    let orphaned = fields
        .remove("orphaned")
        .ok_or("Profile import result is missing orphaned")?;
    let identity_warnings = fields
        .remove("identityWarnings")
        .ok_or("Profile import result is missing identityWarnings")?;
    let imported_count = fields
        .remove("imported")
        .ok_or("Profile import result is missing imported")?;
    if !fields.is_empty() {
        return Err("Profile import returned unexpected result fields".into());
    }
    let applied_count = applied
        .as_array()
        .map(Vec::len)
        .ok_or("Profile import result has an invalid applied list")?;
    if imported_count.as_u64() != Some(applied_count as u64) {
        return Err("Profile import imported count does not match applied profiles".into());
    }
    Ok(json!({
        "canceled": false,
        "profiles": profiles,
        "settings": settings,
        "applied": applied,
        "skipped": skipped,
        "orphaned": orphaned,
        "identityWarnings": identity_warnings,
        "imported": applied_count,
    }))
}

/// Seam for the shared settings/profile save queue. Production always delegates
/// to `settings_patch::with_save_queue`; tests can record the queue boundary
/// without holding the process-global lock across the modal dialog/file I/O.
trait SaveQueue {
    fn run<T>(&self, operation: impl FnOnce() -> Result<T, String>) -> Result<T, String>;
}

struct NativeSaveQueue;

impl SaveQueue for NativeSaveQueue {
    fn run<T>(&self, operation: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        super::settings_patch::with_save_queue(operation)
    }
}

/// Production `profiles-export-file` handler. The picker returns the only path
/// capability that can reach `write_export_json`.
pub(crate) fn export_file(args: &Value, store: &NativeStore) -> Result<Value, String> {
    export_file_with(
        args,
        store,
        || super::dialogs::pick_json_save(None),
        || {
            super::platform_context::clock_snapshot()
                .map(|clock| clock.now_iso)
                .map_err(|error| error.to_string())
        },
        || super::gpu_devices::list_devices_merged(),
        serialize_export,
        |selected, bytes| super::profile_transfer_files::write_export_json(selected, bytes),
    )
}

fn export_file_with<Pick, Clock, Devices, Serialize, Write>(
    args: &Value,
    store: &NativeStore,
    pick: Pick,
    clock: Clock,
    devices: Devices,
    serialize: Serialize,
    write: Write,
) -> Result<Value, String>
where
    Pick: FnOnce() -> Result<Option<NativeDialogPath>, String>,
    Clock: FnOnce() -> Result<String, String>,
    Devices: FnOnce() -> Value,
    Serialize: FnOnce(&Value) -> Result<Vec<u8>, String>,
    Write: FnOnce(&NativeDialogPath, &[u8]) -> Result<(), String>,
{
    no_args(EXPORT_CHANNEL, args)?;
    let Some(selected) = pick()? else {
        return Ok(json!({"canceled": true}));
    };
    let now = clock()?;
    let devices = devices();
    let envelope = super::profile_transfer::export_envelope(store, &devices, &now)?;
    let bytes = serialize(&envelope)?;
    write(&selected, &bytes)?;
    Ok(json!({"canceled": false}))
}

/// Production `profiles-import-file` handler. The picker returns the only path
/// capability that can reach `read_import_text`.
pub(crate) fn import_file(args: &Value, store: &NativeStore) -> Result<Value, String> {
    import_file_with(
        args,
        store,
        || super::dialogs::pick_json_open(None),
        |selected| super::profile_transfer_files::read_import_text(selected.as_path()),
        || super::gpu_devices::list_devices_merged(),
        &NativeSaveQueue,
    )
}

fn import_file_with<Pick, Read, Devices, Queue>(
    args: &Value,
    store: &NativeStore,
    pick: Pick,
    read: Read,
    devices: Devices,
    save_queue: &Queue,
) -> Result<Value, String>
where
    Pick: FnOnce() -> Result<Option<NativeDialogPath>, String>,
    Read: FnOnce(&NativeDialogPath) -> Result<String, String>,
    Devices: FnOnce() -> Value,
    Queue: SaveQueue,
{
    no_args(IMPORT_CHANNEL, args)?;
    let Some(selected) = pick()? else {
        return Ok(json!({"canceled": true}));
    };
    let content = read(&selected)?;
    let parsed: Value = serde_json::from_str(&content)
        .map_err(|error| format!("Profile import is not valid JSON: {error}"))?;
    // Safe-key and depth checks stay outside the save queue (and before any
    // device inventory or store mutation).
    let payload = decode(&super::wire::encode_json(&parsed)?)?;
    let imported = save_queue.run(move || {
        let devices = devices();
        super::profile_transfer::import_payload(store, &payload, &devices)
    })?;
    flatten_import_reply(imported)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::native_system::BuildKind;
    use super::super::services::{self, native_json, ServiceContext};
    use super::super::wire::{encode_json, MAX_DEPTH};
    use std::{
        cell::{Cell, RefCell},
        fs,
        path::{Path, PathBuf},
    };

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "arc-profile-transfer-channels-test-{:032x}",
                rand::random::<u128>()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn test_store(temp: &Temp) -> (PathBuf, NativeStore) {
        let root = temp.path("store");
        fs::create_dir_all(&root).unwrap();
        let store = NativeStore::new(root.clone(), "advanced").unwrap();
        (root, store)
    }

    fn empty_args() -> Value {
        encode_json(&json!([])).unwrap()
    }

    fn seed(store: &NativeStore, initial: &Value) {
        if let Some(profiles) = initial.get("profiles") {
            native_json(store, "save-profiles", json!([profiles])).unwrap();
        }
        if let Some(settings) = initial.get("settings") {
            native_json(store, "save-settings", json!([settings])).unwrap();
        }
        if let Some(recording) = initial.get("recordingSettings") {
            native_json(store, "recording-save-settings", json!([recording])).unwrap();
        }
    }

    fn snapshot(store: &NativeStore) -> Value {
        json!({
            "profiles": native_json(store, "load-profiles", json!([])).unwrap(),
            "settings": native_json(store, "load-settings", json!([])).unwrap(),
            "recording": services::recording_settings(store).unwrap(),
        })
    }

    fn profile_state(store: &NativeStore) -> Value {
        json!({
            "profiles": native_json(store, "load-profiles", json!([])).unwrap_or(Value::Null),
            "settings": native_json(store, "load-settings", json!([])).unwrap_or(Value::Null),
        })
    }

    fn temporary_files_under(root: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(directory) = pending.pop() {
            let Ok(entries) = fs::read_dir(&directory) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    pending.push(path);
                } else if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
                    if name.starts_with('.') && name.ends_with(".tmp") {
                        found.push(path);
                    }
                }
            }
        }
        found
    }

    fn file_listing(root: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(directory) = pending.pop() {
            let Ok(entries) = fs::read_dir(&directory) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    found.push(path);
                }
            }
        }
        found.sort();
        found
    }

    fn test_dialog_path(path: &Path) -> NativeDialogPath {
        NativeDialogPath::from_test_path(path.to_path_buf())
    }

    /// Wraps the real save queue while recording its boundary and proving that
    /// profile/settings mutation happens inside the queued operation.
    struct RecordingQueue<'a> {
        store: &'a NativeStore,
        events: &'a RefCell<Vec<&'static str>>,
        entries: Cell<usize>,
        mutated_inside: Cell<bool>,
    }

    impl<'a> RecordingQueue<'a> {
        fn new(store: &'a NativeStore, events: &'a RefCell<Vec<&'static str>>) -> Self {
            Self {
                store,
                events,
                entries: Cell::new(0),
                mutated_inside: Cell::new(false),
            }
        }
    }

    impl SaveQueue for RecordingQueue<'_> {
        fn run<T>(&self, operation: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
            self.entries.set(self.entries.get() + 1);
            self.events.borrow_mut().push("queue-enter");
            let before = profile_state(self.store);
            let result = NativeSaveQueue.run(operation);
            let after = profile_state(self.store);
            if before != after {
                self.mutated_inside.set(true);
            }
            self.events.borrow_mut().push("queue-exit");
            result
        }
    }

    #[test]
    fn both_channels_reject_nonempty_and_malformed_args_before_picker() {
        let temp = Temp::new();
        let (_root, store) = test_store(&temp);
        let cases = vec![
            encode_json(&json!([{"path": "C:\\secret.json"}])).unwrap(),
            encode_json(&json!(["C:\\secret.json"])).unwrap(),
            encode_json(&json!({"path": "C:\\secret.json"})).unwrap(),
            json!({"t": "null"}),
            json!([]),
            json!({"not": "wire"}),
        ];
        for args in &cases {
            let export_events = RefCell::new(Vec::new());
            let error = export_file_with(
                args,
                &store,
                || {
                    export_events.borrow_mut().push("pick");
                    Ok::<Option<NativeDialogPath>, String>(None)
                },
                || {
                    export_events.borrow_mut().push("clock");
                    Ok::<String, String>("2026-01-01T00:00:00.000Z".into())
                },
                || {
                    export_events.borrow_mut().push("devices");
                    json!([])
                },
                |_| {
                    export_events.borrow_mut().push("serialize");
                    Ok::<Vec<u8>, String>(Vec::new())
                },
                |_, _| {
                    export_events.borrow_mut().push("write");
                    Ok::<(), String>(())
                },
            )
            .unwrap_err();
            assert!(!error.is_empty(), "export args rejected without a reason: {args}");
            assert!(
                export_events.borrow().is_empty(),
                "export accessed a provider before rejecting args {args}: {error}"
            );

            let import_events = RefCell::new(Vec::new());
            let queue = RecordingQueue::new(&store, &import_events);
            let error = import_file_with(
                args,
                &store,
                || {
                    import_events.borrow_mut().push("pick");
                    Ok::<Option<NativeDialogPath>, String>(None)
                },
                |_| {
                    import_events.borrow_mut().push("read");
                    Ok::<String, String>(String::new())
                },
                || {
                    import_events.borrow_mut().push("devices");
                    json!([])
                },
                &queue,
            )
            .unwrap_err();
            assert!(!error.is_empty(), "import args rejected without a reason: {args}");
            assert!(
                import_events.borrow().is_empty(),
                "import accessed a provider before rejecting args {args}: {error}"
            );
            assert_eq!(queue.entries.get(), 0, "import entered queue for {args}");
        }
    }

    #[test]
    fn export_cancel_returns_exact_canceled_without_clock_devices_serialization_or_write() {
        let temp = Temp::new();
        let (_root, store) = test_store(&temp);
        let exports = temp.path("exports");
        fs::create_dir_all(&exports).unwrap();
        let events = RefCell::new(Vec::new());
        let result = export_file_with(
            &empty_args(),
            &store,
            || {
                events.borrow_mut().push("pick");
                Ok::<Option<NativeDialogPath>, String>(None)
            },
            || {
                events.borrow_mut().push("clock");
                Ok::<String, String>("2026-01-01T00:00:00.000Z".into())
            },
            || {
                events.borrow_mut().push("devices");
                json!([])
            },
            |_| {
                events.borrow_mut().push("serialize");
                Ok::<Vec<u8>, String>(Vec::new())
            },
            |_, _| {
                events.borrow_mut().push("write");
                Ok::<(), String>(())
            },
        )
        .unwrap();
        assert_eq!(result, json!({"canceled": true}));
        assert_eq!(&*events.borrow(), &["pick"]);
        assert!(
            fs::read_dir(&exports).unwrap().next().is_none(),
            "cancel created export files"
        );
    }

    #[test]
    fn export_writes_exact_pretty_bytes_overwrites_and_leaves_no_temp_files() {
        let temp = Temp::new();
        let (_root, store) = test_store(&temp);
        seed(
            &store,
            &json!({
                "profiles": [{
                    "id": "p1", "name": "Gaming", "createdAt": "2024-01-01T00:00:00.000Z",
                    "schemaVersion": 1, "settings": {"powerLimitW": 200},
                    "ocOnBoot": false, "deviceKey": "gpu-a"
                }],
                "settings": {"theme": "light"},
                "recordingSettings": {
                    "mode": "video", "fps": 30, "resolution": "1080p",
                    "location": "C:\\Fixture\\Recordings"
                },
            }),
        );
        let exports = temp.path("exports");
        fs::create_dir_all(&exports).unwrap();
        let destination = exports.join("Arc-Power-Profile.json");
        fs::write(&destination, b"previous bytes").unwrap();
        let devices = json!([{"deviceKey": "gpu-a"}]);
        let now = "2026-11-10T12:34:56.789Z";
        let events = RefCell::new(Vec::new());
        let result = export_file_with(
            &empty_args(),
            &store,
            || {
                events.borrow_mut().push("pick");
                Ok::<Option<NativeDialogPath>, String>(Some(test_dialog_path(&destination)))
            },
            || {
                events.borrow_mut().push("clock");
                Ok::<String, String>(now.into())
            },
            || {
                events.borrow_mut().push("devices");
                devices.clone()
            },
            |envelope| {
                events.borrow_mut().push("serialize");
                serialize_export(envelope)
            },
            |selected, bytes| {
                events.borrow_mut().push("write");
                super::super::profile_transfer_files::write_export_json(selected, bytes)
            },
        )
        .unwrap();
        assert_eq!(result, json!({"canceled": false}));
        assert_eq!(
            &*events.borrow(),
            &["pick", "clock", "devices", "serialize", "write"]
        );
        let expected_envelope =
            super::super::profile_transfer::export_envelope(&store, &devices, now).unwrap();
        let expected_bytes = serde_json::to_vec_pretty(&expected_envelope).unwrap();
        let actual = fs::read(&destination).unwrap();
        assert_eq!(actual, expected_bytes);
        assert!(!actual.ends_with(b"\n"), "export must not add a trailing newline");
        assert_ne!(actual, b"previous bytes");
        assert!(
            temporary_files_under(&temp.0).is_empty(),
            "export left temporary files: {:?}",
            temporary_files_under(&temp.0)
        );
    }

    #[test]
    fn export_over_five_mib_is_not_refused_and_may_exceed_the_import_limit() {
        let temp = Temp::new();
        let (_root, store) = test_store(&temp);
        let limit = super::super::profile_transfer_files::MAX_PROFILE_TRANSFER_BYTES as usize;
        let large = "x".repeat(limit + 1024);
        seed(
            &store,
            &json!({
                "profiles": [{
                    "id": "p1", "name": "Large", "createdAt": "2024-01-01T00:00:00.000Z",
                    "schemaVersion": 1, "settings": {"blob": large}, "ocOnBoot": false
                }],
                "settings": {},
                "recordingSettings": {},
            }),
        );
        let exports = temp.path("exports");
        fs::create_dir_all(&exports).unwrap();
        let destination = exports.join("large-profile.json");
        let result = export_file_with(
            &empty_args(),
            &store,
            || Ok::<Option<NativeDialogPath>, String>(Some(test_dialog_path(&destination))),
            || Ok::<String, String>("2026-11-10T12:34:56.789Z".into()),
            || json!([]),
            serialize_export,
            |selected, bytes| {
                super::super::profile_transfer_files::write_export_json(selected, bytes)
            },
        )
        .unwrap();
        assert_eq!(result, json!({"canceled": false}));
        let exported = fs::read(&destination).unwrap();
        assert!(
            exported.len() > limit,
            "expected a >5 MiB export, got {} bytes",
            exported.len()
        );
        assert!(!exported.ends_with(b"\n"));
        assert!(temporary_files_under(&temp.0).is_empty());
        let read_error =
            super::super::profile_transfer_files::read_import_text(&destination).unwrap_err();
        assert!(read_error.contains("5 MiB"), "{read_error}");
    }

    #[test]
    fn export_picker_clock_and_serialization_errors_reject_without_success() {
        let temp = Temp::new();
        let (_root, store) = test_store(&temp);
        let exports = temp.path("exports");
        fs::create_dir_all(&exports).unwrap();
        let destination = exports.join("not-created.json");

        let events = RefCell::new(Vec::new());
        let error = export_file_with(
            &empty_args(),
            &store,
            || {
                events.borrow_mut().push("pick");
                Err::<Option<NativeDialogPath>, String>("dialog: picker failed".into())
            },
            || {
                events.borrow_mut().push("clock");
                Ok::<String, String>("2026-11-10T12:34:56.789Z".into())
            },
            || {
                events.borrow_mut().push("devices");
                json!([])
            },
            |_| {
                events.borrow_mut().push("serialize");
                Ok::<Vec<u8>, String>(Vec::new())
            },
            |_, _| {
                events.borrow_mut().push("write");
                Ok::<(), String>(())
            },
        )
        .unwrap_err();
        assert!(error.contains("picker failed"), "{error}");
        assert_eq!(&*events.borrow(), &["pick"]);

        let events = RefCell::new(Vec::new());
        let error = export_file_with(
            &empty_args(),
            &store,
            || {
                events.borrow_mut().push("pick");
                Ok::<Option<NativeDialogPath>, String>(Some(test_dialog_path(&destination)))
            },
            || {
                events.borrow_mut().push("clock");
                Err::<String, String>("clock: unavailable".into())
            },
            || {
                events.borrow_mut().push("devices");
                json!([])
            },
            |_| {
                events.borrow_mut().push("serialize");
                Ok::<Vec<u8>, String>(Vec::new())
            },
            |_, _| {
                events.borrow_mut().push("write");
                Ok::<(), String>(())
            },
        )
        .unwrap_err();
        assert!(error.contains("clock: unavailable"), "{error}");
        assert_eq!(&*events.borrow(), &["pick", "clock"]);

        let events = RefCell::new(Vec::new());
        let error = export_file_with(
            &empty_args(),
            &store,
            || {
                events.borrow_mut().push("pick");
                Ok::<Option<NativeDialogPath>, String>(Some(test_dialog_path(&destination)))
            },
            || {
                events.borrow_mut().push("clock");
                Ok::<String, String>("2026-11-10T12:34:56.789Z".into())
            },
            || {
                events.borrow_mut().push("devices");
                json!([])
            },
            |_| {
                events.borrow_mut().push("serialize");
                Err::<Vec<u8>, String>("injected serialization failure".into())
            },
            |_, _| {
                events.borrow_mut().push("write");
                Ok::<(), String>(())
            },
        )
        .unwrap_err();
        assert!(error.contains("injected serialization failure"), "{error}");
        assert_eq!(
            &*events.borrow(),
            &["pick", "clock", "devices", "serialize"]
        );
        assert!(!destination.exists(), "failed export created its destination");
    }

    #[test]
    fn export_envelope_error_rejects_before_serialization_or_write() {
        let temp = Temp::new();
        let (root, store) = test_store(&temp);
        let exports = temp.path("exports");
        fs::create_dir_all(&exports).unwrap();
        let destination = exports.join("not-created.json");
        fs::write(root.join("profiles.json"), b"corrupt").unwrap();
        let events = RefCell::new(Vec::new());
        let error = export_file_with(
            &empty_args(),
            &store,
            || {
                events.borrow_mut().push("pick");
                Ok::<Option<NativeDialogPath>, String>(Some(test_dialog_path(&destination)))
            },
            || {
                events.borrow_mut().push("clock");
                Ok::<String, String>("2026-11-10T12:34:56.789Z".into())
            },
            || {
                events.borrow_mut().push("devices");
                json!([])
            },
            |_| {
                events.borrow_mut().push("serialize");
                Ok::<Vec<u8>, String>(Vec::new())
            },
            |_, _| {
                events.borrow_mut().push("write");
                Ok::<(), String>(())
            },
        )
        .unwrap_err();
        assert!(!error.is_empty());
        assert_eq!(&*events.borrow(), &["pick", "clock", "devices"]);
        assert!(!destination.exists(), "failed envelope export created its destination");
    }

    #[test]
    fn export_write_and_readback_errors_reject_without_success_or_rollback() {
        let temp = Temp::new();
        let (_root, store) = test_store(&temp);
        let exports = temp.path("exports");
        fs::create_dir_all(&exports).unwrap();
        let destination = exports.join("Arc-Power-Profile.json");
        fs::write(&destination, b"before replacement").unwrap();

        // The shared atomic-replace helper replaces the destination before
        // read-back. A read-back mismatch returns Err and does not roll the
        // replacement back.
        let error = export_file_with(
            &empty_args(),
            &store,
            || Ok::<Option<NativeDialogPath>, String>(Some(test_dialog_path(&destination))),
            || Ok::<String, String>("2026-11-10T12:34:56.789Z".into()),
            || json!([]),
            serialize_export,
            |selected, _bytes| {
                fs::write(selected.as_path(), b"replacement already landed").unwrap();
                Err("Profile export read-back verification failed: bytes differ".into())
            },
        )
        .unwrap_err();
        assert!(error.contains("read-back"), "{error}");
        assert_eq!(
            fs::read(&destination).unwrap(),
            b"replacement already landed",
            "P2-A must not claim rollback after a read-back mismatch"
        );

        let write_destination = exports.join("write-stage-error.json");
        let error = export_file_with(
            &empty_args(),
            &store,
            || {
                Ok::<Option<NativeDialogPath>, String>(Some(test_dialog_path(&write_destination)))
            },
            || Ok::<String, String>("2026-11-10T12:34:56.789Z".into()),
            || json!([]),
            serialize_export,
            |_, _| Err("injected write failure".into()),
        )
        .unwrap_err();
        assert!(error.contains("injected write failure"), "{error}");
        assert!(!write_destination.exists());
        assert!(temporary_files_under(&temp.0).is_empty());
    }

    #[test]
    fn export_real_write_error_rejects_and_leaves_no_temporary_files() {
        let temp = Temp::new();
        let (_root, store) = test_store(&temp);
        let exports = temp.path("exports");
        fs::create_dir_all(&exports).unwrap();
        let destination = exports.join("destination-is-a-directory");
        fs::create_dir(&destination).unwrap();
        let error = export_file_with(
            &empty_args(),
            &store,
            || Ok::<Option<NativeDialogPath>, String>(Some(test_dialog_path(&destination))),
            || Ok::<String, String>("2026-11-10T12:34:56.789Z".into()),
            || json!([]),
            serialize_export,
            |selected, bytes| {
                super::super::profile_transfer_files::write_export_json(selected, bytes)
            },
        )
        .unwrap_err();
        assert!(error.contains("not a regular file"), "{error}");
        assert!(destination.is_dir());
        assert!(temporary_files_under(&temp.0).is_empty());
    }

    #[test]
    fn import_cancel_returns_exact_canceled_and_leaves_store_untouched() {
        let temp = Temp::new();
        let (_root, store) = test_store(&temp);
        seed(
            &store,
            &json!({
                "profiles": [{
                    "id": "p1", "name": "Existing", "createdAt": "2024-01-01T00:00:00.000Z",
                    "schemaVersion": 1, "settings": {}, "ocOnBoot": false, "deviceKey": "gpu-a"
                }],
                "settings": {"theme": "dark", "deviceId": 4},
                "recordingSettings": {"mode": "video", "fps": 60},
            }),
        );
        let before = snapshot(&store);
        let events = RefCell::new(Vec::new());
        let queue = RecordingQueue::new(&store, &events);
        let result = import_file_with(
            &empty_args(),
            &store,
            || {
                events.borrow_mut().push("pick");
                Ok::<Option<NativeDialogPath>, String>(None)
            },
            |_| {
                events.borrow_mut().push("read");
                Ok::<String, String>("{}".into())
            },
            || {
                events.borrow_mut().push("devices");
                json!([])
            },
            &queue,
        )
        .unwrap();
        assert_eq!(result, json!({"canceled": true}));
        assert_eq!(&*events.borrow(), &["pick"]);
        assert_eq!(queue.entries.get(), 0);
        assert_eq!(snapshot(&store), before);
    }

    #[test]
    fn import_rejects_utf8_json_unsafe_key_depth_and_read_errors_before_queue_or_mutation() {
        let temp = Temp::new();
        let (_root, store) = test_store(&temp);
        seed(
            &store,
            &json!({
                "profiles": [{
                    "id": "existing", "name": "Existing",
                    "createdAt": "2024-01-01T00:00:00.000Z", "schemaVersion": 1,
                    "settings": {}, "ocOnBoot": false, "deviceKey": "gpu-a"
                }],
                "settings": {"theme": "dark", "deviceId": 4, "deviceKey": "gpu-a"},
                "recordingSettings": {"mode": "video", "fps": 60},
            }),
        );
        let imports = temp.path("imports");
        fs::create_dir_all(&imports).unwrap();

        let mut deep = json!(0);
        for _ in 0..=(MAX_DEPTH + 1) {
            deep = json!([deep]);
        }
        let deep_json = serde_json::to_vec(&json!({
            "format": "arc-power-profile-transfer",
            "schemaVersion": 1,
            "profiles": [],
            "settings": {},
            "extra": deep,
        }))
        .unwrap();

        let cases: Vec<(&str, Option<Vec<u8>>, &str)> = vec![
            ("invalid-utf8.json", Some(vec![0xff, 0xfe, 0xfd]), "UTF-8"),
            ("invalid-json.json", Some(b"{not json".to_vec()), "not valid JSON"),
            (
                "unsafe-key.json",
                Some(
                    br#"{"format":"arc-power-profile-transfer","schemaVersion":1,"profiles":[],"settings":{"__proto__":{"polluted":true}}}"#
                        .to_vec(),
                ),
                "Unsafe wire key",
            ),
            ("too-deep.json", Some(deep_json), "Wire nesting limit"),
            ("missing.json", None, "Cannot inspect profile import file"),
        ];

        for (name, bytes, expected_error) in cases {
            let path = imports.join(name);
            if let Some(bytes) = bytes {
                fs::write(&path, bytes).unwrap();
            }
            let before = snapshot(&store);
            let events = RefCell::new(Vec::new());
            let queue = RecordingQueue::new(&store, &events);
            let result = import_file_with(
                &empty_args(),
                &store,
                || {
                    events.borrow_mut().push("pick");
                    Ok::<Option<NativeDialogPath>, String>(Some(test_dialog_path(&path)))
                },
                |selected| {
                    events.borrow_mut().push("read");
                    super::super::profile_transfer_files::read_import_text(selected.as_path())
                },
                || {
                    events.borrow_mut().push("devices");
                    json!([{"deviceKey": "gpu-a"}])
                },
                &queue,
            );
            let error = result.unwrap_err();
            assert!(
                error.contains(expected_error),
                "{name}: expected {expected_error:?} in {error:?}"
            );
            assert_eq!(&*events.borrow(), &["pick", "read"], "{name}: {error}");
            assert_eq!(
                queue.entries.get(),
                0,
                "{name} entered save queue before payload validation: {error}"
            );
            assert_eq!(snapshot(&store), before, "{name} mutated the store: {error}");
        }
    }

    #[test]
    fn import_invalid_envelope_rejects_without_store_mutation() {
        let temp = Temp::new();
        let (_root, store) = test_store(&temp);
        seed(
            &store,
            &json!({
                "profiles": [{
                    "id": "existing", "name": "Existing",
                    "createdAt": "2024-01-01T00:00:00.000Z", "schemaVersion": 1,
                    "settings": {}, "ocOnBoot": false, "deviceKey": "gpu-a"
                }],
                "settings": {"theme": "dark", "deviceId": 4, "deviceKey": "gpu-a"},
                "recordingSettings": {"mode": "video", "fps": 60},
            }),
        );
        let imports = temp.path("imports");
        fs::create_dir_all(&imports).unwrap();
        let file = imports.join("invalid-envelope.json");
        fs::write(
            &file,
            br#"{"format":"something-else","schemaVersion":1,"profiles":[]}"#,
        )
        .unwrap();
        let before = snapshot(&store);
        let events = RefCell::new(Vec::new());
        let queue = RecordingQueue::new(&store, &events);
        let error = import_file_with(
            &empty_args(),
            &store,
            || {
                events.borrow_mut().push("pick");
                Ok::<Option<NativeDialogPath>, String>(Some(test_dialog_path(&file)))
            },
            |selected| {
                events.borrow_mut().push("read");
                super::super::profile_transfer_files::read_import_text(selected.as_path())
            },
            || {
                events.borrow_mut().push("devices");
                json!([{"deviceKey": "gpu-a"}])
            },
            &queue,
        )
        .unwrap_err();
        assert!(error.contains("not an Arc Power profile export"), "{error}");
        assert_eq!(
            &*events.borrow(),
            &["pick", "read", "queue-enter", "devices", "queue-exit"]
        );
        assert_eq!(queue.entries.get(), 1);
        assert!(!queue.mutated_inside.get());
        assert_eq!(snapshot(&store), before);
    }

    #[test]
    fn import_valid_commits_once_under_save_queue_and_returns_flattened_reply() {
        let temp = Temp::new();
        let (_root, store) = test_store(&temp);
        seed(
            &store,
            &json!({
                "profiles": [{
                    "id": "existing", "name": "Existing",
                    "createdAt": "2024-01-01T00:00:00.000Z", "schemaVersion": 1,
                    "settings": {}, "ocOnBoot": false, "deviceKey": "gpu-b"
                }],
                "settings": {"deviceId": 4, "deviceKey": "gpu-a", "theme": "dark"},
                "recordingSettings": {
                    "mode": "video", "fps": 60, "location": "C:\\Fixture\\Recordings"
                },
            }),
        );
        let imports = temp.path("imports");
        fs::create_dir_all(&imports).unwrap();
        let file = imports.join("Arc-Power-Profile.json");
        let envelope = json!({
            "format": "arc-power-profile-transfer",
            "schemaVersion": 1,
            "productVersion": env!("CARGO_PKG_VERSION"),
            "exportedAt": "2026-11-10T12:34:56.789Z",
            "pathPolicy": {"mode": "stripped", "roots": []},
            "deviceKeys": ["gpu-a"],
            "profiles": [{
                "id": "p1", "name": "Imported", "createdAt": "2024-02-01T00:00:00.000Z",
                "schemaVersion": 1, "settings": {"powerLimitW": 210},
                "ocOnBoot": false, "deviceKey": "gpu-a", "deviceName": "Arc B580"
            }],
            "settings": {"theme": "light"},
            "recording": {"fps": 30}
        });
        fs::write(&file, serde_json::to_vec_pretty(&envelope).unwrap()).unwrap();
        let before = snapshot(&store);
        let events = RefCell::new(Vec::new());
        let queue = RecordingQueue::new(&store, &events);
        let result = import_file_with(
            &empty_args(),
            &store,
            || {
                events.borrow_mut().push("pick");
                Ok::<Option<NativeDialogPath>, String>(Some(test_dialog_path(&file)))
            },
            |selected| {
                events.borrow_mut().push("read");
                super::super::profile_transfer_files::read_import_text(selected.as_path())
            },
            || {
                events.borrow_mut().push("devices");
                json!([{"deviceKey": "gpu-a"}])
            },
            &queue,
        )
        .unwrap();
        assert_eq!(
            &*events.borrow(),
            &["pick", "read", "queue-enter", "devices", "queue-exit"]
        );
        assert_eq!(queue.entries.get(), 1);
        assert!(
            queue.mutated_inside.get(),
            "import commit must occur inside the queued operation"
        );

        let object = result.as_object().expect("flattened import result object");
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "applied",
                "canceled",
                "identityWarnings",
                "imported",
                "orphaned",
                "profiles",
                "settings",
                "skipped",
            ]
        );
        assert_eq!(result["canceled"], json!(false));
        assert_eq!(result["applied"], json!(["p1"]));
        assert_eq!(result["skipped"], json!([]));
        assert_eq!(result["orphaned"], json!([]));
        assert_eq!(result["identityWarnings"], json!([]));
        assert_eq!(result["imported"], json!(1));
        assert_eq!(
            result["imported"].as_u64(),
            Some(result["applied"].as_array().unwrap().len() as u64)
        );
        assert_eq!(result["profiles"].as_array().unwrap().len(), 2);
        assert_eq!(result["profiles"][1]["id"], json!("p1"));
        assert_eq!(result["profiles"][1]["name"], json!("Imported"));
        assert_eq!(result["profiles"][1]["settings"]["powerLimitW"], json!(210));
        assert_eq!(result["settings"]["theme"], json!("light"));
        assert_eq!(result["settings"]["deviceId"], json!(4));
        assert_eq!(result["settings"]["deviceKey"], json!("gpu-a"));

        assert_eq!(
            native_json(&store, "load-profiles", json!([])).unwrap(),
            result["profiles"]
        );
        assert_eq!(
            native_json(&store, "load-settings", json!([])).unwrap(),
            result["settings"]
        );
        assert_eq!(
            services::recording_settings(&store).unwrap()["fps"],
            json!(30)
        );
        assert_ne!(snapshot(&store), before);
        let rendered = result.to_string();
        assert!(!rendered.contains("Arc-Power-Profile.json"));
        assert!(!rendered.contains(&file.to_string_lossy().to_string()));
    }

    #[test]
    fn mock_mode_returns_explicit_unavailable_before_store_or_file_work() {
        let temp = Temp::new();
        let (_root, store) = test_store(&temp);
        seed(
            &store,
            &json!({
                "profiles": [{
                    "id": "existing", "name": "Existing",
                    "createdAt": "2024-01-01T00:00:00.000Z", "schemaVersion": 1,
                    "settings": {}, "ocOnBoot": false, "deviceKey": "gpu-a"
                }],
                "settings": {"theme": "dark"},
                "recordingSettings": {"mode": "video", "fps": 60},
            }),
        );
        let before = snapshot(&store);
        let files_before = file_listing(&temp.0);
        let context = ServiceContext {
            build_kind: BuildKind::Dev,
            mock_mode: true,
            store: &store,
        };
        let payload_args = encode_json(&json!([{"path": "C:\\secret.json"}])).unwrap();
        for channel in [EXPORT_CHANNEL, IMPORT_CHANNEL] {
            for args in [empty_args(), payload_args.clone()] {
                let error = services::invoke(channel, &args, context)
                    .expect("mock fallback must claim the channel")
                    .unwrap_err();
                assert_eq!(error, format!("{channel} is not available in mock mode"));
            }
        }
        assert_eq!(file_listing(&temp.0), files_before);
        assert_eq!(snapshot(&store), before);
    }
}