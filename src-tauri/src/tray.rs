//! Native Tauri tray. Window/quit, profile quick actions, recording and overlay
//! toggles route through the native host when it owns them, with the
//! compatibility service retained for delegated and mock operations.
use serde_json::{json, Value};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::Duration;
use tauri::{
    image::Image,
    menu::{Menu, MenuItem, Submenu},
    tray::{MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, Wry,
};
use webview2_com::{Microsoft::Web::WebView2::Win32::ICoreWebView2_3, TrySuspendCompletedHandler};
use windows::core::Interface;

static MAIN_SUSPENDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn webview_log(message: &str) {
    let Some(appdata) = std::env::var_os("APPDATA") else { return; };
    let directory = PathBuf::from(appdata).join("ArcPower");
    let _ = std::fs::create_dir_all(&directory);
    let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true)
        .open(directory.join("webview.log")) else { return; };
    let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs()).unwrap_or(0);
    let _ = writeln!(file, "{seconds} {message}");
}

static TRAY: OnceLock<Mutex<Option<TrayIcon<Wry>>>> = OnceLock::new();
static RECORDING_STATUS: OnceLock<Mutex<&'static str>> = OnceLock::new();
static BASE_ICON: OnceLock<Mutex<Option<(Vec<u8>, u32, u32)>>> = OnceLock::new();

#[derive(Debug, PartialEq, Eq)]
struct QuickProfile {
    id: String,
    label: String,
}

fn profile_menu_label(name: &str) -> String {
    let label: String = name
        .chars()
        .map(|character| if character.is_control() { ' ' } else { character })
        .take(64)
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if label.is_empty() { "Unnamed profile".into() } else { label }
}

fn quick_profiles(profiles: &Value, settings: &Value) -> Vec<QuickProfile> {
    let Some(profiles) = profiles.as_array() else { return Vec::new(); };
    use arc_power_tauri::backend::profile_store::{
        active_profile_entries, is_valid_profile_id, normalize_profile_name, profile_by_id,
    };
    let active: std::collections::HashSet<String> =
        active_profile_entries(settings, profiles)
            .into_iter()
            .filter_map(|entry| entry.get("profileId").and_then(Value::as_str).map(str::to_owned))
            .collect();
    let mut seen = std::collections::HashSet::new();
    profiles
        .iter()
        .filter_map(|profile| {
            let id = profile.get("id").and_then(Value::as_str)?;
            if !is_valid_profile_id(id) { return None; }
            let canonical = profile_by_id(profiles, id)?;
            if !std::ptr::eq(canonical, profile) || !seen.insert(id.to_owned()) { return None; }
            profile.get("settings").filter(|settings| settings.is_object())?;
            let name = normalize_profile_name(profile.get("name").unwrap_or(&Value::Null))?;
            let label = profile_menu_label(&name);
            let marker = if active.contains(id) { " ✓" } else { "" };
            Some(QuickProfile {
                id: id.to_owned(),
                label: format!("Activate Profile: {label}{marker}"),
            })
        })
        .collect()
}

pub fn recording_mode_active(state: &Value, mode: &str) -> Option<bool> {
    if !matches!(mode, "video" | "replay") { return None; }
    state["activeModes"][mode].as_bool().or_else(|| {
        let running = state["running"].as_bool()?;
        let current_mode = state["mode"].as_str()?;
        Some(running && current_mode == mode)
    })
}

fn recording_status() -> &'static Mutex<&'static str> {
    RECORDING_STATUS.get_or_init(|| Mutex::new("ready"))
}

fn base_icon() -> &'static Mutex<Option<(Vec<u8>, u32, u32)>> {
    BASE_ICON.get_or_init(|| Mutex::new(None))
}

fn status_label(status: &str) -> &'static str {
    match status {
        "recording" => "Recording",
        "replay" => "Instant Replay",
        "saving" => "Saving Instant Replay",
        "error" => "Instant Replay failed",
        _ => "Ready",
    }
}

