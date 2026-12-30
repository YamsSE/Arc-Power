//! Native `profiles-settings-save`: the settings-domain keys whose patch has no
//! main-process reaction.
//!
//! `ipc-core.js` treats the channel as a read-modify-write of the persisted
//! settings document plus a set of main-process reactions: the startup
//! registration, the Scale-hotkey re-registration, the overlay re-render and
//! the recorded senders of the recording-pill/toast
//! preferences. Rust owns the persistence half for the keys that never reach
//! those reactions. Every other patch - including a mixed patch that carries
//! one React-owned key - delegates the WHOLE patch before any read or write.
//!
//! Phase 2 adds the four flags the compatibility service only READS back from
//! its own `_settingsCache` (`startMinimized`, `closeToTray`,
//! `recordingToastsEnabled`, `overlayRecordingPill`). Because that cache cannot
//! see a native write, the host pushes the WHOLE settings snapshot on the
//! `settings-cache` host event after a landed save: the close handler, the
//! toast gate and the compatibility pill then read the saved values, and the
//! native recording pill already re-reads its own owner from the native cache
//! on its 250 ms cadence. Three residuals are accepted with that push: it has
//! no reply and no ordering guarantee against a delegated Electron save (so an
//! interleaved cross-host pair leaves the last writer in `_settingsCache`), and
//! a dropped push leaves the cache one save stale until Electron's next
//! `loadSettings()` read self-heals it. A save whose startup registration fails
//! after the settings write persists but answers an error, so it pushes nothing.
//!
//! The reply is the handler's `next` envelope, never the normalized store
//! cache. The two intentionally differ (the `recordingToastsEnabled` cache
//! rebuild, an unvalidated `activeProfileId`)
//! and the renderer replays `next` into its own view.
//!
//! Two further payloads stay delegated even with native keys only: a value the
//! tagged codec cannot reduce to ordinary JSON (a nested `undefined`, a
//! non-finite number, a bigint) needs the JavaScript handler's coercion, and a
//! frame the tag decoder rejects never reaches the native decision at all. A
//! top-level `undefined` member is the handler's "absent" key and stays native.
//!
//! Accepted residual: the handler also loops `theme` into the advanced-overlay
//! reaction, so Electron re-renders an open panel immediately. A native save
//! skips that push; the host's two-second advanced-overlay poll compares the
//! same `theme` and emits the panel settings itself, so the panel converges
//! instead of going stale. Advanced-overlay settings are native too: the host
//! already observes the settings file and owns the panel and global hotkey.
//! The Scale hotkey, the RTSS startup preference and the Advanced Overlay
//! fields are also native: after this settings channel returns the host
//! reloads its native registration and polls the panel. Remaining
//! Every settings-domain key is now native; only unknown keys and values the
//! tagged codec cannot reduce to plain JSON still delegate.
use super::{
    arc_sleep_policy::normalize_arc_sleep_settings,
    native_store::NativeStore,
    native_system::BuildKind,
    profile_store::{
        active_profile_entries, active_profile_settings_patch, normalize_profile_gpu_key,
        profile_by_id,
    },
    settings::THEMES,
    settings_write::normalized_field,
    wire::{decode, WireValue},
};
use serde_json::{json, Map, Value};
use std::sync::Mutex;

const PATCH_ERROR: &str = "profiles-settings-save: patch must be an object";

// Mirrors of the Electron overlay validators in `src/main/ipc-core.js` and
// `src/main/store/profile-store.js`. Kept here so the remaining overlay keys
// can be promoted to the native settings writer without changing the saved
// envelope by even one field.
const OVERLAY_POSITIONS: [&str; 4] = ["top-left", "top-right", "bottom-left", "bottom-right"];
const OVERLAY_RENDERERS: [&str; 2] = ["rtss", "arcpower"];
const OVERLAY_THEMES: [&str; 2] = ["classic", "arc"];
const OVERLAY_STAT_IDS: [&str; 21] = [
    "fps", "fps-avg", "fps-01pct-low", "fps-1pct-low", "fps-99pct", "api",
    "cpu-util", "cpu-clock", "cpu-temp", "cpu-power", "memory-util", "gpu-util",
    "gpu-clock", "gpu-voltage", "gpu-temp", "gpu-power", "gpu-fan", "gpu-mem-clock",
    "gpu-vram", "gpu-vram-temp", "frametime",
];
const OVERLAY_STATS_DEFAULT: [&str; 11] = [
    "cpu-util", "cpu-temp", "cpu-power", "memory-util", "gpu-util", "gpu-temp",
    "gpu-power", "gpu-vram", "fps", "api", "frametime",
];
const OVERLAY_SCALE_MIN: f64 = 0.5;
const OVERLAY_SCALE_MAX: f64 = 2.0;
const OVERLAY_SCALE_STEP: f64 = 0.25;
const OVERLAY_POLL_MS_MIN: f64 = 100.0;
const OVERLAY_POLL_MS_MAX: f64 = 2000.0;
const OVERLAY_POLL_MS_DEFAULT: f64 = 600.0;

fn overlay_choice(key: &str, value: &Value, allowed: &[&str]) -> Result<String, String> {
    let error = format!("{key} must be one of: {}", allowed.join(", "));
    match value.as_str() {
        Some(text) if allowed.contains(&text) => Ok(text.to_owned()),
        _ => Err(error),
    }
}

/// `capframex` is the legacy persisted spelling of the Arc Power Overlay
/// provider; accept it from an old renderer and persist the canonical id.
fn overlay_renderer(value: &Value) -> Result<String, String> {
    let error = format!("overlayRenderer must be one of: {}", OVERLAY_RENDERERS.join(", "));
    match value.as_str() {
        Some("capframex") => Ok("arcpower".to_owned()),
        Some(text) if OVERLAY_RENDERERS.contains(&text) => Ok(text.to_owned()),
        _ => Err(error),
    }
}

fn overlay_hex_color(key: &str, value: &Value) -> Result<String, String> {
    let error = if key == "overlayBgColor" {
        "overlayBgColor must be a hex color like #000000".to_owned()
    } else {
        "overlayColor must be a hex color like #ffffff".to_owned()
    };
    match value.as_str() {
        Some(text) if text.len() == 7 && text.starts_with('#')
            && text[1..].bytes().all(|byte| byte.is_ascii_hexdigit()) => Ok(text.to_owned()),
        _ => Err(error),
    }
}

fn overlay_flag(key: &str, patch: &Map<String, Value>, cur: &Value) -> Value {
    match patch.get(key) {
        Some(value) => json!(value == &Value::Bool(true)),
        None => cur.get(key).cloned().unwrap_or(Value::Null),
    }
}

fn overlay_number(value: Option<&Value>, default: f64) -> f64 {
    value.and_then(Value::as_f64).filter(|number| number.is_finite()).unwrap_or(default)
}

fn overlay_scale(value: Option<&Value>) -> f64 {
    let clamped = overlay_number(value, 1.0).clamp(OVERLAY_SCALE_MIN, OVERLAY_SCALE_MAX);
    // JS Math.round is half-away-from-zero; all values here are positive.
    ((clamped / OVERLAY_SCALE_STEP) + 0.5).floor() * OVERLAY_SCALE_STEP
}

fn overlay_bg_opacity(value: Option<&Value>) -> f64 {
    overlay_number(value, 0.5).clamp(0.0, 1.0)
}

fn overlay_poll_ms(value: Option<&Value>) -> f64 {
    overlay_number(value, OVERLAY_POLL_MS_DEFAULT).round()
        .clamp(OVERLAY_POLL_MS_MIN, OVERLAY_POLL_MS_MAX)
}

fn overlay_stats(value: &Value) -> Value {
    let Some(items) = value.as_array() else {
        return json!(OVERLAY_STATS_DEFAULT);
    };
    let mut out = Vec::new();
    for item in items {
        if let Some(id) = item.as_str() {
            if OVERLAY_STAT_IDS.contains(&id) && !out.iter().any(|seen: &String| seen == id) {
                out.push(id.to_owned());
            }
        }
    }
    json!(out)
}

fn overlay_device_keys(value: &Value) -> Value {
    let Some(items) = value.as_array() else { return Value::Null; };
    let mut out: Vec<String> = Vec::new();
    for item in items {
        if let Some(key) = item.as_str() {
            if !key.is_empty() && key.chars().count() <= 256 && !out.iter().any(|seen| seen == key) {
                out.push(key.to_owned());
            }
        }
    }
    if out.is_empty() { Value::Null } else { json!(out) }
}

/// Settings-domain keys with no main-process reaction, so a native
/// read-modify-write is observationally identical to the Electron handler.
pub const PHASE1_KEYS: [&str; 37] = [
    "startWithWindows",
    "ocOnBoot",
    "activeProfileId",
    "activeProfileIds",
    "theme",
    "monitorLogToFile",
    "monitorLogMetrics",
    "monitorLogDir",
    "arcSleep",
    "startMinimized",
    "closeToTray",
    "recordingToastsEnabled",
    "overlayRecordingPill",
    // Phase 2 tranche 1: these already have a native writer and a native
    // post-save reaction (Scale hotkey reload, Advanced Overlay poll).
    "rtssOnBoot",
    "lastSeenChangelogVersion",
    "navIntroSeenVersion",
    "postprocessScaleHotkey",
    "advancedOverlayEnabled",
    "advancedOverlayHotkeyLetter",
    "advancedOverlayPosition",
    // Phase 2 tranche 3: the remaining overlay fields. Their Electron
    // validators are mirrored above, so the whole settings domain is native.
    "overlayEnabled",
    "overlayHotkeyLetter",
    "overlayPosition",
    "overlayRenderer",
    "overlayScale",
    "overlayColor",
    "overlayLabelColor",
    "overlayValueColor",
    "overlayTemperatureUnit",
    "overlayStats",
    "overlayDeviceKeys",
    "overlayBgEnabled",
    "overlayBgColor",
    "overlayBgOpacity",
    "overlayChipNames",
    "overlayPollMs",
    "overlayTheme",
];

/// No settings-domain key still requires a compatibility-service callback.
/// Unknown keys and values the tagged codec cannot reduce to JSON still
/// delegate, so this list is intentionally empty until phase 4 removes the
/// compatibility service entirely.
pub const DELEGATED_KEYS: [&str; 0] = [];

/// Patch keys that make a startup registration failure a save failure in a
/// packaged build. A save without them still persists its intent and answers
/// the honest envelope.
const STARTUP_INTENT_KEYS: [&str; 4] =
    ["startWithWindows", "ocOnBoot", "activeProfileId", "activeProfileIds"];

/// One read-modify-write per process at a time, mirroring the handler's
/// `queueSettingsSave`: two renderer saves that both start from the same
/// snapshot would otherwise lose one of the two patches.
static SAVE_QUEUE: Mutex<()> = Mutex::new(());

// The integration-style concurrency tests intentionally pause while holding
// SAVE_QUEUE. Serialize those scenarios so independent tests cannot consume
// each other's bounded rendezvous windows or poison the shared queue.
#[cfg(test)]
pub(crate) static PROFILE_QUEUE_INTERLEAVING_TEST_LOCK: Mutex<()> = Mutex::new(());

enum Patch {
    /// An Electron-owned patch: the compatibility service keeps the channel.
    Delegate,
    /// The handler rejects this payload before it reads the store.
    Reject(String),
    /// Every key is native, so the native path owns the whole save.
    Native(Map<String, Value>),
}

/// Classify one channel call. This function performs no I/O: a delegated or
/// rejected patch must be decided before the store is touched.
fn classify(args: &Value) -> Patch {
    let Ok(WireValue::Array(items)) = decode(args) else {
        // A frame the tagged codec rejects is still the compatibility
        // service's to answer; its own decode owns that error text.
        return Patch::Delegate;
    };
    let Some(WireValue::Object(entries)) = items.into_iter().next() else {
        return Patch::Reject(PATCH_ERROR.into());
    };
    let mut patch = Map::new();
    for (key, value) in entries {
        match value {
            // `patch[key] === undefined` is the handler's "absent" test, so a
            // present undefined member is exactly an absent one here too.
            WireValue::Undefined => continue,
            value => {
                // The compatibility validator throws JavaScript's native
                // `.split` TypeError for non-string hotkey values. Keep that
                // malformed-input behavior on its original path.
                if key == "postprocessScaleHotkey" && !matches!(&value, WireValue::String(_)) {
                    return Patch::Delegate;
                }
                match value.into_json() {
                    Ok(value) => { patch.insert(key, value); }
                    // Non-finite numbers and other non-JSON values are readable by
                    // the JavaScript handler; let it own them rather than guessing.
                    Err(_) => return Patch::Delegate,
                }
            }
        }
    }
    if patch.keys().any(|key| !PHASE1_KEYS.contains(&key.as_str())) {
        return Patch::Delegate;
    }
    Patch::Native(patch)
}

/// The service arm. `None` delegates this call to the compatibility service.
pub fn handle(store: &NativeStore, args: &Value, kind: BuildKind) -> Option<Result<Value, String>> {
    match classify(args) {
        Patch::Delegate => None,
        Patch::Reject(error) => Some(Err(error)),
        Patch::Native(patch) => Some(save(store, &Value::Object(patch), kind)),
    }
}

fn save(store: &NativeStore, patch: &Value, kind: BuildKind) -> Result<Value, String> {
    with_save_queue(|| apply(store, patch, kind, |enabled| super::startup::set_registration(kind, enabled)))
}

/// Atomically merge a successful tray activation into the latest active-map
/// snapshot. The queue spans the read through persistence, so another GPU's
/// profile save cannot be overwritten by an activation built from stale data.
#[derive(Debug)]
pub struct ProfileActivationSaveError {
    pub message: String,
    pub conflict: bool,
    /// False only when the settings file did not commit. Registration and tray
    /// rebuild failures happen after persistence and must not trigger rollback.
    pub settings_committed: bool,
}

pub fn save_profile_activation(
    store: &NativeStore,
    profile_id: &str,
    device_key: &str,
    kind: BuildKind,
    mock_mode: bool,
) -> Result<(), String> {
    save_profile_activation_with_status(store, profile_id, device_key, kind, mock_mode)
        .map_err(|error| error.message)
}

pub fn save_profile_activation_with_status(
    store: &NativeStore,
    profile_id: &str,
    device_key: &str,
    kind: BuildKind,
    mock_mode: bool,
) -> Result<(), ProfileActivationSaveError> {
    save_profile_activation_with_registration(
        store, profile_id, device_key, kind, mock_mode,
        |enabled| super::startup::set_registration(kind, enabled),
    )
}

/// Persist a tray activation when the caller already owns `SAVE_QUEUE`, for
/// example while canonicalizing the profile's GPU key and committing its
/// active-profile mapping as one operation. Calling this without the queue is
/// only safe when the caller provides equivalent serialization.
pub fn save_profile_activation_with_status_under_save_queue(
    store: &NativeStore,
    profile_id: &str,
    device_key: &str,
    kind: BuildKind,
    mock_mode: bool,
) -> Result<(), ProfileActivationSaveError> {
    save_profile_activation_with_registration_and_hooks_under_save_queue(
        store,
        profile_id,
        device_key,
        kind,
        mock_mode,
        |enabled| super::startup::set_registration(kind, enabled),
        || {},
        || {},
        || {},
    )
}