fn status_from_recording_state(state: &Value) -> &'static str {
    if state["instantReplaySave"]["status"].as_str() == Some("saving") { return "saving"; }
    if state["instantReplaySave"]["status"].as_str() == Some("error") { return "error"; }
    let modes = state.get("activeModes").and_then(Value::as_object);
    let video = modes.and_then(|modes| modes.get("video")).and_then(Value::as_bool) == Some(true)
        || (modes.is_none() && state["running"].as_bool() == Some(true) && state["mode"].as_str() == Some("video"));
    let replay = modes.and_then(|modes| modes.get("replay")).and_then(Value::as_bool) == Some(true)
        || (modes.is_none() && state["running"].as_bool() == Some(true) && state["mode"].as_str() == Some("replay"));
    if video { "recording" } else if replay { "replay" } else { "ready" }
}

/// Update the desktop-wide tray badge from the same native recording state
/// stream that feeds the WebView status pill and toasts.
pub fn set_recording_state(state: &Value) -> Result<(), String> {
    let next = status_from_recording_state(state);
    {
        let mut current = recording_status().lock().map_err(|_| "recording tray status lock failed")?;
        if *current == next { return Ok(()); }
        *current = next;
    }
    let Some(tray) = TRAY.get().and_then(|tray| tray.lock().ok().and_then(|tray| tray.as_ref().map(TrayIcon::clone))) else {
        return Ok(());
    };
    tray.set_tooltip(Some(format!("Arc Power - {}", status_label(next)))).map_err(|error| error.to_string())?;
    let icon = if next == "ready" {
        Image::from_bytes(include_bytes!("../../src/assets/tray-icon.png")).map_err(|error| error.to_string())?
    } else {
        let base = base_icon().lock().map_err(|_| "tray icon lock failed")?.clone();
        let Some((mut pixels, width, height)) = base else { return Ok(()) };
        let color = match next { "saving" => [59u8, 130, 246, 255], "replay" => [245u8, 158, 11, 255], _ => [239u8, 68, 68, 255] };
        let radius = (width.min(height) as f32 * 0.22).max(3.0);
        let center_x = width as f32 - radius - 1.0;
        let center_y = radius + 1.0;
        for y in 0..height {
            for x in 0..width {
                let dx = x as f32 - center_x;
                let dy = y as f32 - center_y;
                if dx * dx + dy * dy <= radius * radius {
                    let index = ((y * width + x) * 4) as usize;
                    if index + 3 < pixels.len() { pixels[index..index + 4].copy_from_slice(&color); }
                }
            }
        }
        Image::new_owned(pixels, width, height)
    };
    tray.set_icon(Some(icon)).map_err(|error| error.to_string())
}

pub fn create(app: &AppHandle, store: &arc_power_tauri::backend::native_store::NativeStore,
    events: mpsc::SyncSender<(String, String, Value)>) -> Result<(), String> {
    if TRAY.get().and_then(|tray| tray.lock().ok().and_then(|tray| tray.as_ref().map(|_| ()))).is_some() {
        return Ok(());
    }
    let icon = Image::from_bytes(include_bytes!("../../src/assets/tray-icon.png"))
        .map_err(|error| error.to_string())?;
    if let Ok(mut base) = base_icon().lock() {
        *base = Some((icon.rgba().to_vec(), icon.width(), icon.height()));
    }
    let menu = build_menu(app, store)?;
    let tray_events = events.clone();
    let tray = TrayIconBuilder::new()
        .icon(icon)
        .tooltip("Arc Power")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id.as_ref() {
            "toggle" => toggle_main(app),
            "apply" => { let _ = tray_events.try_send(("main".to_owned(), "tray-action".to_owned(), json!({"action":"apply-profile"}))); }
            "record" => { let _ = tray_events.try_send(("main".to_owned(), "tray-action".to_owned(), json!({"action":"record-toggle"}))); }
            "replay" => { let _ = tray_events.try_send(("main".to_owned(), "tray-action".to_owned(), json!({"action":"replay-toggle"}))); }
            "overlay" => { let _ = tray_events.try_send(("main".to_owned(), "tray-action".to_owned(), json!({"action":"overlay-toggle"}))); }
            id if id.starts_with("apply-profile:") => {
                let profile_id = id.strip_prefix("apply-profile:").unwrap_or_default().to_owned();
                let _ = tray_events.try_send(("main".to_owned(), "tray-action".to_owned(), json!({"action":"apply-profile-id", "profileId": profile_id})));
            }
            "quit" => quit(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if matches!(event, TrayIconEvent::DoubleClick { button: MouseButton::Left, .. }) {
                toggle_main(tray.app_handle());
            }
        })
        .build(app)
        .map_err(|error| error.to_string())?;
    *TRAY.get_or_init(|| Mutex::new(None)).lock().map_err(|_| "tray lock failed")? = Some(tray);
    Ok(())
}

pub fn rebuild(app: &AppHandle, store: &arc_power_tauri::backend::native_store::NativeStore) -> Result<Value, String> {
    let Some(tray) = TRAY.get().and_then(|tray| tray.lock().ok().and_then(|tray| tray.as_ref().map(TrayIcon::clone))) else {
        return Ok(json!({"ok":true}));
    };
    let menu = build_menu(app, store)?;
    tray.set_menu(Some(menu)).map_err(|error| error.to_string())?;
    Ok(json!({"ok":true}))
}

fn build_menu(app: &AppHandle, store: &arc_power_tauri::backend::native_store::NativeStore) -> Result<Menu<Wry>, String> {
    use arc_power_tauri::backend::wire;
    let load = |method: &str| -> Option<Value> {
        let args = wire::encode_json(&json!([])).ok()?;
        let reply = store.invoke(method, &args).ok()?;
        wire::decode(&reply).ok()?.into_json().ok()
    };
    let settings = load("load-settings").unwrap_or_else(|| json!({}));
    let profiles = load("load-profiles").unwrap_or_else(|| json!([]));
    let quick = quick_profiles(&profiles, &settings);
    let toggle = MenuItem::with_id(app, "toggle", "Show / Hide window", true, None::<&str>)
        .map_err(|error| error.to_string())?;
    let profile_items: Vec<MenuItem<Wry>> = quick.iter().map(|profile| {
        MenuItem::with_id(app, format!("apply-profile:{}", profile.id),
            profile.label.clone(), true, None::<&str>)
            .map_err(|error| error.to_string())
    }).collect::<Result<_, _>>()?;
    let profile_item_refs: Vec<&dyn tauri::menu::IsMenuItem<Wry>> = profile_items.iter()
        .map(|item| item as &dyn tauri::menu::IsMenuItem<Wry>).collect();
    let profile_submenu = if profile_item_refs.is_empty() {
        None
    } else {
        Some(Submenu::with_items(app, "Saved Profiles", true, &profile_item_refs)
            .map_err(|error| error.to_string())?)
    };
    let record = MenuItem::with_id(app, "record", "Start / Stop Recording", true, None::<&str>)
        .map_err(|error| error.to_string())?;
    let replay = MenuItem::with_id(app, "replay", "Start / Stop Instant Replay", true, None::<&str>)
        .map_err(|error| error.to_string())?;
    let overlay = MenuItem::with_id(app, "overlay", "Toggle Overlay", true, None::<&str>)
        .map_err(|error| error.to_string())?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)
        .map_err(|error| error.to_string())?;
    let mut items: Vec<&dyn tauri::menu::IsMenuItem<Wry>> = vec![&toggle];
    if let Some(submenu) = &profile_submenu { items.push(submenu); }
    items.extend([
        &record as &dyn tauri::menu::IsMenuItem<Wry>,
        &replay as &dyn tauri::menu::IsMenuItem<Wry>,
        &overlay as &dyn tauri::menu::IsMenuItem<Wry>,
    ]);
    items.push(&quit);
    let menu = Menu::with_items(app, &items).map_err(|error| error.to_string())?;
    Ok(menu)
}