fn save_profile_activation_with_registration(
    store: &NativeStore,
    profile_id: &str,
    device_key: &str,
    kind: BuildKind,
    mock_mode: bool,
    register: impl FnMut(bool) -> Result<(), String>,
) -> Result<(), ProfileActivationSaveError> {
    save_profile_activation_with_registration_and_hook(
        store, profile_id, device_key, kind, mock_mode, register, || {},
    )
}

fn save_profile_activation_with_registration_and_hook(
    store: &NativeStore,
    profile_id: &str,
    device_key: &str,
    kind: BuildKind,
    mock_mode: bool,
    register: impl FnMut(bool) -> Result<(), String>,
    before_atomic_merge: impl FnOnce(),
) -> Result<(), ProfileActivationSaveError> {
    save_profile_activation_with_registration_and_hooks(
        store,
        profile_id,
        device_key,
        kind,
        mock_mode,
        register,
        before_atomic_merge,
        || {},
        || {},
    )
}

fn save_profile_activation_with_registration_and_hooks(
    store: &NativeStore,
    profile_id: &str,
    device_key: &str,
    kind: BuildKind,
    mock_mode: bool,
    register: impl FnMut(bool) -> Result<(), String>,
    before_atomic_merge: impl FnOnce(),
    after_profile_validation: impl FnOnce(),
    after_settings_commit: impl FnOnce(),
) -> Result<(), ProfileActivationSaveError> {
    match with_save_queue(|| {
        Ok(save_profile_activation_with_registration_and_hooks_under_save_queue(
            store,
            profile_id,
            device_key,
            kind,
            mock_mode,
            register,
            before_atomic_merge,
            after_profile_validation,
            after_settings_commit,
        ))
    }) {
        Ok(result) => result,
        Err(message) => Err(ProfileActivationSaveError {
            message,
            conflict: false,
            settings_committed: false,
        }),
    }
}

fn save_profile_activation_with_registration_and_hooks_under_save_queue(
    store: &NativeStore,
    profile_id: &str,
    device_key: &str,
    kind: BuildKind,
    mock_mode: bool,
    register: impl FnMut(bool) -> Result<(), String>,
    before_atomic_merge: impl FnOnce(),
    after_profile_validation: impl FnOnce(),
    after_settings_commit: impl FnOnce(),
) -> Result<(), ProfileActivationSaveError> {
    save_profile_activation_checked_under_save_queue(store, profile_id, device_key, kind, mock_mode,
        None, register, before_atomic_merge, after_profile_validation, after_settings_commit)
}

/// How the snapshot's stored key relates to the requested canonical key.
///
/// A profile saved under an older PNP identity still carries that alias. The
/// alias is accepted only as a proven resolution of the requested canonical
/// key; activation then rekeys the row so the row and the active map agree.
#[derive(Clone, Copy)]
enum SnapshotKeyMatch<'a> {
    /// The snapshot already carries the requested canonical key.
    Exact,
    /// The snapshot carries an alias the inventory records for that adapter.
    Alias(&'a str),
}

/// The stored key is an alias the row itself records beside the requested
/// canonical key. This is membership in the row's own `deviceKeys` list - the
/// alternative half of `device_selection::identity_tokens` - and deliberately
/// says nothing about uniqueness, so a caller can tell "not this adapter's
/// alias" (a different GPU) from "an alias whose identity is ambiguous".
fn snapshot_alias_ownership(inventory: &[Value], device_id: u64, key: &str, stored: &str) -> bool {
    stored != key
        && inventory.iter()
            .filter(|row| row.get("id").and_then(Value::as_u64) == Some(device_id))
            .any(|row| row.get("deviceKey").and_then(Value::as_str) == Some(key)
                && row.get("deviceKeys").and_then(Value::as_array)
                    .is_some_and(|aliases| aliases.iter().any(|alias| alias.as_str() == Some(stored))))
}

/// The stored alias provably resolves to the requested canonical key, using the
/// host's existing identity notion rather than a second one.
///
/// `exact_canonical_target` proves the requested `key` is the unique canonical
/// `deviceKey` of exactly one row with `device_id`, and that no row shares an
/// identity token with it (`ambiguous_indices`). The alias half is the same
/// row's own `deviceKeys` membership. A key recorded by no row, by a second
/// row, or on a row the inventory flags `identityAmbiguous` therefore fails, so
/// an unrelated snapshot key can never be canonicalised onto this adapter.
fn snapshot_alias_target(inventory: &[Value], device_id: u64, key: &str, stored: &str) -> bool {
    snapshot_alias_ownership(inventory, device_id, key, stored)
        && super::device_selection::exact_canonical_target(inventory, device_id, key)
}

/// Classify the snapshot's stored key against the requested canonical key.
/// `None` means the request is not proven to target this adapter and must be
/// refused by the calling gate.
fn snapshot_key_match<'a>(
    stored: Option<&'a str>, inventory: &[Value], device_id: u64, key: &str,
) -> Option<SnapshotKeyMatch<'a>> {
    let stored = stored?;
    if stored == key {
        return super::device_selection::exact_canonical_target(inventory, device_id, key)
            .then_some(SnapshotKeyMatch::Exact);
    }
    snapshot_alias_target(inventory, device_id, key, stored).then_some(SnapshotKeyMatch::Alias(stored))
}

/// The snapshot is the full row applied by the renderer, not a partial patch.
/// This only serializes writers in this host; it is not a cross-process lock.
/// The caller must first prove that `device_key` is the unique canonical key
/// of the applied target - directly, or as the canonical resolution of the
/// alias the profile row still carries - and must refuse mock or otherwise
/// unsupported paths.
pub fn save_snapshot_activation(
    store: &NativeStore, expected: &Value, device_id: u64, device_key: &str, kind: BuildKind,
    inventory: &[Value],
) -> Result<(), ProfileActivationSaveError> {
    save_snapshot_activation_with_registration(store, expected, device_id, device_key, kind, inventory,
        |enabled| super::startup::set_registration(kind, enabled))
}

/// Inventory is supplied by the host; no setter or broker IPC runs here.
pub fn snapshot_activation_reply(
    store: &NativeStore, expected: &Value, device_id: u64, key: &str,
    kind: BuildKind, mock_mode: bool, inventory: &[Value],
    live: &Value, vf_step_mhz: f64,
) -> Value {
    snapshot_activation_reply_with(expected, device_id, key, mock_mode, inventory, live, vf_step_mhz,
        || save_snapshot_activation(store, expected, device_id, key, kind, inventory))
}

fn snapshot_activation_reply_with(
    expected: &Value, device_id: u64, key: &str,
    mock_mode: bool, inventory: &[Value], live: &Value, vf_step_mhz: f64,
    save: impl FnOnce() -> Result<(), ProfileActivationSaveError>,
) -> Value {
    // Gate 1: the snapshot's stored key must already be the requested key, or
    // the alias that uniquely resolves to it. An alias is only accepted while
    // the requested key is the unique canonical key of that adapter.
    let stored_key = expected.get("deviceKey").and_then(Value::as_str);
    if mock_mode || snapshot_key_match(stored_key, inventory, device_id, key).is_none() {
        let message = if mock_mode {
            "Profile activation is not supported in mock mode."
        } else if stored_key != Some(key)
            && !stored_key.is_some_and(|stored| snapshot_alias_ownership(inventory, device_id, key, stored))
        {
            "The profile snapshot targets a different GPU."
        } else {
            "The selected GPU identity could not be verified for profile activation."
        };
        return json!({"status":"unsupported", "committed":false, "message":message});
    }
    let allow_adoption = super::vf_apply::is_auto_tuned_profile(expected);
    let adoption = if allow_adoption {
        super::vf_apply::vf_profile_activation_adoption(expected, live, vf_step_mhz)
    } else { None };
    if let Some(gate) = super::vf_apply::vf_profile_activation_gate_with_adoption(
        expected, live, vf_step_mhz, allow_adoption,
    ) {
        return gate;
    }
    match save() {
        Ok(()) => {
            let mut reply = json!({"status":"success", "committed":true});
            if let Some(adoption) = adoption {
                reply["status"] = json!("adopted-upward");
                reply["message"] = adoption["message"].clone();
                reply["adoption"] = adoption;
            }
            reply
        },
        Err(error) => json!({"status": if error.conflict { "conflict" } else { "error" },
            "committed": error.settings_committed, "message": error.message}),
    }
}

/// Called only after the activation locks have been released.
pub fn publish_snapshot_activation_commit(reply: &Value, push: impl FnOnce(), rebuild: impl FnOnce()) {
    if reply.get("committed").and_then(Value::as_bool) == Some(true) {
        push();
        rebuild();
    }
}

fn save_snapshot_activation_with_registration(
    store: &NativeStore, expected: &Value, device_id: u64, device_key: &str, kind: BuildKind,
    inventory: &[Value],
    register: impl FnMut(bool) -> Result<(), String>,
) -> Result<(), ProfileActivationSaveError> {
    let conflict = |message: &str| ProfileActivationSaveError {
        message: message.to_owned(), conflict: true, settings_committed: false,
    };
    let id = expected.get("id").and_then(Value::as_str)
        .filter(|id| super::profile_store::is_valid_profile_id(id))
        .ok_or_else(|| conflict("invalid profile snapshot"))?;
    // Gate 3: the save-time binding check, compared canonicalised-to-
    // canonicalised. A legacy alias is accepted only when the requested key is
    // the unique canonical key of that same adapter; that proof is what allows
    // the row to be rekeyed before the activation commits.
    let alias = match snapshot_key_match(
        expected.get("deviceKey").and_then(Value::as_str), inventory, device_id, device_key,
    ) {
        Some(SnapshotKeyMatch::Exact) => None,
        Some(SnapshotKeyMatch::Alias(alias)) => Some(alias.to_owned()),
        None => return Err(conflict("profile target is not exactly bound")),
    };
    if device_key.trim().is_empty() || normalize_profile_gpu_key(&json!(device_key)).is_none() {
        return Err(conflict("profile target is not exactly bound"));
    }
    with_save_queue(|| Ok(save_snapshot_activation_under_save_queue(
        store, id, alias.as_deref(), device_key, expected, kind, register,
    ))).map_err(|message| ProfileActivationSaveError { message, conflict: false, settings_committed: false })?
}

/// Gate 4 and the stored-alias proof, run under the profile-mutation lock
/// before the row is rewritten. `expected` is the renderer's snapshot exactly
/// as the profile row was persisted, alias included.
fn verify_snapshot_alias_before_rekey(
    store: &NativeStore, expected: &Value, profile_id: &str, stored_key: &str,
) -> Result<(), ProfileActivationSaveError> {
    const CONFLICT: &str = "profile snapshot changed, was deleted, or has duplicate IDs";
    store.with_profile_mutation(|| {
        let profiles = super::services::native_json(store, "load-profiles", json!([]))?;
        let rows = profiles.as_array().ok_or("profile list is invalid")?;
        let mut matches = rows.iter().filter(|row| row.get("id").and_then(Value::as_str) == Some(profile_id));
        let Some(row) = matches.next() else { return Err(CONFLICT.to_owned()); };
        if row != expected || matches.next().is_some() { return Err(CONFLICT.to_owned()); }
        // A rebind since the renderer loaded the row makes this snapshot stale.
        if row.get("deviceKey").and_then(Value::as_str) != Some(stored_key) {
            return Err(CONFLICT.to_owned());
        }
        Ok(())
    }).map_err(|message| ProfileActivationSaveError {
        conflict: message == CONFLICT,
        message,
        settings_committed: false,
    })
}

/// Runs with `SAVE_QUEUE` held. Mirrors the tray path
/// (`canonicalize_and_persist_tray_profile_activation_without_save_queue`):
/// verify, canonicalise the row, commit the activation, and compensate with the
/// exact prior field when the commit never lands. The rewrite is what lets the
/// active map and the profile row agree on one key, which is the shape
/// `active_profile_entries` resolves.
fn save_snapshot_activation_under_save_queue(
    store: &NativeStore, profile_id: &str, alias: Option<&str>, device_key: &str,
    expected: &Value, kind: BuildKind,
    register: impl FnMut(bool) -> Result<(), String>,
) -> Result<(), ProfileActivationSaveError> {
    let mut previous = None;
    let mut did_rekey = false;
    let rekeyed;
    let expected = match alias {
        Some(alias) => {
            // Verify before rewriting: a stale or duplicate snapshot conflicts
            // here with nothing written.
            verify_snapshot_alias_before_rekey(store, expected, profile_id, alias)?;
            previous = store.canonicalize_profile_device_key(profile_id, device_key)
                .map_err(|message| ProfileActivationSaveError {
                    message, conflict: false, settings_committed: false,
                })?;
            did_rekey = true;
            // The row now names the canonical key, so the revalidated snapshot
            // must name it too; every other field is unchanged.
            rekeyed = { let mut snapshot = expected.clone(); snapshot["deviceKey"] = json!(device_key); snapshot };
            &rekeyed
        }
        // An exact request needs no rewrite; gate 4 still runs inside the
        // activation before any settings write.
        None => expected,
    };
    match save_profile_activation_checked_under_save_queue(
        store, profile_id, device_key, kind, false, Some(expected), register, || {}, || {}, || {},
    ) {
        Ok(()) => Ok(()),
        // A committed activation owns its mapping: the canonical key stays.
        Err(error) if error.settings_committed => Err(error),
        Err(error) => {
            if !did_rekey { return Err(error); }
            // Avoid a needless rewrite when the row was already canonical.
            if previous.as_ref().and_then(Value::as_str) == Some(device_key) { return Err(error); }
            let detail = match store.restore_profile_device_key_if_current(
                profile_id, device_key, previous.as_ref(),
            ) {
                Ok(true) => return Err(error),
                Ok(false) => format!(
                    "profile key compensation skipped because '{profile_id}' changed or was deleted"
                ),
                Err(compensation_error) => format!("profile key compensation failed: {compensation_error}"),
            };
            Err(ProfileActivationSaveError {
                message: format!("{}; {detail}", error.message),
                conflict: error.conflict,
                settings_committed: false,
            })
        }
    }
}