fn toggle_main(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else { return; };
    if window.is_minimized().unwrap_or(false) {
        resume_main_webview(app);
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    } else if window.is_visible().unwrap_or(false) {
        let _ = window.hide();
        suspend_main_webview(app);
    } else {
        resume_main_webview(app);
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// Ask WebView2 to release its renderer memory while the window is hidden to
/// the tray. The DOM is preserved; `resume_main_webview` restores it. The
/// overlay/advanced-overlay/toast windows are separate WebViews and are not
/// affected.
pub fn suspend_main_webview(app: &AppHandle) {
    if MAIN_SUSPENDED.swap(true, std::sync::atomic::Ordering::SeqCst) { return; }
    let app = app.clone();
    std::thread::spawn(move || {
        // Let the hide reach the WebView2 controller; TrySuspend fails on a
        // visible webview.
        std::thread::sleep(Duration::from_millis(300));
        if !MAIN_SUSPENDED.load(std::sync::atomic::Ordering::SeqCst) { return; }
        let Some(window) = app.get_webview_window("main") else { return; };
        let _ = window.with_webview(|webview| {
            let controller = webview.controller();
            let Ok(core) = (unsafe { controller.CoreWebView2() }) else { return; };
            let Ok(core3) = core.cast::<ICoreWebView2_3>() else {
                webview_log("suspend: ICoreWebView2_3 unavailable");
                return;
            };
            // Tauri hides the native window, but WebView2 keeps its own
            // IsVisible state. TrySuspend refuses while that is true.
            let _ = unsafe { controller.SetIsVisible(false) };
            let handler = TrySuspendCompletedHandler::create(Box::new(|result, successful| {
                webview_log(&format!("suspend completed result={result:?} successful={successful}"));
                Ok(())
            }));
            match unsafe { core3.TrySuspend(&handler) } {
                Ok(()) => webview_log("suspend requested"),
                Err(error) => webview_log(&format!("suspend request failed: {error}")),
            }
        });
    });
}

pub fn resume_main_webview(app: &AppHandle) {
    if !MAIN_SUSPENDED.swap(false, std::sync::atomic::Ordering::SeqCst) { return; }
    let Some(window) = app.get_webview_window("main") else { return; };
    let _ = window.with_webview(|webview| {
        let controller = webview.controller();
        let Ok(core) = (unsafe { controller.CoreWebView2() }) else { return; };
        let Ok(core3) = core.cast::<ICoreWebView2_3>() else { return; };
        match unsafe { core3.Resume() } {
            Ok(()) => webview_log("resume"),
            Err(error) => webview_log(&format!("resume failed: {error}")),
        }
        let _ = unsafe { controller.SetIsVisible(true) };
    });
}

fn quit(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        // Attributable first: the artifact must show the exit line before the
        // broker is killed.
        crate::exit_log_write("tray-quit", 0);
        if let Some(broker) = app.try_state::<std::sync::Arc<crate::Broker>>() {
            broker.shutdown();
            broker.allow_exit.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        app.exit(0);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_profiles_list_all_unique_valid_saved_profiles_and_mark_active_ones() {
        let profiles = json!([
            {"id":"p1","name":"Quiet","settings":{"powerLimitW":180}},
            {"id":"p1","name":"Duplicate","settings":{"powerLimitW":190}},
            {"id":"p2","name":"  ","settings":{}},
            {"id":"p3","name":"Gaming","deviceKey":"gpu-a","settings":{"powerLimitW":220}},
            {"id":"p4","name":"Creator","settings":{"powerLimitW":210}},
            {"id":"p5","name":"Spare","settings":{"powerLimitW":200}},
            {"id":"p6","name":"Not saved","settings":null}
        ]);
        let settings = json!({
            "activeProfileIds":{"gpu-a":"p3"},
            "activeProfileId":"p5"
        });
        let quick = quick_profiles(&profiles, &settings);
        assert_eq!(
            quick.iter().map(|profile| profile.id.as_str()).collect::<Vec<_>>(),
            ["p1", "p3", "p4", "p5"]
        );
        assert_eq!(quick[0].label, "Activate Profile: Duplicate");
        assert_eq!(quick[1].label, "Activate Profile: Gaming ✓");
        assert_eq!(quick[2].label, "Activate Profile: Creator");
        assert_eq!(quick[3].label, "Activate Profile: Spare ✓");
        assert!(!quick.iter().any(|profile| profile.label == "Apply active profile"));
    }

    #[test]
    fn quick_profiles_keep_valid_saved_names_longer_than_256_utf16_units() {
        let long_name = "P".repeat(300);
        let profiles = json!([{
            "id":"long-name","name":long_name,"settings":{"powerLimitW":180}
        }]);
        let quick = quick_profiles(&profiles, &json!({}));
        assert_eq!(quick.len(), 1, "valid saved profiles must not be hidden by a new name cap");
        assert_eq!(quick[0].id, "long-name");
        assert!(quick[0].label.starts_with("Activate Profile: "));
    }

    #[test]
    fn quick_profile_labels_strip_control_characters_and_bound_length() {
        assert_eq!(profile_menu_label("  Quiet\nprofile\t"), "Quiet profile");
        assert_eq!(profile_menu_label(&"x".repeat(200)).chars().count(), 64);
        assert_eq!(profile_menu_label(" \n\t "), "Unnamed profile");
    }

    #[test]
    fn quick_profiles_resolve_last_valid_duplicate_and_share_profile_identity_rules() {
        let emoji_128 = "😀".repeat(128);
        let emoji_129 = "😀".repeat(129);
        let profiles = json!([
            {"id":"duplicate","name":"Invalid first","deviceKey":"gpu-a","settings":null},
            {"id":"duplicate","name":"Earlier valid","deviceKey":"gpu-a","settings":{"powerLimitW":180}},
            {"id":"duplicate","name":"Canonical last","deviceKey":"gpu-b","settings":{"powerLimitW":220}},
            {"id":"js-trim","name":"\u{0085}","settings":{}},
            {"id":emoji_128,"name":"Boundary","settings":{}},
            {"id":emoji_129,"name":"Too long","settings":{}}
        ]);
        let settings = json!({"activeProfileIds":{"gpu-b":"duplicate"}});
        let quick = quick_profiles(&profiles, &settings);
        assert_eq!(
            quick.iter().map(|profile| profile.id.as_str()).collect::<Vec<_>>(),
            ["duplicate", "js-trim", emoji_128.as_str()]
        );
        assert_eq!(quick[0].label, "Activate Profile: Canonical last ✓");
        assert_eq!(quick[1].label, "Activate Profile: Unnamed profile");
    }

    #[test]
    fn recording_toggle_requires_a_known_state_and_uses_explicit_modes_first() {
        assert_eq!(recording_mode_active(&json!({"activeModes":{"video":true},"running":false}), "video"), Some(true));
        assert_eq!(recording_mode_active(&json!({"running":true,"mode":"replay"}), "replay"), Some(true));
        assert_eq!(recording_mode_active(&json!({"running":false,"mode":"replay"}), "video"), Some(false));
        assert_eq!(recording_mode_active(&json!({}), "video"), None);
        assert_eq!(recording_mode_active(&json!({"activeModes":{"video":true}}), "audio"), None);
    }

    #[test]
    fn recording_state_badges_match_the_electron_tray_contract() {
        assert_eq!(status_from_recording_state(&json!({"running":false,"activeModes":{"video":false,"replay":false}})), "ready");
        assert_eq!(status_from_recording_state(&json!({"running":true,"activeModes":{"video":true,"replay":false}})), "recording");
        assert_eq!(status_from_recording_state(&json!({"running":true,"activeModes":{"video":false,"replay":true}})), "replay");
        assert_eq!(status_from_recording_state(&json!({"activeModes":{"video":true},"instantReplaySave":{"status":"saving"}})), "saving");
        assert_eq!(status_from_recording_state(&json!({"activeModes":{"video":true},"instantReplaySave":{"status":"error"}})), "error");
        assert_eq!(status_label("recording"), "Recording");
    }
}