fn save_profile_activation_checked_under_save_queue(
    store: &NativeStore,
    profile_id: &str,
    device_key: &str,
    kind: BuildKind,
    mock_mode: bool,
    expected: Option<&Value>,
    mut register: impl FnMut(bool) -> Result<(), String>,
    before_atomic_merge: impl FnOnce(),
    after_profile_validation: impl FnOnce(),
    after_settings_commit: impl FnOnce(),
) -> Result<(), ProfileActivationSaveError> {
    let mut post_commit_error = None;
    let mut conflict = false;
    let mut has_startup_intent = false;
    let mut after_profile_validation = Some(after_profile_validation);
    let mut after_settings_commit = Some(after_settings_commit);
    // Test seam models a compatibility snapshot committing after the
    // activation request is selected but before its active map is merged.
    // The non-mock path below reads and writes under SettingsStore's lock.
    before_atomic_merge();
    // Settings-changing activation/import uses SAVE_QUEUE -> profile mutation
    // -> SettingsStore cache. Profile rename also acquires the queue before
    // loading or writing the row. No path waits for SAVE_QUEUE while holding
    // the profile lock.
    let result = store.with_profile_mutation(|| {
        // Canonicalization or a compatibility save may finish before
        // activation starts. Revalidate both row existence and its
        // resolved GPU key under the same lock that excludes every row
        // writer through the active-map commit.
        let profiles = super::services::native_json(store, "load-profiles", json!([]))?;
        if let Some(expected) = expected {
            let rows = profiles.as_array().ok_or("profile list is invalid")?;
            let mut matches = rows.iter().filter(|row| row.get("id").and_then(Value::as_str) == Some(profile_id));
            if matches.next() != Some(expected) || matches.next().is_some() {
                conflict = true;
                return Err("profile snapshot changed, was deleted, or has duplicate IDs".into());
            }
        }
        let profile = profiles.as_array()
            .and_then(|rows| profile_by_id(rows, profile_id))
            .ok_or_else(|| format!("saved profile '{profile_id}' is no longer available"))?;
        if normalize_profile_gpu_key(profile.get("deviceKey").unwrap_or(&Value::Null))
            .as_deref() != Some(device_key)
        {
            return Err(format!(
                "saved profile '{profile_id}' no longer targets GPU '{device_key}'"
            ));
        }
        after_profile_validation.take().expect("profile validation hook runs once")();

        if mock_mode {
            store.settings_store().activate_profile(profile_id, device_key)?;
        } else {
            store.settings_store().update_settings_atomically(|current| {
                let patch = active_profile_settings_patch(current, profile_id, device_key)
                    .ok_or_else(|| "tray profile activation has an invalid profile or GPU key".to_owned())?;
                let fields = patch.as_object().ok_or("Profile activation patch must be an object")?;
                has_startup_intent = STARTUP_INTENT_KEYS.iter().any(|key| fields.contains_key(*key));
                let mut next = current.as_object().cloned()
                    .ok_or("Settings cache must be an object")?;
                for (key, value) in fields {
                    next.insert(key.clone(), value.clone());
                }
                let next = Value::Object(next);

                // Match `apply`'s startup registration decision from this
                // exact committed candidate. The patch always includes both
                // active-profile intent keys, so a packaged registration
                // failure is reported after the settings commit. Dev builds
                // retain the existing best-effort registration behavior.
                let mut has_active_profile = next["activeProfileId"].as_str()
                    .is_some_and(|id| !id.is_empty());
                if let Ok(profiles) = super::services::native_json(store, "load-profiles", json!([])) {
                    let rows = profiles.as_array().map(Vec::as_slice).unwrap_or(&[]);
                    has_active_profile = !active_profile_entries(&next, rows).is_empty()
                        || has_active_profile;
                }
                let wanted = super::startup::registration_wanted(
                    next["startWithWindows"] == Value::Bool(true),
                    next["ocOnBoot"] == Value::Bool(true),
                    has_active_profile,
                );
                post_commit_error = register(wanted).err();
                Ok(next)
            })?;
        }
        after_settings_commit.take().expect("settings commit hook runs once")();
        Ok(())
    });
    if let Err(message) = result {
        return Err(ProfileActivationSaveError { message, conflict, settings_committed: false });
    }
    if kind != BuildKind::Dev && has_startup_intent {
        if let Some(message) = post_commit_error {
            return Err(ProfileActivationSaveError { message, conflict: false, settings_committed: true });
        }
    }
    Ok(())
}

/// Serialize native settings read-modify-writes, profile save/update/rename/
/// delete/import mutations, and compound tray key/activation updates. Their
/// full transactions must not overlap. Compatibility broker saves also use
/// their JS queue; mock Tauri full snapshots additionally merge active-profile
/// map deltas under the shared SettingsStore lock so the two queues cannot lose
/// a concurrent GPU activation.
pub fn with_save_queue<T>(operation: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let _queued = SAVE_QUEUE.lock()
        .map_err(|_| "profiles-settings-save: the settings save queue was poisoned".to_owned())?;
    operation()
}

/// A settings save failure. `committed` is the persisted document when the
/// failure happened AFTER the settings write (a startup-registration failure),
/// so the caller must still publish the committed state instead of reporting
/// the change as unapplied.
#[derive(Debug)]
pub struct SettingsSaveError {
    pub message: String,
    pub committed: Option<Value>,
}

impl SettingsSaveError {
    fn before_commit(message: impl Into<String>) -> Self {
        Self { message: message.into(), committed: None }
    }
}

/// Persist one settings patch when the caller already owns `SAVE_QUEUE`.
///
/// The recovery transaction enters the queue once and then saves under it, so
/// this must not re-enter the non-reentrant mutex. Calling it without the queue
/// is only safe when the caller provides equivalent serialization.
pub fn save_under_save_queue(
    store: &NativeStore,
    patch: &Value,
    kind: BuildKind,
) -> Result<Value, SettingsSaveError> {
    apply_detailed(store, patch, kind, |enabled| super::startup::set_registration(kind, enabled))
}

/// The handler body: derive `next`, write the startup registration, persist,
/// then answer `next`. `register` is injected so the registration write is
/// exercised without touching the real Run value or logon task.
fn apply(store: &NativeStore, patch: &Value, kind: BuildKind,
    register: impl FnMut(bool) -> Result<(), String>) -> Result<Value, String> {
    apply_detailed(store, patch, kind, register).map_err(|error| error.message)
}

/// `apply`, keeping the post-commit distinction: a startup-registration
/// failure is reported WITH the settings document that already persisted.
fn apply_detailed(store: &NativeStore, patch: &Value, kind: BuildKind,
    register: impl FnMut(bool) -> Result<(), String>) -> Result<Value, SettingsSaveError> {
    let controller = super::arc_sleep_system::controller();
    apply_detailed_with_arc_sleep(store, patch, kind, register, |policy| {
        if let Some(controller) = controller {
            // The native save is the explicit user action: deliver the
            // normalized policy directly so same-value saves still reach the
            // controller's invalid-journal discard, elevation-required retry
            // and clean re-arm paths without waiting for the next tick.
            controller.with_transaction(None, |tx| tx.set_settings(policy));
        }
    })
}

fn apply_detailed_with_arc_sleep(store: &NativeStore, patch: &Value, kind: BuildKind,
    mut register: impl FnMut(bool) -> Result<(), String>,
    mut sync_arc_sleep: impl FnMut(&Value)) -> Result<Value, SettingsSaveError> {
    let patch = patch.as_object().ok_or_else(|| SettingsSaveError::before_commit(PATCH_ERROR))?;
    // The read also publishes the store cache, exactly like the handler's
    // `store.loadSettings()`; the write below therefore sees the same cache.
    let cur = store.settings_store().load_settings().map_err(SettingsSaveError::before_commit)?;
    let mut next = next_envelope(&cur, patch);
    apply_advanced_overlay_patch(&mut next, &cur, patch).map_err(SettingsSaveError::before_commit)?;

    // The scalar fallback survives a missing profile on purpose: it is the
    // legacy compatibility slot. Only the multi-GPU map proves an active
    // profile. An unreadable profile list keeps the scalar fallback and the
    // save still persists.
    let mut has_active_profile = next["activeProfileId"].as_str().is_some_and(|id| !id.is_empty());
    if let Ok(profiles) = super::services::native_json(store, "load-profiles", json!([])) {
        let rows = profiles.as_array().map(Vec::as_slice).unwrap_or(&[]);
        has_active_profile = !active_profile_entries(&next, rows).is_empty() || has_active_profile;
    }
    // One registration serves both toggles, so either intent asks for it. The
    // registration itself refuses a disposable location at write time.
    let wanted = super::startup::registration_wanted(
        next["startWithWindows"] == Value::Bool(true),
        next["ocOnBoot"] == Value::Bool(true),
        has_active_profile,
    );
    // The registration write lands BEFORE the settings write, so a partial
    // failure leaves the registration ahead of the intent and the renderer's
    // startup mismatch hint explains the disagreement honestly.
    let startup_error = register(wanted).err();

    let settings = store.settings_store();
    let has_arc_sleep = patch.contains_key("arcSleep");
    let saved = if has_arc_sleep {
        // Only this path refreshes the cached policy the Arc Sleep controller
        // adopts; the generic write cannot replace it.
        settings.save_settings_with_arc_sleep(&next, &next["arcSleep"])
    } else {
        settings.save_settings(&next)
    };
    saved.map_err(SettingsSaveError::before_commit)?;
    if has_arc_sleep {
        // Deliver even an unchanged / same-value policy save to the controller.
        // The settings write already succeeded, so the controller reads the
        // persisted document and can discard an invalid journal, retry an
        // elevation refusal, or adopt a changed policy immediately.
        sync_arc_sleep(&next["arcSleep"]);
    }
    if let Some(error) = startup_error {
        if kind != BuildKind::Dev && STARTUP_INTENT_KEYS.iter().any(|key| patch.contains_key(*key)) {
            return Err(SettingsSaveError { message: error, committed: Some(next) });
        }
    }
    Ok(next)
}

/// Port the Advanced Overlay portion of `ipc-core.js`'s settings envelope.
/// The host observes the settings file for panel updates and reloads its
/// RegisterHotKey plan on the existing two-second cadence.
fn apply_advanced_overlay_patch(next: &mut Value, current: &Value, patch: &Map<String, Value>) -> Result<(), String> {
    // The ordinary overlay fields share this Result-returning seam because
    // their Electron validators reject malformed values before any write.
    if let Some(value) = patch.get("overlayHotkeyLetter") {
        let value = value.as_str().ok_or_else(|| {
            "overlayHotkeyLetter must be a modifier chord such as Control+O or Alt+F9".to_owned()
        })?;
        let normalized = super::postprocess_sharpening::validate_overlay_hotkey_letter(value)?;
        next["overlayHotkeyLetter"] = json!(normalized);
    }
    next["overlayEnabled"] = overlay_flag("overlayEnabled", patch, current);
    if let Some(value) = patch.get("overlayPosition") {
        next["overlayPosition"] = json!(overlay_choice("overlayPosition", value, &OVERLAY_POSITIONS)?);
    }
    if let Some(value) = patch.get("overlayRenderer") {
        next["overlayRenderer"] = json!(overlay_renderer(value)?);
    }
    if let Some(value) = patch.get("overlayScale") {
        next["overlayScale"] = json!(overlay_scale(Some(value)));
    }
    if let Some(value) = patch.get("overlayColor") {
        next["overlayColor"] = json!(overlay_hex_color("overlayColor", value)?);
    }
    for key in ["overlayLabelColor", "overlayValueColor"] {
        if let Some(value) = patch.get(key) {
            next[key] = json!(overlay_hex_color(key, value)?);
        } else if let Some(value) = patch.get("overlayColor") {
            // Electron derives both label colors from a changed overlayColor.
            next[key] = json!(overlay_hex_color("overlayColor", value)?);
        } else {
            let derived = current.get(key).cloned()
                .or_else(|| current.get("overlayColor").cloned())
                .unwrap_or(Value::Null);
            next[key] = derived;
        }
    }
    if let Some(value) = patch.get("overlayTemperatureUnit") {
        next["overlayTemperatureUnit"] = json!(overlay_choice("overlayTemperatureUnit", value, &["C", "F"])?);
    }
    if let Some(value) = patch.get("overlayStats") {
        next["overlayStats"] = overlay_stats(value);
    }
    if let Some(value) = patch.get("overlayDeviceKeys") {
        next["overlayDeviceKeys"] = overlay_device_keys(value);
    }
    next["overlayBgEnabled"] = overlay_flag("overlayBgEnabled", patch, current);
    if let Some(value) = patch.get("overlayBgColor") {
        next["overlayBgColor"] = json!(overlay_hex_color("overlayBgColor", value)?);
    }
    if let Some(value) = patch.get("overlayBgOpacity") {
        next["overlayBgOpacity"] = json!(overlay_bg_opacity(Some(value)));
    }
    next["overlayChipNames"] = overlay_flag("overlayChipNames", patch, current);
    if let Some(value) = patch.get("overlayPollMs") {
        next["overlayPollMs"] = json!(overlay_poll_ms(Some(value)));
    }
    if let Some(value) = patch.get("overlayTheme") {
        next["overlayTheme"] = json!(overlay_choice("overlayTheme", value, &OVERLAY_THEMES)?);
    }

    if let Some(value) = patch.get("postprocessScaleHotkey") {
        let value = value.as_str().expect("classifier keeps malformed hotkey types delegated");
        let normalized = super::postprocess_sharpening::validate_postprocess_scale_hotkey(Some(value))?;
        next["postprocessScaleHotkey"] = json!(normalized);
    }

    if patch.contains_key("advancedOverlayEnabled") {
        next["advancedOverlayEnabled"] = json!(patch.get("advancedOverlayEnabled") == Some(&Value::Bool(true)));
    }

    if let Some(value) = patch.get("advancedOverlayHotkeyLetter") {
        let value = value.as_str().ok_or_else(|| {
            "overlayHotkeyLetter must be a modifier chord such as Control+O or Alt+F9".to_owned()
        })?;
        let normalized = super::postprocess_sharpening::validate_overlay_hotkey_letter(value)?;
        next["advancedOverlayHotkeyLetter"] = json!(normalized);
    }

    if let Some(value) = patch.get("advancedOverlayPosition") {
        match value.as_str() {
            Some("left" | "right") => next["advancedOverlayPosition"] = value.clone(),
            _ => return Err("advancedOverlayPosition must be one of: left, right".into()),
        }
    }

    // Match ipc-core's post-next collision order. A Scale-hotkey patch checks
    // both effective overlay chords first; an advanced-hotkey-only patch then
    // checks Scale followed by the ordinary overlay chord.
    let effective_overlay = next.get("overlayHotkeyLetter").and_then(Value::as_str).unwrap_or("O");
    let effective_scale = next.get("postprocessScaleHotkey").and_then(Value::as_str).unwrap_or("Alt+F10");
    let effective_advanced = next.get("advancedOverlayHotkeyLetter").and_then(Value::as_str).unwrap_or("P");
    if patch.contains_key("postprocessScaleHotkey")
        && (super::postprocess_sharpening::overlay_hotkeys_collide(effective_scale, effective_overlay)
            || super::postprocess_sharpening::overlay_hotkeys_collide(effective_scale, effective_advanced))
    {
        return Err("postprocessScaleHotkey must differ from both overlay hotkeys".into());
    }
    if patch.contains_key("overlayHotkeyLetter")
        && super::postprocess_sharpening::overlay_hotkeys_collide(effective_scale, effective_overlay) {
        return Err("overlayHotkeyLetter must differ from the Scale hotkey".into());
    }
    if patch.contains_key("advancedOverlayHotkeyLetter") {
        if super::postprocess_sharpening::overlay_hotkeys_collide(effective_advanced, effective_scale) {
            return Err("advancedOverlayHotkeyLetter must differ from the Scale hotkey".into());
        }
        if super::postprocess_sharpening::overlay_hotkeys_collide(effective_advanced, effective_overlay) {
            return Err("advancedOverlayHotkeyLetter must differ from the overlay hotkey (the accelerators would collide)".into());
        }
    }
    if patch.contains_key("overlayHotkeyLetter")
        && super::postprocess_sharpening::overlay_hotkeys_collide(effective_overlay, effective_advanced) {
        return Err("overlayHotkeyLetter must differ from the advanced overlay hotkey (the accelerators would collide)".into());
    }

    Ok(())
}

/// Port of the handler's `next` literal, including its key order. Callers must
/// have proven every patch key is native; the remaining branches therefore
/// read the loaded snapshot exactly like the source's `patch.x === undefined`
/// arms do. `flag` carries the handler's `patch.x === undefined ? cur.x : patch.x
/// === true` coercion for every boolean field - `closeToTray` and
/// `startMinimized` included, where the stored value is not the answer.
fn next_envelope(cur: &Value, patch: &Map<String, Value>) -> Value {
    let current = |key: &str| cur.get(key).cloned().unwrap_or(Value::Null);
    let flag = |key: &str| json!(patch.get(key).map(|value| value == &Value::Bool(true))
        .unwrap_or_else(|| cur.get(key) == Some(&Value::Bool(true))));
    let mut next = Map::new();
    next.insert("waiverAccepted".into(), current("waiverAccepted"));
    next.insert("ocOnBoot".into(), flag("ocOnBoot"));
    next.insert("activeProfileId".into(), match patch.get("activeProfileId") {
        None => current("activeProfileId"),
        Some(Value::String(id)) if !id.is_empty() => patch["activeProfileId"].clone(),
        Some(_) => Value::Null,
    });
    if patch.contains_key("activeProfileIds") || cur.get("activeProfileIds").is_some() {
        // A raw non-array object is passed through; the store sanitizer owns
        // its values. Anything else (including an array) becomes an empty map.
        next.insert("activeProfileIds".into(), match patch.get("activeProfileIds") {
            None => current("activeProfileIds"),
            Some(Value::Object(_)) => patch["activeProfileIds"].clone(),
            Some(_) => json!({}),
        });
    }
    next.insert("ocMode".into(), current("ocMode"));
    if cur.get("ocModes").is_some() { next.insert("ocModes".into(), current("ocModes")); }
    next.insert("advancedModeAccepted".into(), current("advancedModeAccepted"));
    next.insert("startWithWindows".into(), flag("startWithWindows"));
    if patch.contains_key("rtssOnBoot") || cur.get("rtssOnBoot").is_some() {
        next.insert("rtssOnBoot".into(), flag("rtssOnBoot"));
    }
    if patch.get("lastSeenChangelogVersion").and_then(Value::as_str).is_some()
        || cur.get("lastSeenChangelogVersion").and_then(Value::as_str).is_some() {
        next.insert("lastSeenChangelogVersion".into(),
            patch.get("lastSeenChangelogVersion").and_then(Value::as_str)
                .map(|version| json!(version))
                .unwrap_or_else(|| current("lastSeenChangelogVersion")));
    }
    if patch.get("navIntroSeenVersion").and_then(Value::as_str).is_some()
        || cur.get("navIntroSeenVersion").and_then(Value::as_str).is_some() {
        next.insert("navIntroSeenVersion".into(),
            patch.get("navIntroSeenVersion").and_then(Value::as_str)
                .map(|version| json!(version))
                .unwrap_or_else(|| current("navIntroSeenVersion")));
    }
    next.insert("startMinimized".into(), flag("startMinimized"));
    next.insert("closeToTray".into(), flag("closeToTray"));
    next.insert("arcSleep".into(), next_arc_sleep(cur, patch));
    next.insert("monitorLogToFile".into(), flag("monitorLogToFile"));
    if patch.contains_key("monitorLogMetrics") || cur.get("monitorLogMetrics").is_some() {
        let metrics = match patch.get("monitorLogMetrics") {
            None => current("monitorLogMetrics"),
            Some(value) => normalized_field("monitorLogMetrics", value, oc_mode_default(cur)),
        };
        next.insert("monitorLogMetrics".into(), metrics);
    }
    {
        let dir = super::settings::valid_monitor_log_dir(patch.get("monitorLogDir"))
            .or_else(|| super::settings::valid_monitor_log_dir(cur.get("monitorLogDir")));
        if let Some(dir) = dir { next.insert("monitorLogDir".into(), json!(dir)); }
    }
    next.insert("deviceId".into(), whole_non_negative(cur.get("deviceId")));
    next.insert("deviceKey".into(), match cur.get("deviceKey") {
        Some(Value::String(key)) if !key.is_empty() => current("deviceKey"),
        _ => Value::Null,
    });
    next.insert("theme".into(), match patch.get("theme") {
        // An invalid patch keeps the CURRENT theme rather than resetting it.
        Some(Value::String(theme)) if THEMES.contains(&theme.as_str()) => patch["theme"].clone(),
        _ => current("theme"),
    });
    next.insert("overlayEnabled".into(), current("overlayEnabled"));
    next.insert("overlayHotkeyLetter".into(), current("overlayHotkeyLetter"));
    next.insert("postprocessScaleHotkey".into(),
        patch.get("postprocessScaleHotkey").cloned()
            .or_else(|| cur.get("postprocessScaleHotkey").cloned()).unwrap_or_else(|| json!("Alt+F10")));
    next.insert("overlayPosition".into(), current("overlayPosition"));
    if cur.get("overlayRenderer").is_some() { next.insert("overlayRenderer".into(), current("overlayRenderer")); }
    next.insert("overlayScale".into(), current("overlayScale"));
    next.insert("overlayColor".into(), current("overlayColor"));
    for (key, fallback) in [("overlayLabelColor", "overlayColor"), ("overlayValueColor", "overlayColor")] {
        next.insert(key.into(), cur.get(key).cloned().unwrap_or_else(|| current(fallback)));
    }
    next.insert("overlayTemperatureUnit".into(),
        json!(if cur.get("overlayTemperatureUnit").and_then(Value::as_str) == Some("F") { "F" } else { "C" }));
    next.insert("overlayStats".into(), current("overlayStats"));
    next.insert("overlayDeviceKeys".into(), current("overlayDeviceKeys"));
    next.insert("overlayBgEnabled".into(), current("overlayBgEnabled"));
    next.insert("overlayBgColor".into(), current("overlayBgColor"));
    next.insert("overlayBgOpacity".into(), current("overlayBgOpacity"));
    next.insert("overlayChipNames".into(), current("overlayChipNames"));
    next.insert("overlayPollMs".into(), current("overlayPollMs"));
    next.insert("overlayTheme".into(), current("overlayTheme"));
    next.insert("overlayRecordingPill".into(), flag("overlayRecordingPill"));
    next.insert("recordingToastsEnabled".into(), flag("recordingToastsEnabled"));
    next.insert("advancedOverlayEnabled".into(), current("advancedOverlayEnabled"));
    next.insert("advancedOverlayHotkeyLetter".into(), current("advancedOverlayHotkeyLetter"));
    next.insert("advancedOverlayPosition".into(), current("advancedOverlayPosition"));
    Value::Object(next)
}

/// `normalizeArcSleepSettings({ ...cur.arcSleep, ...patch.arcSleep })`. A
/// non-object patch contributes nothing the normalizer keeps, so only an
/// object patch changes the merged policy.
fn next_arc_sleep(cur: &Value, patch: &Map<String, Value>) -> Value {
    let merged = match patch.get("arcSleep") {
        Some(Value::Object(entries)) => {
            let mut merged = cur.get("arcSleep").and_then(Value::as_object).cloned().unwrap_or_default();
            for (key, value) in entries { merged.insert(key.clone(), value.clone()); }
            Value::Object(merged)
        }
        _ => cur.get("arcSleep").cloned().unwrap_or(Value::Null),
    };
    serde_json::to_value(normalize_arc_sleep_settings(&merged))
        .expect("Arc Sleep settings serialize as a JSON object")
}

/// `Number.isInteger(value) && value >= 0 ? value : null`.
fn whole_non_negative(value: Option<&Value>) -> Value {
    value.filter(|value| value.as_f64().is_some_and(|number| number >= 0.0 && number.fract() == 0.0))
        .cloned().unwrap_or(Value::Null)
}

/// The store's OC-mode default, recovered from the normalized snapshot so the
/// field normalizers keep their constructor-derived fallback.
fn oc_mode_default(cur: &Value) -> &'static str {
    if cur.get("ocMode").and_then(Value::as_str) == Some("advanced") { "advanced" } else { "stock" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::wire::encode_json;
    use std::{fs, path::PathBuf};

    struct Fixture(PathBuf);
    impl Fixture {
        /// Seeds the exact sidecar text captured from the Electron run, so the
        /// patch port is compared against the handler's own file shape.
        fn new(settings: Option<&str>, profiles: &str) -> Self {
            let path = std::env::temp_dir().join(format!("arc-settings-patch-{:032x}", rand::random::<u128>()));
            fs::create_dir(&path).unwrap();
            if let Some(text) = settings { fs::write(path.join("settings.json"), text).unwrap(); }
            fs::write(path.join("profiles.json"), profiles).unwrap();
            Self(path)
        }
        fn store(&self, mode: &str) -> NativeStore { NativeStore::new(self.0.clone(), mode).unwrap() }
        fn bytes(&self, file: &str) -> Option<Vec<u8>> { fs::read(self.0.join(file)).ok() }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            if self.0.parent() == Some(std::env::temp_dir().as_path()) { let _ = fs::remove_dir_all(&self.0); }
        }
    }

    fn equivalent(actual: &Value, expected: &Value) -> bool {
        match (actual, expected) {
            (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
            (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| equivalent(a, b)),
            (Value::Object(a), Value::Object(b)) => a.len() == b.len()
                && a.iter().all(|(key, a)| b.get(key).is_some_and(|b| equivalent(a, b))),
            _ => actual == expected,
        }
    }

    fn fixture_data() -> Value {
        serde_json::from_str(include_str!("fixtures/settings-patch-parity.json")).unwrap()
    }

    fn keys_of(value: &Value) -> Vec<&str> {
        value.as_object().unwrap().keys().map(String::as_str).collect()
    }

    /// Shared-value fixtures store one copy of each envelope and each case
    /// names the index it uses.
    fn shared<'a>(data: &'a Value, case: &Value, field: &str) -> &'a Value {
        &data["values"][case[field].as_u64().unwrap() as usize]
    }

    fn expected_keys<'a>(data: &'a Value, case: &Value, field: &str) -> Vec<&'a str> {
        shared(data, case, field).as_array().unwrap().iter().map(|key| key.as_str().unwrap()).collect()
    }

    /// Replays one case captured from the unmodified handler. `wire` is the
    /// renderer's own tagged encoding of the argument list.
    fn replay(data: &Value, case: &Value) {
        let name = &case["name"];
        let initial_settings = shared(data, case, "initialSettingsJson");
        let initial_settings = initial_settings.as_str();
        let initial_profiles = shared(data, case, "initialProfilesJson").as_str().unwrap();
        let fixture = Fixture::new(initial_settings, initial_profiles);
        let store = fixture.store(case["mode"].as_str().unwrap());
        let before_settings = fixture.bytes("settings.json");
        let before_profiles = fixture.bytes("profiles.json");
        let unchanged = |fixture: &Fixture| {
            assert_eq!(fixture.bytes("settings.json"), before_settings, "{name}: settings must not change");
            assert_eq!(fixture.bytes("profiles.json"), before_profiles, "{name}: profiles must not change");
        };
        let mut calls = Vec::new();
        let registration = &case["registration"];
        // `registrationMode: 'task'` is the packaged adapter; that is also the
        // only mode where a registration failure can fail the save.
        let kind = if registration["mode"] == "task" { BuildKind::Installed } else { BuildKind::Dev };
        let result = match classify(&case["wire"]) {
            Patch::Delegate => {
                assert_eq!(case["delegate"], true, "{name}: expected a delegated patch");
                unchanged(&fixture);
                return;
            }
            Patch::Reject(error) => {
                assert_eq!(case["delegate"], false, "{name}: a rejected payload is decided natively");
                assert_eq!(case["expectedError"].as_str(), Some(error.as_str()), "{name}");
                assert!(shared(data, case, "expectedPersisted").is_null(),
                    "{name}: a rejected patch persists nothing");
                unchanged(&fixture);
                return;
            }
            Patch::Native(patch) => {
                assert_eq!(case["delegate"], false, "{name}: a Phase-1 patch must be native");
                apply(&store, &Value::Object(patch), kind, |enabled| {
                    calls.push(json!(enabled));
                    match registration["error"].as_str() {
                        Some(error) => Err(error.to_owned()),
                        None => Ok(()),
                    }
                })
            }
        };
        assert_eq!(json!(calls), registration["calls"], "{name}: registration");
        if let Some(expected) = case["expectedError"].as_str() {
            let error = result.err().unwrap_or_else(|| panic!("{name}: expected the save to fail with {expected}"));
            assert_eq!(error, expected, "{name}");
        } else {
            let next = result.unwrap_or_else(|error| panic!("{name}: {error}"));
            assert!(equivalent(&next, shared(data, case, "expectedNext")), "{name}: next={next}");
            assert_eq!(keys_of(&next), expected_keys(data, case, "expectedNextKeys"), "{name}: next key order");
        }
        let persisted: Value = serde_json::from_slice(&fixture.bytes("settings.json")
            .unwrap_or_else(|| panic!("{name}: settings were not persisted")))
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(equivalent(&persisted, shared(data, case, "expectedPersisted")),
            "{name}: persisted={persisted}");
        assert_eq!(keys_of(&persisted), expected_keys(data, case, "expectedPersistedKeys"),
            "{name}: persisted key order");
        assert_eq!(fixture.bytes("profiles.json"), before_profiles, "{name}: the patch never writes profiles");
    }

    #[test]
    fn phase1_patches_match_the_electron_handler() {
        let data = fixture_data();
        let cases = data["cases"].as_array().unwrap();
        assert!(cases.len() >= 120, "the differential matrix must stay broad: {}", cases.len());
        for case in cases { replay(&data, case); }
        let delegated = cases.iter().filter(|case| case["delegate"] == true).count();
        // Every still-delegated key gets its own case, plus the mixed/unknown
        // cases; the floor moves with the key list as phases promote keys.
        assert!(delegated >= DELEGATED_KEYS.len(),
            "the delegate matrix must cover every React-owned key: {delegated}");
    }

    /// A2: every React-owned key - and any unknown key - delegates the WHOLE
    /// patch before the store is read or written.
    #[test]
    fn reaction_and_unknown_keys_delegate_without_touching_the_store() {
        let fixture = Fixture::new(None, "{\"schemaVersion\":3,\"profiles\":[]}");
        let sentinel = br#"{"schemaVersion":3,"waiverAccepted":true,"theme":"red"}"#;
        fs::write(fixture.0.join("settings.json"), sentinel).unwrap();
        fs::write(fixture.0.join("profiles.json"), br#"{"schemaVersion":3,"profiles":[]}"#).unwrap();
        let before_modified = fs::metadata(fixture.0.join("settings.json")).unwrap().modified().unwrap();
        let store = fixture.store("advanced");
        let mut patches: Vec<Value> = DELEGATED_KEYS.iter().map(|key| json!({(*key): true})).collect();
        patches.push(json!({"startWithWindows":true,"reactOnlyA":true}));
        patches.push(json!({"arcSleep":{"idleEnabled":true},"reactOnlyB":true}));
        patches.push(json!({"theme":"red","reactOnlyC":true}));
        patches.push(json!({"startWithWindows":true,"monitorLogMetrics":["fps"],"reactOnlyD":100}));
        patches.push(json!({"notAKey":1}));
        for patch in patches {
            let args = encode_json(&json!([patch])).unwrap();
            assert!(handle(&store, &args, BuildKind::Dev).is_none(), "{patch} must delegate");
        }
        assert_eq!(fs::read(fixture.0.join("settings.json")).unwrap(), sentinel);
        assert_eq!(fs::metadata(fixture.0.join("settings.json")).unwrap().modified().unwrap(), before_modified);
        // A delegated patch must not even populate the settings cache.
        assert_eq!(store.settings_store().load_settings_sync().unwrap(), None);
    }

    /// R7: a non-object payload is rejected with the handler's own message,
    /// before any read or write.
    #[test]
    fn non_object_patches_are_rejected_before_the_store_is_read() {
        let fixture = Fixture::new(None, "{\"schemaVersion\":3,\"profiles\":[]}");
        let store = fixture.store("advanced");
        for args in [json!({"t":"array","v":[]}), json!({"t":"array","v":[{"t":"undefined"}]}),
            json!({"t":"array","v":[{"t":"null"}]}), json!({"t":"array","v":[{"t":"string","v":"x"}]}),
            json!({"t":"array","v":[{"t":"number","v":42}]}), json!({"t":"array","v":[{"t":"boolean","v":true}]}),
            json!({"t":"array","v":[{"t":"array","v":[]}]})] {
            assert_eq!(handle(&store, &args, BuildKind::Dev).unwrap().unwrap_err(), PATCH_ERROR);
        }
        assert_eq!(store.settings_store().load_settings_sync().unwrap(), None);
        assert!(!fixture.0.join("settings.json").exists());
    }

    /// R3: the registration is derived from the merged intent and written
    /// BEFORE the settings; a failure still persists, and only a packaged
    /// build whose patch carried explicit startup intent reports the error.
    #[test]
    fn startup_matrix_matches_the_handler() {
        let profiles = json!([{"id":"p1","deviceKey":"gpu-a"}]);
        // (stored settings, expected registration)
        let rows = [
            (json!({"startWithWindows":false,"ocOnBoot":false}), false),
            (json!({"startWithWindows":true,"ocOnBoot":false}), true),
            (json!({"startWithWindows":false,"ocOnBoot":true}), false),
            (json!({"ocOnBoot":true,"activeProfileId":"p1"}), true),
            // The legacy scalar fallback survives a missing profile.
            (json!({"ocOnBoot":true,"activeProfileId":"ghost"}), true),
            (json!({"ocOnBoot":true,"activeProfileIds":{"gpu-a":"p1"}}), true),
            // A bound profile can only be active for its own adapter.
            (json!({"ocOnBoot":true,"activeProfileIds":{"gpu-b":"p1"}}), false),
            (json!({"ocOnBoot":true,"activeProfileIds":{"gpu-a":"ghost"}}), false),
            (json!({"ocOnBoot":true,"activeProfileId":null,"activeProfileIds":{"gpu-a":"p1"}}), true),
        ];
        for (settings, wanted) in rows {
            // `theme` carries no startup intent; `ocOnBoot` does.
            for (patch, explicit_intent) in [(json!({"ocOnBoot":true}), true), (json!({"theme":"light"}), false)] {
                for register_ok in [true, false] {
                    for kind in [BuildKind::Dev, BuildKind::Installed] {
                        let label = format!("{settings} {patch} register_ok={register_ok} {kind:?}");
                        let fixture = Fixture::new(None, "{\"schemaVersion\":3,\"profiles\":[]}");
                        let store = fixture.store("advanced");
                        store.settings_store().save_settings(&settings).unwrap();
                        store.invoke("save-profiles", &encode_json(&json!([profiles])).unwrap()).unwrap();
                        let mut calls = Vec::new();
                        let mut at_registration = Vec::new();
                        let result = apply(&store, &patch, kind, |enabled| {
                            calls.push(enabled);
                            // The registration write must precede the settings
                            // write, so the file still holds the pre-save value.
                            at_registration.push(fs::read(fixture.0.join("settings.json")).ok());
                            if register_ok { Ok(()) } else { Err("startup-set: denied".into()) }
                        });
                        assert_eq!(calls, vec![wanted], "registration intent: {label}");
                        let before = at_registration.pop().unwrap()
                            .map(|bytes| serde_json::from_slice::<Value>(&bytes).unwrap())
                            .unwrap();
                        // Both fields a patch can move still hold their stored
                        // value, so the registration provably runs first.
                        assert_eq!(before["ocOnBoot"], json!(settings["ocOnBoot"] == json!(true)),
                            "the registration runs before the settings write: {label}");
                        // Derive the fallback from the normalizer (the store
                        // runs in advanced mode here) so a future default flip
                        // cannot break this assertion.
                        let expected_theme = settings["theme"].as_str()
                            .filter(|theme| THEMES.contains(theme))
                            .map(str::to_owned)
                            .unwrap_or_else(|| crate::backend::settings::normalize_settings(None, "advanced")["theme"]
                                .as_str().unwrap().to_owned());
                        assert_eq!(before["theme"], json!(expected_theme),
                            "the registration runs before the settings write: {label}");
                        let expected_error = !register_ok && kind != BuildKind::Dev && explicit_intent;
                        match result {
                            Ok(next) => {
                                assert!(!expected_error, "a labelled startup failure must be reported: {label}");
                                assert_eq!(next["ocOnBoot"], patch.get("ocOnBoot").map(|value| value == &json!(true))
                                    .unwrap_or(settings["ocOnBoot"] == json!(true)),
                                    "next mirrors the merged intent: {label}");
                                let read = store.settings_store().load_settings().unwrap();
                                assert_eq!(read["theme"], next["theme"], "the save still persists: {label}");
                            }
                            Err(error) => {
                                assert!(expected_error, "only packaged + explicit intent reports it: {label}");
                                assert_eq!(error, "startup-set: denied", "{label}");
                                let read = store.settings_store().load_settings().unwrap();
                                assert_eq!(read["ocOnBoot"], true,
                                    "settings still persisted on a registration error: {label}");
                            }
                        }
                    }
                }
            }
        }

        // Both enable orders and independent disables use the same shared
        // registration, without touching Windows Task Scheduler or the Run key.
        for launch_first in [true, false] {
            let fixture = Fixture::new(None, "{\"schemaVersion\":3,\"profiles\":[]}");
            let store = fixture.store("advanced");
            store.settings_store().save_settings(&json!({"activeProfileId":"p1"})).unwrap();
            let mut registered = false;
            let mut save = |patch: Value| {
                apply(&store, &patch, BuildKind::Installed, |wanted| {
                    registered = wanted;
                    Ok(())
                }).unwrap();
                registered
            };
            let first = if launch_first { json!({"startWithWindows":true}) } else { json!({"ocOnBoot":true}) };
            let second = if launch_first { json!({"ocOnBoot":true}) } else { json!({"startWithWindows":true}) };
            assert!(save(first));
            assert!(save(second));
            assert!(save(json!({"startWithWindows":false})));
            assert_eq!(store.settings_store().load_settings().unwrap()["ocOnBoot"], true);
            assert!(save(json!({"startWithWindows":true})));
            assert!(save(json!({"ocOnBoot":false})));
            assert_eq!(store.settings_store().load_settings().unwrap()["startWithWindows"], true);
            assert!(!save(json!({"startWithWindows":false})));
        }
    }

    /// S3: the explicit removal action rides the established settings save, so
    /// the registration writer is called once with `false` and both intents
    /// persist off - the next launch's reconcile then has nothing to restore.
    #[test]
    fn removing_the_startup_registration_persists_intent_off() {
        let fixture = Fixture::new(
            Some(r#"{"schemaVersion":3,"startWithWindows":true,"ocOnBoot":true}"#),
            "{\"schemaVersion\":3,\"profiles\":[]}");
        let store = fixture.store("advanced");
        let mut calls = Vec::new();
        let next = apply(&store, &json!({"startWithWindows":false,"ocOnBoot":false}),
            BuildKind::Installed, |enabled| { calls.push(enabled); Ok(()) }).unwrap();
        assert_eq!(calls, vec![false], "one shared registration, written off once");
        assert_eq!(next["startWithWindows"], json!(false));
        assert_eq!(next["ocOnBoot"], json!(false));
        let read = store.settings_store().load_settings().unwrap();
        assert_eq!(read["startWithWindows"], json!(false));
        assert_eq!(read["ocOnBoot"], json!(false));
    }

    /// R4: an Arc Sleep patch merges into the cached policy through the Arc
    /// Sleep writer, so the controller's cached-policy adoption sees it, and
    /// no unrelated field moves.
    #[test]
    fn arc_sleep_patches_merge_through_the_arc_sleep_writer() {
        // The generic save path deliberately cannot replace Arc Sleep state, so
        // the seed is the stored document itself.
        let seed = json!({"schemaVersion":3,
            "waiverAccepted":true,"deviceKey":"gpu-a","ocMode":"advanced","theme":"midnight",
            "activeProfileIds":{"gpu-a":"p1"},"ocModes":{"gpu-a":"advanced"},
            "rtssOnBoot":true,"monitorLogMetrics":["fps"],
            "arcSleep":{"idleEnabled":false,"adaptiveEnabled":false,"idleAfterSeconds":900,"idleFps":30,
                "adaptiveMinFps":90,"adaptiveMaxFps":120,"adaptiveTargetLoadPct":85},
        });
        let fixture = Fixture::new(Some(&seed.to_string()), "{\"schemaVersion\":3,\"profiles\":[]}");
        let store = fixture.store("advanced");
        let before = store.settings_store().load_settings().unwrap();

        let next = apply(&store, &json!({"arcSleep":{"idleEnabled":true,"idleFps":45}}), BuildKind::Dev, |_| Ok(())).unwrap();
        assert_eq!(next["arcSleep"], json!({
            "idleEnabled":true,"adaptiveEnabled":false,"idleAfterSeconds":900,"idleFps":45,
            "adaptiveMinFps":90,"adaptiveMaxFps":120,"adaptiveTargetLoadPct":85,
        }));
        // The controller reads this cache on its next cadence.
        assert_eq!(store.settings_store().load_settings_sync().unwrap().unwrap()["arcSleep"], next["arcSleep"]);
        let after = store.settings_store().load_settings().unwrap();
        for key in ["waiverAccepted", "deviceKey", "activeProfileIds", "ocModes", "rtssOnBoot",
            "monitorLogMetrics", "ocMode", "theme"] {
            assert_eq!(after[key], before[key], "{key} must not move");
        }
        assert_eq!(after["arcSleep"]["idleAfterSeconds"], 900);
    }

    /// Phase 2: the four promoted flags answer the patch-aware `=== true`
    /// coercion - an absent key keeps the stored value and any non-true patch
    /// value is FALSE, never the stored true - and the settings cache that the
    /// `settings-cache` push reads carries the answer for the whole snapshot.
    #[test]
    fn promoted_flags_coerce_the_patch_and_publish_the_cache() {
        let seed = json!({"schemaVersion":3,"startMinimized":true,"closeToTray":true,
            "overlayRecordingPill":true,"recordingToastsEnabled":true,"theme":"red"});
        let flags = |value: &Value| json!([value["startMinimized"], value["closeToTray"],
            value["overlayRecordingPill"], value["recordingToastsEnabled"]]);
        // (patch, expected [startMinimized, closeToTray, pill, toasts]).
        let rows = [
            (json!({"startMinimized":false}), json!([false, true, true, true])),
            (json!({"closeToTray":false}), json!([true, false, true, true])),
            (json!({"overlayRecordingPill":false}), json!([true, true, false, true])),
            (json!({"recordingToastsEnabled":false}), json!([true, true, true, false])),
            // `patch.x === true`: a non-true value reads false, not the stored true.
            (json!({"closeToTray":"true"}), json!([true, false, true, true])),
            (json!({"startMinimized":1}), json!([false, true, true, true])),
            (json!({"overlayRecordingPill":0}), json!([true, true, false, true])),
            (json!({"recordingToastsEnabled":"yes"}), json!([true, true, true, false])),
            // An absent key keeps the stored value.
            (json!({"theme":"light"}), json!([true, true, true, true])),
            (json!({"startWithWindows":true,"closeToTray":false}), json!([true, false, true, true])),
        ];
        for (patch, expected) in rows {
            let fixture = Fixture::new(Some(&seed.to_string()), "{\"schemaVersion\":3,\"profiles\":[]}");
            let store = fixture.store("advanced");
            let next = handle(&store, &encode_json(&json!([patch.clone()])).unwrap(), BuildKind::Dev)
                .unwrap_or_else(|| panic!("{patch} is a native save")).unwrap();
            assert_eq!(flags(&next), expected, "{patch}: reply");
            // The push payload source: a blocking in-memory snapshot, no I/O.
            let snapshot = store.settings_store().load_settings_sync().unwrap()
                .unwrap_or_else(|| panic!("{patch}: the save publishes the settings cache"));
            assert_eq!(flags(&snapshot), expected, "{patch}: pushed snapshot");
            assert_eq!(snapshot["theme"], if patch.get("theme").is_some() { json!("light") } else { json!("red") },
                "{patch}: an unrelated field must not move");
        }
        // The same coercion in the other direction: a stored false becomes true.
        let off = json!({"schemaVersion":3,"startMinimized":false,"closeToTray":false,
            "overlayRecordingPill":false,"recordingToastsEnabled":false});
        let fixture = Fixture::new(Some(&off.to_string()), "{\"schemaVersion\":3,\"profiles\":[]}");
        let store = fixture.store("advanced");
        let next = handle(&store, &encode_json(&json!([{"closeToTray":true}])).unwrap(), BuildKind::Dev)
            .unwrap().unwrap();
        assert_eq!(flags(&next), json!([false, true, false, false]));
        assert_eq!(flags(&store.settings_store().load_settings_sync().unwrap().unwrap()),
            json!([false, true, false, false]));
    }

    /// The navbar-intro marker is a native settings key: its save persists,
    /// answers in the reply, and survives an unrelated later save via the cache.
    #[test]
    fn nav_intro_seen_version_is_a_native_save_and_survives_the_reply() {
        let fixture = Fixture::new(Some(r#"{"schemaVersion":3,"theme":"light","lastSeenChangelogVersion":"1.4.1"}"#),
            "{\"schemaVersion\":3,\"profiles\":[]}");
        let store = fixture.store("advanced");
        let next = handle(&store, &encode_json(&json!([{"navIntroSeenVersion":"1.4.2"}])).unwrap(), BuildKind::Dev)
            .expect("the marker is a native settings key").unwrap();
        assert_eq!(next["navIntroSeenVersion"], "1.4.2");
        assert_eq!(next["lastSeenChangelogVersion"], "1.4.1", "the changelog marker is independent");
        let persisted: Value = serde_json::from_slice(&fixture.bytes("settings.json").unwrap()).unwrap();
        assert_eq!(persisted["navIntroSeenVersion"], "1.4.2");
        assert_eq!(persisted["lastSeenChangelogVersion"], "1.4.1");
        // An unrelated save inherits the marker from the settings cache.
        handle(&store, &encode_json(&json!([{"theme":"red"}])).unwrap(), BuildKind::Dev).unwrap().unwrap();
        let persisted: Value = serde_json::from_slice(&fixture.bytes("settings.json").unwrap()).unwrap();
        assert_eq!(persisted["navIntroSeenVersion"], "1.4.2");
        assert_eq!(persisted["theme"], "red");
    }

    #[test]
    fn snapshot_activation_rejects_stale_deleted_duplicate_and_preserves_current_settings() {
        let original = json!({"id":"p-a","deviceKey":"gpu-a","settings":{"power":1},"name":"Original"});
        for rows in [
            json!([{"id":"p-a","deviceKey":"gpu-a","settings":{"power":2},"name":"Original"}]),
            json!([]),
            json!([original.clone(), original.clone()]),
        ] {
            let fixture = Fixture::new(Some(r#"{"schemaVersion":3,"activeProfileIds":{"gpu-b":"p-b"},"theme":"red"}"#),
                &json!({"schemaVersion":3,"profiles":rows}).to_string());
            let store = fixture.store("advanced");
            let before = store.settings_store().load_settings().unwrap();
            let mut calls = 0;
            assert!(save_snapshot_activation_with_registration(&store, &original, 1, "gpu-a", BuildKind::Dev,
                &[json!({"id":1,"deviceKey":"gpu-a"})], |_| { calls += 1; Ok(()) }).is_err());
            assert_eq!(store.settings_store().load_settings().unwrap(), before);
            assert_eq!(calls, 0);
        }
        let fixture = Fixture::new(Some(r#"{"schemaVersion":3,"ocOnBoot":true,"activeProfileIds":{"gpu-b":"p-b"},"theme":"red"}"#),
            &json!({"schemaVersion":3,"profiles":[original.clone()]}).to_string());
        let store = fixture.store("advanced");
        let mut registered = Vec::new();
        save_snapshot_activation_with_registration(&store, &original, 1, "gpu-a", BuildKind::Dev,
            &[json!({"id":1,"deviceKey":"gpu-a"})],
            |enabled| { registered.push(enabled); Ok(()) }).unwrap();
        let settings = store.settings_store().load_settings().unwrap();
        assert_eq!(settings["activeProfileIds"], json!({"gpu-a":"p-a","gpu-b":"p-b"}));
        assert_eq!(settings["activeProfileId"], "p-a");
        assert_eq!(settings["theme"], "red");
        assert_eq!(registered, [true]);
        assert_eq!(store.settings_store().load_settings_sync().unwrap().unwrap()["activeProfileIds"], settings["activeProfileIds"]);
        assert!(save_snapshot_activation_with_registration(&store, &original, 1, "gpu-alias", BuildKind::Dev,
            &[json!({"id":1,"deviceKey":"gpu-a"})], |_| Ok(())).is_err());
    }

    #[test]
    fn snapshot_activation_reports_registration_failure_after_commit() {
        let original = json!({"id":"p-a","deviceKey":"gpu-a","settings":{}});
        let fixture = Fixture::new(Some(r#"{"schemaVersion":3,"activeProfileIds":{}}"#),
            &json!({"schemaVersion":3,"profiles":[original.clone()]}).to_string());
        let store = fixture.store("advanced");
        let error = save_snapshot_activation_with_registration(&store, &original, 1, "gpu-a", BuildKind::Installed,
            &[json!({"id":1,"deviceKey":"gpu-a"})], |_| Err("registration failed".into())).unwrap_err();
        assert!(error.settings_committed);
        assert_eq!(error.message, "registration failed");
        assert_eq!(store.settings_store().load_settings().unwrap()["activeProfileIds"]["gpu-a"], "p-a");
    }

    /// A persisted profile bound under an older PNP identity, and the inventory
    /// row that still records that alias beside its canonical key.
    const LEGACY_ALIAS: &str = "pnp:PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000";
    const CANONICAL_KEY: &str = "pci:0x00008086:0x0000e20b@3:0.0";

    fn alias_inventory() -> Value {
        json!([{"id":1,"deviceKey":CANONICAL_KEY,"deviceKeys":[CANONICAL_KEY,LEGACY_ALIAS]}])
    }

    fn alias_profile() -> Value {
        json!({"id":"p-a","name":"Legacy","deviceKey":LEGACY_ALIAS,"settings":{"powerLimitW":114}})
    }

    fn persisted_device_key(store: &NativeStore) -> Value {
        super::super::services::native_json(store, "load-profiles", json!([])).unwrap()[0]["deviceKey"].clone()
    }

    /// A profile saved under an older PNP identity activates when the renderer
    /// requests its canonical key: the row is rekeyed to that canonical key and
    /// the active map is keyed the same way, which is the only shape
    /// `active_profile_entries` accepts.
    #[test]
    fn snapshot_activation_rekeys_a_legacy_alias_profile_to_the_canonical_key() {
        let profile = alias_profile();
        let inventory = alias_inventory();
        let rows = inventory.as_array().unwrap();
        let fixture = Fixture::new(Some(r#"{"schemaVersion":3,"activeProfileIds":{}}"#),
            &json!({"schemaVersion":3,"profiles":[profile.clone()]}).to_string());
        let store = fixture.store("advanced");
        let before = fixture.bytes("profiles.json");
        let reply = snapshot_activation_reply_with(&profile, 1, CANONICAL_KEY, false, rows, &Value::Null, 10.0,
            || save_snapshot_activation_with_registration(
                &store, &profile, 1, CANONICAL_KEY, BuildKind::Dev, rows, |_| Ok(())));
        assert_eq!(reply, json!({"status":"success","committed":true}));
        let settings = store.settings_store().load_settings().unwrap();
        assert_eq!(settings["activeProfileIds"][CANONICAL_KEY], "p-a");
        assert_eq!(settings["activeProfileIds"].as_object().unwrap().len(), 1,
            "an alias must never enter the active map");
        assert!(settings["activeProfileIds"].get(LEGACY_ALIAS).is_none());
        assert_eq!(settings["activeProfileId"], "p-a");
        assert_eq!(store.settings_store().load_settings_sync().unwrap().unwrap()["activeProfileIds"],
            settings["activeProfileIds"]);
        let persisted = super::super::services::native_json(&store, "load-profiles", json!([])).unwrap();
        let mut rekeyed = profile.clone();
        rekeyed["deviceKey"] = json!(CANONICAL_KEY);
        assert_eq!(persisted[0], rekeyed,
            "the persisted row is rekeyed to the canonical key with the commit");
        assert_ne!(fixture.bytes("profiles.json"), before);
        // The store's resolver drops a mapping whose key disagrees with the
        // profile row, so the canonical-keyed entry only survives once the row
        // itself is canonical.
        let entries = super::super::profile_store::active_profile_entries(
            &settings, persisted.as_array().unwrap());
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["deviceKey"], CANONICAL_KEY);
        assert_eq!(entries[0]["profileId"], "p-a");
    }

    /// The rekey is compensated when the settings commit never lands, mirroring
    /// the tray path's conditional restore.
    #[test]
    fn snapshot_activation_restores_the_alias_when_the_settings_commit_fails() {
        let profile = alias_profile();
        let inventory = alias_inventory();
        let rows = inventory.as_array().unwrap();
        let fixture = Fixture::new(None, &json!({"schemaVersion":3,"profiles":[profile.clone()]}).to_string());
        // A directory where the settings sidecar belongs makes the activation's
        // settings read fail, so the commit cannot land.
        fs::create_dir(fixture.0.join("settings.json")).unwrap();
        let store = fixture.store("advanced");
        let before = fixture.bytes("profiles.json");
        let error = save_snapshot_activation_with_registration(
            &store, &profile, 1, CANONICAL_KEY, BuildKind::Dev, rows, |_| Ok(())).unwrap_err();
        assert!(!error.conflict, "the proven alias request must reach the settings commit: {}", error.message);
        assert!(!error.settings_committed, "nothing may be committed");
        assert!(store.settings_store().load_settings_sync().unwrap().is_none(),
            "a failed commit publishes no cache");
        assert_ne!(fixture.bytes("profiles.json"), before,
            "the failed activation rekeyed and then restored the row");
        let persisted = super::super::services::native_json(&store, "load-profiles", json!([])).unwrap();
        assert_eq!(persisted[0], profile, "the rekey is rolled back to the alias");
        assert_eq!(persisted_device_key(&store), LEGACY_ALIAS);
    }

    /// A shared or declared-ambiguous alias keeps failing: only a uniquely owned
    /// alias resolves to the requested canonical adapter.
    #[test]
    fn snapshot_activation_still_refuses_a_shared_or_declared_ambiguous_alias() {
        let profile = alias_profile();
        let fixture = Fixture::new(Some(r#"{"schemaVersion":3,"activeProfileIds":{}}"#),
            &json!({"schemaVersion":3,"profiles":[profile.clone()]}).to_string());
        let store = fixture.store("advanced");
        let before = fixture.bytes("profiles.json");
        let ambiguous = json!([
            {"id":1,"deviceKey":CANONICAL_KEY,"deviceKeys":[CANONICAL_KEY,LEGACY_ALIAS]},
            {"id":2,"deviceKey":"pci:0x00008086:0x0000e20b@4:0.0","deviceKeys":[LEGACY_ALIAS]},
        ]);
        for inventory in [ambiguous, json!([
            {"id":1,"deviceKey":CANONICAL_KEY,"deviceKeys":[CANONICAL_KEY,LEGACY_ALIAS],"identityAmbiguous":true},
        ])] {
            let rows = inventory.as_array().unwrap();
            let reply = snapshot_activation_reply_with(&profile, 1, CANONICAL_KEY, false, rows, &Value::Null, 10.0,
                || panic!("an ambiguous alias must not save"));
            assert_eq!(reply["status"], "unsupported", "{inventory}");
            assert_eq!(reply["committed"], false);
            assert_eq!(reply["message"], "The selected GPU identity could not be verified for profile activation.");
            let error = save_snapshot_activation_with_registration(
                &store, &profile, 1, CANONICAL_KEY, BuildKind::Dev, rows, |_| Ok(())).unwrap_err();
            assert!(error.conflict, "{inventory}");
            assert_eq!(error.message, "profile target is not exactly bound");
            assert_eq!(fixture.bytes("profiles.json"), before, "an ambiguous alias writes nothing");
        }
        assert!(store.settings_store().load_settings_sync().unwrap().is_none());
        // Control: the same request commits once the alias is uniquely owned.
        let inventory = alias_inventory();
        let reply = snapshot_activation_reply_with(&profile, 1, CANONICAL_KEY, false, inventory.as_array().unwrap(),
            &Value::Null, 10.0, || save_snapshot_activation_with_registration(
                &store, &profile, 1, CANONICAL_KEY, BuildKind::Dev, inventory.as_array().unwrap(), |_| Ok(())));
        assert_eq!(reply, json!({"status":"success","committed":true}));
        assert_eq!(persisted_device_key(&store), CANONICAL_KEY);
    }

    /// Gate 4 keeps its exact semantics and runs before any rewrite: snapshot
    /// and persisted row both still carry the alias, so a stale, deleted or
    /// duplicated snapshot conflicts with the snapshot message and writes
    /// nothing.
    #[test]
    fn snapshot_activation_still_conflicts_a_stale_legacy_alias_snapshot() {
        let profile = alias_profile();
        let inventory = alias_inventory();
        let rows = inventory.as_array().unwrap();
        let mut stale = profile.clone();
        stale["settings"]["powerLimitW"] = json!(90);
        for (label, snapshot, stored) in [
            ("stale", stale.clone(), json!([profile.clone()])),
            ("deleted", profile.clone(), json!([])),
            ("duplicate", profile.clone(), json!([profile.clone(), profile.clone()])),
        ] {
            let fixture = Fixture::new(Some(r#"{"schemaVersion":3,"activeProfileIds":{"gpu-b":"p-b"}}"#),
                &json!({"schemaVersion":3,"profiles":stored}).to_string());
            let store = fixture.store("advanced");
            let before = fixture.bytes("profiles.json");
            let error = save_snapshot_activation_with_registration(
                &store, &snapshot, 1, CANONICAL_KEY, BuildKind::Dev, rows, |_| Ok(())).unwrap_err();
            assert!(error.conflict, "{label}: {}", error.message);
            assert_eq!(error.message, "profile snapshot changed, was deleted, or has duplicate IDs", "{label}");
            assert_eq!(fixture.bytes("profiles.json"), before, "{label}: nothing may be written");
            assert!(store.settings_store().load_settings_sync().unwrap().is_none(), "{label}: nothing committed");
        }
    }

    /// A snapshot key the inventory never records for the resolved row is still
    /// refused; only the row's own alias makes the canonical request valid.
    #[test]
    fn snapshot_activation_refuses_a_snapshot_key_unrelated_to_the_resolved_row() {
        let inventory = alias_inventory();
        let rows = inventory.as_array().unwrap();
        let mut profile = alias_profile();
        profile["deviceKey"] = json!("pnp:PCI\\VEN_8086&DEV_E20B&SUBSYS_FFFFFFFF");
        let fixture = Fixture::new(Some(r#"{"schemaVersion":3,"activeProfileIds":{}}"#),
            &json!({"schemaVersion":3,"profiles":[profile.clone()]}).to_string());
        let store = fixture.store("advanced");
        let before = fixture.bytes("profiles.json");
        let reply = snapshot_activation_reply_with(&profile, 1, CANONICAL_KEY, false, rows, &Value::Null, 10.0,
            || panic!("an unrelated snapshot key must not save"));
        assert_eq!(reply["status"], "unsupported");
        assert_eq!(reply["message"], "The profile snapshot targets a different GPU.");
        let error = save_snapshot_activation_with_registration(
            &store, &profile, 1, CANONICAL_KEY, BuildKind::Dev, rows, |_| Ok(())).unwrap_err();
        assert!(error.conflict);
        assert_eq!(error.message, "profile target is not exactly bound");
        assert_eq!(fixture.bytes("profiles.json"), before, "an unrelated snapshot key writes nothing");
        // Control: the row-owned alias in the same slot commits.
        let profile = alias_profile();
        let fixture = Fixture::new(Some(r#"{"schemaVersion":3,"activeProfileIds":{}}"#),
            &json!({"schemaVersion":3,"profiles":[profile.clone()]}).to_string());
        let store = fixture.store("advanced");
        let reply = snapshot_activation_reply_with(&profile, 1, CANONICAL_KEY, false, rows, &Value::Null, 10.0,
            || save_snapshot_activation_with_registration(
                &store, &profile, 1, CANONICAL_KEY, BuildKind::Dev, rows, |_| Ok(())));
        assert_eq!(reply, json!({"status":"success","committed":true}));
        assert_eq!(persisted_device_key(&store), CANONICAL_KEY);
    }

    #[test]
    fn snapshot_activation_accepts_a_valid_vf_profile() {
        let profile = json!({"id":"p-vf","deviceKey":"gpu-a","settings":{
            "vfCurve":[{"voltageV":0.8,"freqMhz":2000},{"voltageV":1.0,"freqMhz":2500}],
            "vfCurveStockReference":[{"voltageV":0.8,"freqMhz":2000},{"voltageV":1.0,"freqMhz":2500}],
            "powerLimitW":114, "fanMode":"auto",
        }});
        let inventory = [json!({"id":1,"deviceKey":"gpu-a","deviceKeys":["alias"]})];
        let fixture = Fixture::new(Some(r#"{"schemaVersion":3,"activeProfileIds":{}}"#),
            &json!({"schemaVersion":3,"profiles":[profile.clone()]}).to_string());
        let store = fixture.store("advanced");
        let live = json!({"vfCurve": [
            {"voltageV":0.8,"freqMhz":2000},{"voltageV":1.0,"freqMhz":2500}
        ]});
        let reply = snapshot_activation_reply_with(&profile, 1, "gpu-a", false, &inventory, &live, 10.0,
            || save_snapshot_activation_with_registration(
                &store, &profile, 1, "gpu-a", BuildKind::Dev, &inventory, |_| Ok(())));
        assert_eq!(reply, json!({"status":"success","committed":true}));
        assert_eq!(store.settings_store().load_settings().unwrap()["activeProfileIds"]["gpu-a"], "p-vf");
    }

    fn vf_profile_10() -> Value {
        let freqs = [1020_i64, 1730, 2090, 2440, 2820, 2950, 3050, 3130, 3220, 3220];
        let points = (0..10).map(|index| json!({
            "voltageV": 0.745 + 0.05 * index as f64,
            "freqMhz": freqs[index],
        })).collect::<Vec<_>>();
        json!({"id":"p-vf","deviceKey":"gpu-a","settings":{
            "vfCurve": points.clone(),
            "vfCurveStockReference": points,
            "powerLimitW":114, "fanMode":"auto",
        }})
    }

    fn vf_live(freqs: [i64; 10]) -> Value {
        json!({"vfCurve": (0..10).map(|index| json!({
            "voltageV": 0.745 + 0.05 * index as f64,
            "freqMhz": freqs[index],
        })).collect::<Vec<_>>()})
    }

    #[test]
    fn snapshot_activation_commits_a_small_normalized_vf_profile() {
        let profile = vf_profile_10();
        let live = vf_live([1020, 1730, 2090, 2440, 2810, 2950, 3050, 3130, 3220, 3220]);
        let inventory = [json!({"id":1,"deviceKey":"gpu-a","deviceKeys":["alias"]})];
        let fixture = Fixture::new(Some(r#"{"schemaVersion":3,"activeProfileIds":{}}"#),
            &json!({"schemaVersion":3,"profiles":[profile.clone()]}).to_string());
        let store = fixture.store("advanced");
        let reply = snapshot_activation_reply_with(&profile, 1, "gpu-a", false, &inventory, &live, 10.0,
            || save_snapshot_activation_with_registration(
                &store, &profile, 1, "gpu-a", BuildKind::Dev, &inventory, |_| Ok(())));
        assert_eq!(reply, json!({"status":"success","committed":true}));
        assert_eq!(store.settings_store().load_settings().unwrap()["activeProfileIds"]["gpu-a"], "p-vf");
    }

    #[test]
    fn snapshot_activation_refuses_a_divergent_normalized_vf_profile() {
        let profile = vf_profile_10();
        let live = vf_live([1000, 1030, 1380, 1910, 2270, 2630, 2890, 3000, 3090, 3180]);
        let inventory = [json!({"id":1,"deviceKey":"gpu-a","deviceKeys":["alias"]})];
        let fixture = Fixture::new(Some(r#"{"schemaVersion":3,"activeProfileIds":{}}"#),
            &json!({"schemaVersion":3,"profiles":[profile.clone()]}).to_string());
        let store = fixture.store("advanced");
        let before = fixture.bytes("profiles.json");
        let reply = snapshot_activation_reply_with(&profile, 1, "gpu-a", false, &inventory, &live, 10.0,
            || panic!("a divergent activation must not save"));
        assert_eq!(reply["status"], "normalized-divergent");
        assert_eq!(reply["committed"], false);
        assert_eq!(reply["frequencyDeltas"].as_array().unwrap().len(), 10);
        assert!(reply["message"].as_str().unwrap().contains("Re-run Auto Tuning"));
        assert_eq!(store.settings_store().load_settings().unwrap()["activeProfileIds"].as_object().unwrap().len(), 0);
        assert_eq!(fixture.bytes("profiles.json"), before);
    }

    #[test]
    fn snapshot_activation_refuses_an_upward_normalized_vf_profile() {
        let profile = vf_profile_10();
        let live = vf_live([1020, 1730, 2090, 2440, 2820, 2950, 3050, 3130, 3230, 3220]);
        let inventory = [json!({"id":1,"deviceKey":"gpu-a","deviceKeys":["alias"]})];
        let fixture = Fixture::new(Some(r#"{"schemaVersion":3,"activeProfileIds":{}}"#),
            &json!({"schemaVersion":3,"profiles":[profile.clone()]}).to_string());
        let store = fixture.store("advanced");
        let before = fixture.bytes("profiles.json");
        let reply = snapshot_activation_reply_with(&profile, 1, "gpu-a", false, &inventory, &live, 10.0,
            || panic!("an upward activation must not save"));
        assert_eq!(reply["status"], "refused-upward");
        assert_eq!(reply["committed"], false);
        assert_eq!(reply["frequencyDeltas"].as_array().unwrap()[8], json!(10));
        assert_eq!(store.settings_store().load_settings().unwrap()["activeProfileIds"].as_object().unwrap().len(), 0);
        assert_eq!(fixture.bytes("profiles.json"), before);
    }

    #[test]
    fn snapshot_activation_refuses_a_vf_profile_when_live_curve_is_unverifiable() {
        let profile = vf_profile_10();
        let inventory = [json!({"id":1,"deviceKey":"gpu-a","deviceKeys":["alias"]})];
        let fixture = Fixture::new(Some(r#"{"schemaVersion":3,"activeProfileIds":{}}"#),
            &json!({"schemaVersion":3,"profiles":[profile.clone()]}).to_string());
        let store = fixture.store("advanced");
        let before = fixture.bytes("profiles.json");
        let reply = snapshot_activation_reply_with(&profile, 1, "gpu-a", false, &inventory, &Value::Null, 10.0,
            || panic!("an unverifiable VF activation must not save"));
        assert_eq!(reply["status"], "error");
        assert_eq!(reply["committed"], false);
        assert!(reply["message"].as_str().unwrap().contains("could not be verified"));
        assert_eq!(store.settings_store().load_settings().unwrap()["activeProfileIds"].as_object().unwrap().len(), 0);
        assert_eq!(fixture.bytes("profiles.json"), before);
    }

    #[test]
    fn snapshot_activation_refuses_a_vf_profile_with_a_point_count_mismatch() {
        let profile = vf_profile_10();
        let freqs = [1020_i64, 1730, 2090, 2440, 2820, 2950, 3050, 3130, 3220];
        let live = json!({"vfCurve": (0..9).map(|index| json!({
            "voltageV": 0.745 + 0.05 * index as f64,
            "freqMhz": freqs[index],
        })).collect::<Vec<_>>()});
        let inventory = [json!({"id":1,"deviceKey":"gpu-a","deviceKeys":["alias"]})];
        let fixture = Fixture::new(Some(r#"{"schemaVersion":3,"activeProfileIds":{}}"#),
            &json!({"schemaVersion":3,"profiles":[profile.clone()]}).to_string());
        let store = fixture.store("advanced");
        let before = fixture.bytes("profiles.json");
        let reply = snapshot_activation_reply_with(&profile, 1, "gpu-a", false, &inventory, &live, 10.0,
            || panic!("a point-count mismatch must not save"));
        assert_eq!(reply["status"], "normalized-divergent");
        assert_eq!(reply["committed"], false);
        assert!(reply["message"].as_str().unwrap().contains("point count"));
        assert_eq!(store.settings_store().load_settings().unwrap()["activeProfileIds"].as_object().unwrap().len(), 0);
        assert_eq!(fixture.bytes("profiles.json"), before);
    }

    #[test]
    fn snapshot_activation_refuses_an_unparseable_saved_vf_curve() {
        let mut profile = vf_profile_10();
        profile["settings"]["vfCurve"] = json!("not-a-curve");
        let inventory = [json!({"id":1,"deviceKey":"gpu-a","deviceKeys":["alias"]})];
        let fixture = Fixture::new(Some(r#"{"schemaVersion":3,"activeProfileIds":{}}"#),
            &json!({"schemaVersion":3,"profiles":[profile.clone()]}).to_string());
        let store = fixture.store("advanced");
        let before = fixture.bytes("profiles.json");
        let reply = snapshot_activation_reply_with(&profile, 1, "gpu-a", false, &inventory, &Value::Null, 10.0,
            || panic!("an unparseable saved curve must not save"));
        assert_eq!(reply["status"], "error");
        assert_eq!(reply["committed"], false);
        assert!(reply["message"].as_str().unwrap().contains("not a valid native curve"));
        assert_eq!(store.settings_store().load_settings().unwrap()["activeProfileIds"].as_object().unwrap().len(), 0);
        assert_eq!(fixture.bytes("profiles.json"), before);
    }

    #[test]
    fn snapshot_bridge_fails_closed_and_reports_commit_state() {
        let profile = json!({"id":"p-a","deviceKey":"gpu-a","settings":{}});
        let inventory = [json!({"id":1,"deviceKey":"gpu-a","deviceKeys":["alias"]})];
        let fixture = Fixture::new(Some(r#"{"schemaVersion":3,"activeProfileIds":{}}"#),
            &json!({"schemaVersion":3,"profiles":[profile.clone()]}).to_string());
        let store = fixture.store("advanced");
        let run = |mock, key: &str, rows: &[Value], snapshot: &Value| snapshot_activation_reply_with(
            snapshot, 1, key, mock, rows, &Value::Null, 10.0, || save_snapshot_activation_with_registration(
                &store, snapshot, 1, key, BuildKind::Dev, rows, |_| Ok(())));
        assert_eq!(run(true, "gpu-a", &inventory, &profile)["status"], "unsupported");
        assert_eq!(run(false, "alias", &inventory, &profile)["status"], "unsupported");
        assert_eq!(run(false, "gpu-a", &[], &profile)["status"], "unsupported");
        let mut stale = profile.clone(); stale["settings"]["power"] = json!(1);
        assert_eq!(run(false, "gpu-a", &inventory, &stale)["status"], "conflict");
        assert_eq!(run(false, "gpu-a", &inventory, &profile), json!({"status":"success","committed":true}));
        let failure_fixture = Fixture::new(Some(r#"{"schemaVersion":3,"activeProfileIds":{}}"#),
            &json!({"schemaVersion":3,"profiles":[profile.clone()]}).to_string());
        let failure_store = failure_fixture.store("advanced");
        let failure = snapshot_activation_reply_with(&profile, 1, "gpu-a", false, &inventory, &Value::Null, 10.0,
            || save_snapshot_activation_with_registration(&failure_store, &profile, 1, "gpu-a", BuildKind::Installed,
                &inventory, |_| Err("registration".into())));
        assert_eq!(failure, json!({"status":"error","committed":true,"message":"registration"}));
        assert_eq!(failure_store.settings_store().load_settings().unwrap()["activeProfileIds"]["gpu-a"], "p-a");
        let calls = std::cell::Cell::new(0);
        publish_snapshot_activation_commit(&failure, || calls.set(calls.get() + 1), || calls.set(calls.get() + 1));
        assert_eq!(calls.get(), 2);
        publish_snapshot_activation_commit(&json!({"status":"conflict","committed":false}),
            || calls.set(calls.get() + 1), || calls.set(calls.get() + 1));
        assert_eq!(calls.get(), 2);
    }
    #[test]
    fn tray_activation_merges_the_latest_other_gpu_mapping_inside_the_save_queue() {
        let fixture = Fixture::new(
            Some(r#"{"schemaVersion":3,"ocOnBoot":true,"activeProfileId":"p-a","activeProfileIds":{"gpu-a":"p-a"}}"#),
            r#"{"schemaVersion":3,"profiles":[{"id":"p-a","deviceKey":"gpu-a","settings":{}},{"id":"p-b","deviceKey":"gpu-b","settings":{}},{"id":"p-c","deviceKey":"gpu-c","settings":{}}]}"#,
        );
        let store = NativeStore::new(fixture.0.clone(), "advanced").unwrap();
        with_save_queue(|| {
            let mut settings = store.settings_store().load_settings()?;
            settings["activeProfileIds"]["gpu-b"] = json!("p-b");
            store.settings_store().save_settings(&settings)
        }).unwrap();

        let mut startup_calls = Vec::new();
        save_profile_activation_with_registration(
            &store, "p-c", "gpu-c", BuildKind::Installed, false,
            |enabled| { startup_calls.push(enabled); Ok(()) },
        ).unwrap();

        let persisted = store.settings_store().load_settings().unwrap();
        assert_eq!(persisted["activeProfileIds"], json!({
            "gpu-a":"p-a","gpu-b":"p-b","gpu-c":"p-c"
        }));
        assert_eq!(persisted["activeProfileId"], "p-c");
        assert_eq!(startup_calls, [true]);
        assert_eq!(store.settings_store().load_settings_sync().unwrap().unwrap()["activeProfileIds"],
            persisted["activeProfileIds"]);
    }

    #[test]
    fn activation_does_not_erase_compatibility_mapping_committed_after_activation_preparation() {
        let fixture = Fixture::new(
            Some(r#"{"schemaVersion":3,"ocOnBoot":true,"activeProfileId":"p-a","activeProfileIds":{"gpu-a":"p-a"}}"#),
            r#"{"schemaVersion":3,"profiles":[{"id":"p-a","deviceKey":"gpu-a","settings":{}},{"id":"p-b","deviceKey":"gpu-b","settings":{}},{"id":"p-c","deviceKey":"gpu-c","settings":{}}]}"#,
        );
        let store = fixture.store("advanced");
        let mut compatibility_snapshot = store.settings_store().load_settings().unwrap();
        let baseline = compatibility_snapshot["activeProfileIds"].clone();
        compatibility_snapshot["activeProfileIds"]["gpu-c"] = json!("p-c");
        let compatibility_args = encode_json(&json!([compatibility_snapshot, baseline])).unwrap();

        let mut startup_calls = Vec::new();
        save_profile_activation_with_registration_and_hook(
            &store, "p-b", "gpu-b", BuildKind::Installed, false,
            |enabled| { startup_calls.push(enabled); Ok(()) },
            || {
                // A compatibility/native full-snapshot writer commits after
                // the activation request is selected but before its atomic
                // active-map merge.
                store.invoke("save-settings-preserving-active-profiles", &compatibility_args).unwrap();
            },
        ).unwrap();

        let final_settings = store.settings_store().load_settings().unwrap();
        assert_eq!(
            final_settings["activeProfileIds"],
            json!({"gpu-a":"p-a","gpu-b":"p-b","gpu-c":"p-c"}),
            "activation must merge against the compatibility writer's committed map"
        );
        assert_eq!(final_settings["activeProfileId"], "p-b");
        assert_eq!(startup_calls, [true], "startup registration still reflects the committed activation");
    }

    #[test]
    fn profile_identity_rebind_waits_until_activation_commits_its_validated_mapping() {
        use std::{sync::mpsc, thread, time::Duration};

        let _scenario = PROFILE_QUEUE_INTERLEAVING_TEST_LOCK.lock().unwrap();
        let fixture = Fixture::new(
            Some(r#"{"schemaVersion":3,"ocOnBoot":false,"activeProfileId":null,"activeProfileIds":{}}"#),
            r#"{"schemaVersion":3,"profiles":[{"id":"p-a","name":"Before","createdAt":"2026-01-01T00:00:00.000Z","deviceKey":"gpu-a","settings":{},"ocOnBoot":false}]}"#,
        );
        let store = std::sync::Arc::new(fixture.store("advanced"));
        let (validated_tx, validated_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let (rebind_started_tx, rebind_started_rx) = mpsc::channel();
        let (events_tx, events_rx) = mpsc::channel::<(&'static str, Result<(), String>)>();

        // Pause the real activation after it has revalidated the row, while it
        // still owns the profile-mutation lock and before the settings commit.
        let activation = {
            let store = store.clone();
            let events_tx = events_tx.clone();
            thread::spawn(move || {
                save_profile_activation_with_registration_and_hooks(
                    &store,
                    "p-a",
                    "gpu-a",
                    BuildKind::Dev,
                    false,
                    |_| Ok(()),
                    || {},
                    || {
                        validated_tx.send(()).unwrap();
                        resume_rx.recv().unwrap();
                    },
                    || {
                        let rows = super::super::services::native_json(
                            &store,
                            "load-profiles",
                            json!([]),
                        ).unwrap();
                        assert_eq!(
                            rows[0]["deviceKey"],
                            "gpu-a",
                            "the validated row identity must remain unchanged through settings commit",
                        );
                        events_tx.send(("commit", Ok(()))).unwrap();
                    },
                )
                .map_err(|error| error.message)
            })
        };
        validated_rx.recv_timeout(Duration::from_secs(2))
            .expect("activation should reach the post-validation pause");

        // Exercise the actual native `profiles-save` service path: it reads
        // the current row then reaches NativeStore's upsert writer.
        let rebind_args = encode_json(&json!([{
            "id":"p-a","name":"After","createdAt":"2026-01-01T00:00:00.000Z",
            "deviceKey":"gpu-b","settings":{},"ocOnBoot":false
        }])).unwrap();
        let rebind = {
            let store = store.clone();
            let events_tx = events_tx.clone();
            thread::spawn(move || {
                rebind_started_tx.send(()).unwrap();
                let result = super::super::services::invoke(
                    "profiles-save",
                    &rebind_args,
                    super::super::services::ServiceContext {
                        build_kind: BuildKind::Dev,
                        mock_mode: false,
                        store: &store,
                    },
                )
                .ok_or_else(|| "profiles-save was not handled natively".to_owned())
                .and_then(|result| result.map(|_| ()));
                events_tx.send(("rebind", result)).unwrap();
            })
        };
        rebind_started_rx.recv_timeout(Duration::from_secs(2))
            .expect("profile-save worker should enter the native service call");

        // A completion here means the writer crossed the validation/commit
        // boundary. The timeout is only an observation window; the channels
        // gate both operations without sleeps or timing-dependent state edits.
        let early_event = events_rx.recv_timeout(Duration::from_millis(250)).ok();
        resume_tx.send(()).unwrap();
        activation.join().unwrap().unwrap();
        rebind.join().unwrap();

        let mut events = Vec::new();
        if let Some(event) = early_event {
            events.push(event);
        }
        while events.len() < 2 {
            events.push(events_rx.recv_timeout(Duration::from_secs(2)).unwrap());
        }
        assert_eq!(
            events.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            ["commit", "rebind"],
            "the identity writer must linearize after activation's settings commit",
        );
        for (_, result) in events {
            result.unwrap();
        }

        let settings = store.settings_store().load_settings().unwrap();
        assert_eq!(settings["activeProfileIds"], json!({"gpu-a":"p-a"}));
        let profiles = super::super::services::native_json(&store, "load-profiles", json!([])).unwrap();
        assert_eq!(profiles[0]["deviceKey"], "gpu-b");
        // Preserve the existing sequential-save behavior: a later identity
        // rebind does not rewrite the active map, and scalar fallback resolves
        // the active profile against its new bound key.
        let entries = super::super::profile_store::active_profile_entries(
            &settings,
            profiles.as_array().unwrap(),
        );
        assert_eq!(entries[0]["deviceKey"], "gpu-b");
    }

    #[test]
    fn mock_tray_activation_persists_without_startup_side_effects_and_keeps_other_gpus() {
        let fixture = Fixture::new(
            Some(r#"{"schemaVersion":3,"activeProfileId":"p-a","activeProfileIds":{"gpu-a":"p-a"}}"#),
            r#"{"schemaVersion":3,"profiles":[{"id":"p-a","deviceKey":"gpu-a","settings":{}},{"id":"p-b","deviceKey":"gpu-b","settings":{}}]}"#,
        );
        let store = NativeStore::new(fixture.0.clone(), "advanced").unwrap();
        store.settings_store().load_settings().unwrap();
        store.settings_store().patch_settings(&json!({
            "activeProfileIds":{"gpu-a":"p-a","gpu-b":"p-b"}
        })).unwrap();

        save_profile_activation(&store, "p-b", "gpu-b", BuildKind::Dev, true).unwrap();

        let persisted = store.settings_store().load_settings().unwrap();
        assert_eq!(persisted["activeProfileIds"], json!({"gpu-a":"p-a","gpu-b":"p-b"}));
        assert_eq!(persisted["activeProfileId"], "p-b");
    }

    #[test]
    fn phase1_and_delegated_key_lists_cover_the_handler_patch_keys() {
        assert_eq!(PHASE1_KEYS.iter().filter(|key| DELEGATED_KEYS.contains(key)).count(), 0);
        assert_eq!(PHASE1_KEYS.len() + DELEGATED_KEYS.len(), 37);
        for key in DELEGATED_KEYS { assert!(!PHASE1_KEYS.contains(&key)); }
    }

    #[test]
    fn legacy_overlay_renderer_patch_id_is_canonicalized() {
        assert_eq!(overlay_renderer(&json!("capframex")).unwrap(), "arcpower");
        assert_eq!(overlay_renderer(&json!("arcpower")).unwrap(), "arcpower");
        assert_eq!(overlay_renderer(&json!("rtss")).unwrap(), "rtss");
        assert!(overlay_renderer(&json!("bogus")).is_err());
    }

    // -----------------------------------------------------------------------
    // Native Arc Sleep policy save reaches the controller synchronously
    // -----------------------------------------------------------------------

    #[derive(Clone)]
    struct RetryIo {
        state: std::sync::Arc<std::sync::Mutex<super::super::arc_sleep_limiter::RawState>>,
        fail_elevation: std::sync::Arc<std::sync::atomic::AtomicBool>,
        applies: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl RetryIo {
        fn new(fail_elevation: bool) -> Self {
            Self {
                state: std::sync::Arc::new(std::sync::Mutex::new(
                    super::super::arc_sleep_limiter::RawState { limit: 120, denominator: Some(1), limiter_enabled: true }
                )),
                fail_elevation: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(fail_elevation)),
                applies: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            }
        }
        fn state(&self) -> super::super::arc_sleep_limiter::RawState { *self.state.lock().unwrap() }
        fn applies(&self) -> usize { self.applies.load(std::sync::atomic::Ordering::SeqCst) }
    }

    impl super::super::arc_sleep_limiter::LimiterIo for RetryIo {
        fn rtss_ownership(&self) -> Value {
            let state = self.state();
            let underlay = super::super::arc_sleep_limiter::RawState { limit: 60, denominator: Some(1), limiter_enabled: false };
            json!({"ok": true, "state": state.json(), "underlay": underlay.json(), "disableState": state.with_enabled(false).json()})
        }
        fn rtss_apply(&self, options: &Value) -> Value {
            self.applies.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.fail_elevation.load(std::sync::atomic::Ordering::SeqCst) {
                return json!({"ok": false, "used": false, "errorCode": "elevation-required", "error": "elevation required"});
            }
            if options.get("expectedState").and_then(super::super::arc_sleep_limiter::parse_raw_state)
                .is_some_and(|expected| expected != self.state()) {
                return json!({"ok": false, "used": false, "conflict": true, "errorCode": "external-change"});
            }
            let limit = options.get("value").and_then(Value::as_i64).unwrap_or(0);
            let enabled = options.get("enabled") == Some(&Value::Bool(true));
            let next = super::super::arc_sleep_limiter::RawState { limit, denominator: Some(1), limiter_enabled: enabled };
            *self.state.lock().unwrap() = next;
            json!({"ok": true, "used": true, "observedState": next.json()})
        }
        fn rtss_restore_state(&self, options: &Value) -> Value {
            let target = options.get("state").and_then(super::super::arc_sleep_limiter::parse_raw_state).unwrap();
            *self.state.lock().unwrap() = target;
            json!({"ok": true, "observedState": target.json()})
        }
        fn rtss_restore(&self, _token: &Value) -> Value { json!({"ok": true}) }
        fn igcl_read(&self, _device_key: Option<&str>) -> Value {
            json!({"ok": false, "errorCode": "unavailable", "error": "no IGCL in this fake"})
        }
        fn igcl_apply(&self, _request: &Value) -> Value {
            json!({"ok": false, "used": false, "errorCode": "unavailable", "error": "no IGCL in this fake"})
        }
    }

    struct PatchSleepStore(std::sync::Arc<NativeStore>);

    impl super::super::arc_sleep_controller::ArcSleepStore for PatchSleepStore {
        fn load(&self) -> Result<Value, String> { self.0.settings_store().load_settings() }
        fn load_cached(&self) -> Option<Value> { self.0.settings_store().load_settings_sync().ok().flatten() }
        fn save(&self, patch: &Value) -> Result<(), String> { self.0.settings_store().save_arc_sleep_state(patch) }
    }

    struct IdlePolicySampler;

    impl super::super::arc_sleep_controller::PolicySampler for IdlePolicySampler {
        fn sample(&self) -> super::super::arc_sleep_controller::Sample {
            super::super::arc_sleep_controller::Sample { idle_ms: Some(120_000.0), ..Default::default() }
        }
    }

    struct FixedPolicyClock;

    impl super::super::arc_sleep_controller::Clock for FixedPolicyClock {
        fn now_ms(&self) -> f64 { 1_000.0 }
    }

    fn policy_controller(store: &std::sync::Arc<NativeStore>, io: RetryIo) -> std::sync::Arc<super::super::arc_sleep_controller::ArcSleepController> {
        std::sync::Arc::new(super::super::arc_sleep_controller::ArcSleepController::new(
            Box::new(io),
            Box::new(IdlePolicySampler),
            Box::new(FixedPolicyClock),
            Box::new(PatchSleepStore(store.clone())),
        ))
    }

    #[test]
    fn same_value_policy_save_reaches_controller_and_discards_invalid_journal() {
        let policy = json!({
            "idleEnabled": false, "adaptiveEnabled": false, "idleAfterSeconds": 300, "idleFps": 30,
            "adaptiveMinFps": 60, "adaptiveMaxFps": 144, "adaptiveTargetLoadPct": 85,
        });
        let initial = json!({
            "schemaVersion": 3,
            "arcSleep": policy,
            "arcSleepJournal": {"version": 2},
            "arcSleepFrameLimitBase": {"enabled": false, "value": 60},
        });
        let fixture = Fixture::new(Some(&initial.to_string()), "[]");
        let store = std::sync::Arc::new(fixture.store("advanced"));
        let io = RetryIo::new(false);
        let controller = policy_controller(&store, io.clone());
        let before_policy = store.settings_store().load_settings().unwrap()["arcSleep"].clone();
        assert_eq!(before_policy, policy, "the save is a same-value policy patch");

        let mut synced = Vec::new();
        let mut registration_calls = 0;
        let saved = apply_detailed_with_arc_sleep(
            &store, &json!({"arcSleep": policy}), BuildKind::Dev,
            |_| { registration_calls += 1; Ok(()) },
            |saved_policy| {
                synced.push(saved_policy.clone());
                controller.with_transaction(None, |tx| tx.set_settings(saved_policy));
            },
        ).unwrap();
        assert_eq!(registration_calls, 1);
        assert_eq!(saved["arcSleep"], before_policy);
        assert_eq!(synced, vec![before_policy], "native save delivered the unchanged policy to the controller");
        assert_eq!(store.settings_store().load_settings().unwrap()["arcSleepJournal"], Value::Null,
            "the controller discarded the unreadable recovery journal on the same-value save");
        assert_eq!(controller.get_snapshot()["status"], json!("disabled"));
        assert_eq!(controller.get_snapshot()["journalProtected"], json!(false));
        assert_eq!(io.applies(), 0);
    }

    #[test]
    fn same_value_policy_save_reaches_controller_and_retries_elevation_required() {
        let policy = json!({
            "idleEnabled": true, "adaptiveEnabled": false, "idleAfterSeconds": 60, "idleFps": 30,
            "adaptiveMinFps": 60, "adaptiveMaxFps": 144, "adaptiveTargetLoadPct": 85,
        });
        let initial = json!({
            "schemaVersion": 3,
            "arcSleep": policy,
            "arcSleepFrameLimitBase": {"enabled": false, "value": 60},
        });
        let fixture = Fixture::new(Some(&initial.to_string()), "[]");
        let store = std::sync::Arc::new(fixture.store("advanced"));
        let io = RetryIo::new(true);
        let controller = policy_controller(&store, io.clone());
        controller.start();
        assert_eq!(controller.get_snapshot()["status"], json!("elevation-required"));
        assert_eq!(io.applies(), 1);
        io.fail_elevation.store(false, std::sync::atomic::Ordering::SeqCst);

        let before_policy = store.settings_store().load_settings().unwrap()["arcSleep"].clone();
        assert_eq!(before_policy, policy, "the retry save is the same policy value");
        let mut synced = Vec::new();
        apply_detailed_with_arc_sleep(
            &store, &json!({"arcSleep": policy}), BuildKind::Dev, |_| Ok(()),
            |saved_policy| {
                synced.push(saved_policy.clone());
                controller.with_transaction(None, |tx| tx.set_settings(saved_policy));
            },
        ).unwrap();
        assert_eq!(synced, vec![before_policy], "unchanged save reaches set_settings synchronously");
        assert_eq!(controller.get_snapshot()["status"], json!("idle"), "elevation refusal retried on save");
        assert_eq!(io.applies(), 2);
        assert_eq!(io.state().limit, 30, "the idle cap was applied after the retry");
    }

    #[test]
    fn non_arc_sleep_policy_save_does_not_notify_the_controller() {
        let fixture = Fixture::new(Some(r#"{"schemaVersion":3,"theme":"classic"}"#), "[]");
        let store = fixture.store("advanced");
        let mut calls = 0;
        apply_detailed_with_arc_sleep(
            &store, &json!({"theme": "dark"}), BuildKind::Dev, |_| Ok(()),
            |_| calls += 1,
        ).unwrap();
        assert_eq!(calls, 0, "only Arc Sleep policy saves invoke the controller");
    }

    #[test]
    fn changed_policy_save_notifies_controller_with_the_normalized_policy() {
        let fixture = Fixture::new(Some(r#"{"schemaVersion":3,"arcSleep":{"idleEnabled":false}}"#), "[]");
        let store = fixture.store("advanced");
        let mut synced = Vec::new();
        apply_detailed_with_arc_sleep(
            &store, &json!({"arcSleep": {"idleEnabled": true, "idleAfterSeconds": 900}}), BuildKind::Dev,
            |_| Ok(()),
            |saved_policy| synced.push(saved_policy.clone()),
        ).unwrap();
        assert_eq!(synced.len(), 1, "changed policy save notifies the controller synchronously");
        assert_eq!(synced[0]["idleEnabled"], json!(true));
        assert_eq!(synced[0]["idleAfterSeconds"], json!(900));
        assert_eq!(synced[0]["idleFps"], json!(30), "the controller receives the normalized policy");
    }
}
