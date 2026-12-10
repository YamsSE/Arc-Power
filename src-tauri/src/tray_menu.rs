//! Custom-drawn tray context menu.
//!
//! The native Win32 menu stays attached to the tray as the fallback: this
//! module only takes over once a hidden WebView has loaded and signalled
//! readiness. The first right-click can therefore show the native menu while
//! the WebView cold-loads; every later open is warm. The window is created
//! lazily on the first tray interaction and reused (hidden) afterwards.
//!
//! The renderer owns presentation, keyboard and layout; the host owns the tray
//! rect, the monitor work area, the scale-factor conversion and the action
//! dispatch. Action ids are the native menu ids, so both menus share one
//! vocabulary and the profile dispatch/rebuild path.

use serde_json::{json, Value};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, Rect};

use crate::tray::{self, TrayActivation};

pub const LABEL: &str = "tray-menu-1000000";
const ROLE: &str = "tray-menu";
const CREATE_DELAY: Duration = Duration::from_millis(25);
const SHOW_WATCHDOG: Duration = Duration::from_millis(300);
const BLUR_SUPPRESSION: Duration = Duration::from_millis(250);
const INITIAL_WIDTH: f64 = 300.0;
const INITIAL_HEIGHT: f64 = 380.0;
/// Upper bound for the CSS-pixel bounds the renderer may request. The menu is
/// small; this rejects a compromised renderer asking for an arbitrary window.
const MAX_CSS_WIDTH: f64 = 1200.0;
const MAX_CSS_HEIGHT: f64 = 1200.0;
const MAX_CSS_ORIGIN: f64 = 100_000.0;
const MAX_ACTION_ID: usize = 512;

#[derive(Default)]
struct State {
    creating: bool,
    ready: bool,
    unavailable: bool,
    visible: bool,
    shown: bool,
    /// A blur may precede the tray event for the same closing gesture.
    closed_by_blur: Option<Instant>,
    opened_at: Option<Instant>,
    create_started: Option<Instant>,
    previous_foreground: Option<isize>,
    scale: f64,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| Mutex::new(State { scale: 1.0, ..State::default() }))
}

fn write_log(message: &str) {
    let Some(appdata) = std::env::var_os("APPDATA") else { return; };
    let directory = PathBuf::from(appdata).join("ArcPower");
    let _ = std::fs::create_dir_all(&directory);
    let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true)
        .open(directory.join("webview.log")) else { return; };
    let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs()).unwrap_or(0);
    let _ = writeln!(file, "{seconds} [tray-menu] {message}");
}

#[cfg(windows)]
fn foreground_window() -> Option<isize> {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let window = unsafe { GetForegroundWindow() };
    (!window.is_null()).then_some(window as isize)
}

#[cfg(not(windows))]
fn foreground_window() -> Option<isize> { None }

#[cfg(windows)]
fn restore_foreground(window: Option<isize>) {
    use windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
    if let Some(window) = window.filter(|window| *window != 0) {
        unsafe { SetForegroundWindow(window as *mut core::ffi::c_void); }
    }
}

#[cfg(not(windows))]
fn restore_foreground(_window: Option<isize>) {}

fn suppress_blur_click(elapsed: Option<Duration>, position: Option<(f64, f64)>,
    bounds: Option<(f64, f64, f64, f64)>) -> bool {
    if !elapsed.is_some_and(|elapsed| elapsed <= BLUR_SUPPRESSION) { return false; }
    match (position, bounds) {
        (Some((x, y)), Some((left, top, width, height))) =>
            x >= left && y >= top && x < left + width && y < top + height,
        _ => true,
    }
}

fn log_click(path: &str, before: bool, after: bool) {
    let timestamp_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|time| time.as_millis()).unwrap_or(0);
    write_log(&format!("click timestamp_ms={timestamp_ms} path={path} blur_before={before} blur_after={after}"));
}

/// Handle a right-click on the tray icon. Returns true when this module owns
/// the click; false means the caller must show the native menu immediately.
pub fn toggle(app: &AppHandle, rect: Rect, position: tauri::PhysicalPosition<f64>) -> bool {
    let before = {
        let Ok(mut state) = state().lock() else {
            log_click("native-fallback-state-lock", false, false);
            return false;
        };
        let before = state.closed_by_blur.is_some();
        let blur = state.closed_by_blur.take();
        let exists = app.get_webview_window(LABEL).is_some();
        // Cold/unavailable paths must never be blocked by a stale blur.
        if state.unavailable || !state.ready || !exists {
            log_click("native-fallback-not-ready", before, false);
            return false;
        }
        if state.visible {
            drop(state);
            log_click("suppressed-visible-closing-click", before, false);
            hide(app, true, false);
            return true;
        }
        let bounds = physical_rect(rect).ok().filter(|(_, _, w, h)| *w > 0.0 && *h > 0.0);
        if suppress_blur_click(blur.map(|at| at.elapsed()), Some((position.x, position.y)), bounds) {
            log_click("suppressed-recent-blur", before, false);
            return true;
        }
        before
    };
    if let Err(error) = open(app, rect) {
        write_log(&format!("open failed: {error}"));
        log_click("native-fallback-open-error", before, false);
        return false;
    }
    log_click("webview", before, false);
    true
}

/// Start the hidden cold WebView once, after a native fallback menu has closed.
/// Keeping creation out of the open gesture means the modal HMENU never
/// competes with WebView2 startup.
pub fn create_if_needed(app: &AppHandle) {
    let should_create = {
        let Ok(mut state) = state().lock() else { return; };
        if state.unavailable || state.ready || state.creating
            || app.get_webview_window(LABEL).is_some() {
            return;
        }
        state.creating = true;
        state.create_started = Some(Instant::now());
        true
    };
    if should_create { schedule_create(app.clone()); }
}

fn schedule_create(app: AppHandle) {
    std::thread::spawn(move || {
        // Let a just-opened native fallback menu settle before the hidden
        // WebView starts competing for the UI thread.
        std::thread::sleep(CREATE_DELAY);
        let create_app = app.clone();
        let _ = app.run_on_main_thread(move || {
            match crate::create_auxiliary_window(&create_app, LABEL, ROLE, 0.0, 0.0, INITIAL_WIDTH, INITIAL_HEIGHT, None) {
                Ok(_) => write_log("window created (hidden)"),
                Err(error) => {
                    write_log(&format!("window creation failed: {error}"));
                    if let Ok(mut state) = state().lock() {
                        state.creating = false;
                        state.create_started = None;
                        // A failed WebView would otherwise retry on every
                        // click; keep the native menu for this session.
                        state.unavailable = true;
                    }
                }
            }
        });
    });
}

fn open(app: &AppHandle, rect: Rect) -> Result<(), String> {
    if app.get_webview_window(LABEL).is_none() {
        return Err("Tray menu window is unavailable".into());
    }
    let (payload, scale) = open_payload(app, rect)?;
    {
        let mut state = state().lock().map_err(|_| "tray menu state lock failed")?;
        if state.visible { return Ok(()); }
        state.visible = true;
        state.shown = false;
        state.closed_by_blur = None;
        state.opened_at = Some(Instant::now());
        state.previous_foreground = foreground_window();
        state.scale = scale;
    }
    let encoded = arc_power_tauri::backend::wire::encode_json(&json!([payload]))
        .map_err(|error| error.to_string())?;
    if let Err(error) = app.emit_to(LABEL, "arc-power:broker-event",
        json!({"channel":"tray-menu:open","args":encoded})) {
        if let Ok(mut state) = state().lock() {
            state.visible = false;
            state.shown = false;
            state.opened_at = None;
        }
        return Err(error.to_string());
    }
    start_show_watchdog(app.clone());
    Ok(())
}

/// If the renderer never acknowledges the open, fall back instead of leaving
/// the right-click doing nothing.
fn start_show_watchdog(app: AppHandle) {
    let token = state().lock().ok().and_then(|state| state.opened_at);
    std::thread::spawn(move || {
        std::thread::sleep(SHOW_WATCHDOG);
        let pending = state().lock().ok().is_some_and(|state| {
            state.visible && !state.shown && state.opened_at == token
        });
        if pending {
            write_log("open watchdog fired; showing native menu");
            hide(&app, false, false);
            tray::show_native_menu(&app);
        }
    });
}

/// TrayIconEvent/TrayIcon::rect report physical pixels. Logical rects are
/// rejected rather than silently double-converting; the caller then keeps the
/// native menu for that click.
fn physical_rect(rect: Rect) -> Result<(f64, f64, f64, f64), String> {
    match (rect.position, rect.size) {
        (tauri::Position::Physical(position), tauri::Size::Physical(size)) => Ok((
            f64::from(position.x), f64::from(position.y),
            f64::from(size.width), f64::from(size.height),
        )),
        _ => Err("Tray icon rect is not in physical pixels".into()),
    }
}

fn open_payload(app: &AppHandle, rect: Rect) -> Result<(Value, f64), String> {
    let broker = app.try_state::<std::sync::Arc<crate::Broker>>()
        .ok_or("Tray menu is unavailable before the host is ready")?;
    let (anchor_x, anchor_y, anchor_width, anchor_height) = physical_rect(rect)?;
    let center_x = anchor_x + anchor_width / 2.0;
    let center_y = anchor_y + anchor_height / 2.0;
    let monitor = app.monitor_from_point(center_x, center_y).ok().flatten()
        .or_else(|| app.primary_monitor().ok().flatten());
    let (work_x, work_y, work_width, work_height, monitor_x, monitor_y, monitor_width, monitor_height, scale) = match monitor {
        Some(monitor) => {
            let work = monitor.work_area();
            let position = monitor.position();
            let size = monitor.size();
            let scale = {
                let scale = monitor.scale_factor();
                if scale.is_finite() && scale > 0.0 { scale } else { 1.0 }
            };
            (f64::from(work.position.x), f64::from(work.position.y),
             f64::from(work.size.width), f64::from(work.size.height),
             f64::from(position.x), f64::from(position.y),
             f64::from(size.width), f64::from(size.height), scale)
        }
        None => (0.0, 0.0, 1920.0, 1040.0, 0.0, 0.0, 1920.0, 1080.0, 1.0),
    };
    let content = tray::tray_menu_content(&broker.native_store);
    let payload = json!({
        "theme": content["theme"],
        "profiles": content["profiles"],
        "anchor": {
            "x": anchor_x / scale,
            "y": anchor_y / scale,
            "width": anchor_width / scale,
            "height": anchor_height / scale,
        },
        "workArea": {
            "x": work_x / scale,
            "y": work_y / scale,
            "width": work_width / scale,
            "height": work_height / scale,
        },
        "monitorArea": {
            "x": monitor_x / scale,
            "y": monitor_y / scale,
            "width": monitor_width / scale,
            "height": monitor_height / scale,
        },
    });
    Ok((payload, scale))
}

pub fn renderer_ready(app: &AppHandle, target: &str) {
    if target != LABEL { return; }
    // A ready signal from a window that no longer exists (destroyed after a
    // renderer failure, then a queued event) must not revive the menu:
    // `unavailable` stays sticky for the session so the native menu remains
    // the fallback instead of a dead WebView.
    if app.get_webview_window(LABEL).is_none() { return; }
    let ready_after = state().lock().ok().and_then(|mut state| {
        if state.ready || state.unavailable { return None; }
        state.ready = true;
        state.creating = false;
        state.create_started.take().map(|started| started.elapsed())
    });
    if let Some(elapsed) = ready_after {
        // Cold-create cost (WebView2 + document load) is kept separate from a
        // warm open, which is measured in the 'shown' command.
        write_log(&format!("renderer ready in {} ms", elapsed.as_millis()));
    }
}

pub fn renderer_failed(app: &AppHandle) {
    write_log("renderer failed; native menu remains the fallback");
    if let Ok(mut state) = state().lock() {
        state.ready = false;
        state.creating = false;
        state.create_started = None;
        state.unavailable = true;
        state.visible = false;
        state.shown = false;
        state.opened_at = None;
    }
    if let Some(window) = app.get_webview_window(LABEL) { let _ = window.destroy(); }
}

pub fn window_destroyed(_app: &AppHandle) {
    if let Ok(mut state) = state().lock() {
        state.ready = false;
        state.creating = false;
        state.visible = false;
        state.shown = false;
        state.opened_at = None;
        state.previous_foreground = None;
    }
}

/// Focus loss may precede the closing tray click; suppression is time-bounded.
pub fn hide(app: &AppHandle, restore_focus: bool, closed_by_blur: bool) {
    let (was_visible, previous, window) = {
        let Ok(mut state) = state().lock() else { return; };
        let was_visible = state.visible;
        state.visible = false;
        state.shown = false;
        state.opened_at = None;
        state.closed_by_blur = (closed_by_blur && was_visible).then(Instant::now);
        (was_visible, state.previous_foreground, app.get_webview_window(LABEL))
    };
    if let Some(window) = window { let _ = window.hide(); }
    if restore_focus && was_visible { restore_foreground(previous); }
}

pub fn focus_gained() {
    if let Ok(mut state) = state().lock() { state.closed_by_blur = None; }
}

fn css_bounds(value: &Value) -> Result<(f64, f64, f64, f64), String> {
    let number = |key: &str| value[key].as_f64().filter(|value| value.is_finite())
        .ok_or_else(|| format!("Invalid tray menu bounds: {key}"));
    let (x, y, width, height) = (number("x")?, number("y")?, number("width")?, number("height")?);
    if x.abs() > MAX_CSS_ORIGIN || y.abs() > MAX_CSS_ORIGIN
        || !(40.0..=MAX_CSS_WIDTH).contains(&width)
        || !(20.0..=MAX_CSS_HEIGHT).contains(&height) {
        return Err("Tray menu bounds exceed limits".into());
    }
    Ok((x, y, width, height))
}

/// A rectangle in physical pixels, relative to the popup window's origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PixelRect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

impl PixelRect {
    fn right(self) -> i32 { self.x.saturating_add(self.width) }
    fn bottom(self) -> i32 { self.y.saturating_add(self.height) }

    /// Clip to `outer`; `None` when nothing is left.
    fn intersect(self, outer: PixelRect) -> Option<PixelRect> {
        let left = self.x.max(outer.x);
        let top = self.y.max(outer.y);
        let right = self.right().min(outer.right());
        let bottom = self.bottom().min(outer.bottom());
        (right > left && bottom > top).then_some(PixelRect {
            x: left, y: top, width: right - left, height: bottom - top,
        })
    }
}

/// Widest gap that still counts as "these panels are joined". The layout gap is
/// 6 CSS px; the bound only has to survive a very high scale factor.
const REGION_BRIDGE_GAP: i32 = 48;

/// The window's clickable area: the visible panels plus the strip that joins
/// them - never their bounding box. `tao` only offers whole-window
/// click-through (`ignore_cursor_events`), which would also make the panels
/// themselves unclickable, so the host shapes the window instead: outside these
/// rectangles the window does not exist for the mouse and a click falls
/// through to whatever is underneath.
fn hit_region_rects(window: PixelRect, panels: &[PixelRect]) -> Vec<PixelRect> {
    let mut rects: Vec<PixelRect> = panels.iter()
        .filter_map(|panel| panel.intersect(window))
        .collect();
    if rects.is_empty() { return vec![window]; }
    let mut bridges = Vec::new();
    for (index, first) in rects.iter().enumerate() {
        for second in rects.iter().skip(index + 1) {
            if let Some(bridge) = gap_bridge(*first, *second) { bridges.push(bridge); }
        }
    }
    rects.extend(bridges);
    rects
}

/// The strip between two panels that sit side by side (or stacked) with a small
/// gap. It spans only the overlap of the other axis, so the bridge never
/// reopens the blank area beside a shorter panel.
fn gap_bridge(first: PixelRect, second: PixelRect) -> Option<PixelRect> {
    let (left, right) = if first.x <= second.x { (first, second) } else { (second, first) };
    if left.right() <= right.x && right.x - left.right() <= REGION_BRIDGE_GAP {
        let top = left.y.max(right.y);
        let bottom = left.bottom().min(right.bottom());
        if bottom > top {
            return Some(PixelRect { x: left.right(), y: top, width: right.x - left.right(), height: bottom - top });
        }
    }
    let (top, bottom) = if first.y <= second.y { (first, second) } else { (second, first) };
    if top.bottom() <= bottom.y && bottom.y - top.bottom() <= REGION_BRIDGE_GAP {
        let left_edge = top.x.max(bottom.x);
        let right_edge = top.right().min(bottom.right());
        if right_edge > left_edge {
            return Some(PixelRect { x: left_edge, y: top.bottom(), width: right_edge - left_edge, height: bottom.y - top.bottom() });
        }
    }
    None
}

/// Panel rectangles from the renderer, in CSS pixels relative to the window
/// origin. An absent list means "the whole window" (no click-through gap).
fn css_panels(value: &Value, window: (f64, f64, f64, f64)) -> Result<Vec<(f64, f64, f64, f64)>, String> {
    let (_, _, width, height) = window;
    let Some(items) = value.as_array() else { return Ok(Vec::new()); };
    if items.is_empty() || items.len() > 2 { return Err("Invalid tray menu panels".into()); }
    let mut panels = Vec::with_capacity(items.len());
    for item in items {
        let number = |key: &str| item[key].as_f64().filter(|value| value.is_finite())
            .ok_or_else(|| format!("Invalid tray menu panel: {key}"));
        let (x, y, panel_width, panel_height) = (number("x")?, number("y")?, number("width")?, number("height")?);
        if !(1.0..=MAX_CSS_WIDTH).contains(&panel_width)
            || !(1.0..=MAX_CSS_HEIGHT).contains(&panel_height)
            || x < -1.0 || y < -1.0
            || x + panel_width > width + 1.0 || y + panel_height > height + 1.0 {
            return Err("Tray menu panel is outside the window".into());
        }
        panels.push((x.max(0.0), y.max(0.0), panel_width, panel_height));
    }
    Ok(panels)
}

#[cfg(windows)]
fn apply_hit_region(window: &tauri::WebviewWindow, rects: &[PixelRect]) -> Result<(), String> {
    use windows_sys::Win32::Graphics::Gdi::{
        CombineRgn, CreateRectRgn, DeleteObject, SetWindowRgn, RGN_OR,
    };
    let Some(first) = rects.first() else { return Ok(()); };
    let hwnd = window.hwnd().map_err(|error| error.to_string())?;
    let region = unsafe { CreateRectRgn(first.x, first.y, first.right(), first.bottom()) };
    if region.is_null() { return Err("Tray menu region allocation failed".into()); }
    for rect in &rects[1..] {
        let part = unsafe { CreateRectRgn(rect.x, rect.y, rect.right(), rect.bottom()) };
        if part.is_null() { continue; }
        unsafe { CombineRgn(region, region, part, RGN_OR as i32) };
        unsafe { DeleteObject(part) };
    }
    // On success the system owns the region; on failure it stays ours.
    if unsafe { SetWindowRgn(hwnd.0.cast(), region, 1) } == 0 {
        unsafe { DeleteObject(region) };
        return Err("Tray menu hit region was rejected".into());
    }
    Ok(())
}

#[cfg(not(windows))]
fn apply_hit_region(_window: &tauri::WebviewWindow, _rects: &[PixelRect]) -> Result<(), String> { Ok(()) }

fn action_id(value: &Value) -> Result<&str, String> {
    let id = value.as_str().filter(|id| !id.is_empty() && id.len() <= MAX_ACTION_ID)
        .ok_or("Invalid tray menu action")?;
    if TrayActivation::parse(id).is_none() {
        return Err("Unknown tray menu action".into());
    }
    Ok(id)
}

/// One role-authorized command from the tray-menu renderer.
pub fn command(app: &AppHandle, broker: &std::sync::Arc<crate::Broker>, payload: &Value) -> Result<Value, String> {
    if broker.mock_mode { return Err("Tray menu is unavailable in mock mode".into()); }
    let op = payload["op"].as_str().ok_or("Missing tray menu operation")?;
    match op {
        "bounds" => {
            // Layout requests are only valid while an open is pending; the
            // renderer cannot reposition a hidden/broken window.
            if !state().lock().map(|state| state.visible).unwrap_or(false) {
                return Err("Tray menu is not open".into());
            }
            let bounds = css_bounds(&payload["bounds"])?;
            let (x, y, width, height) = bounds;
            let panels = css_panels(&payload["panels"], bounds)?;
            let scale = state().lock().map(|state| state.scale).unwrap_or(1.0);
            let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
            let window = app.get_webview_window(LABEL).ok_or("Tray menu window is unavailable")?;
            let physical_x = (x * scale).round().clamp(i32::MIN as f64, i32::MAX as f64) as i32;
            let physical_y = (y * scale).round().clamp(i32::MIN as f64, i32::MAX as f64) as i32;
            let physical_width = (width * scale).round().clamp(1.0, u32::MAX as f64) as u32;
            let physical_height = (height * scale).round().clamp(1.0, u32::MAX as f64) as u32;
            window.set_position(tauri::Position::Physical(
                tauri::PhysicalPosition::new(physical_x, physical_y)))
                .map_err(|error| error.to_string())?;
            window.set_size(tauri::Size::Physical(
                tauri::PhysicalSize::new(physical_width, physical_height)))
                .map_err(|error| error.to_string())?;
            // The window is one transparent rectangle; without a hit region the
            // blank area beside the shorter flyout swallows clicks meant for the
            // window underneath. Shape it to the panels after every resize: a
            // window region is in window coordinates and does not follow a
            // resize on its own.
            let to_px = |value: f64| (value * scale).round().clamp(0.0, i32::MAX as f64) as i32;
            let region = hit_region_rects(
                PixelRect { x: 0, y: 0, width: physical_width as i32, height: physical_height as i32 },
                &panels.iter().map(|(x, y, width, height)| PixelRect {
                    x: to_px(*x), y: to_px(*y), width: to_px(*width).max(1), height: to_px(*height).max(1),
                }).collect::<Vec<_>>(),
            );
            apply_hit_region(&window, &region)?;
            Ok(json!({"ok": true}))
        }
        "shown" => {
            let opened_at = {
                let mut state = state().lock().map_err(|_| "tray menu state lock failed")?;
                if !state.visible || state.shown { return Ok(json!({"ok": true})); }
                state.shown = true;
                state.opened_at
            };
            let window = app.get_webview_window(LABEL).ok_or("Tray menu window is unavailable")?;
            if let Err(error) = window.show() {
                if let Ok(mut state) = state().lock() { state.shown = false; }
                return Err(error.to_string());
            }
            let _ = window.set_always_on_top(true);
            if let Err(error) = window.set_focus() {
                write_log(&format!("focus failed: {error}"));
            }
            if let Some(opened_at) = opened_at {
                // Warm open: right-click -> rendered, positioned, visible.
                write_log(&format!("warm open in {} ms", opened_at.elapsed().as_millis()));
            }
            Ok(json!({"ok": true}))
        }
        "action" => {
            let id = action_id(&payload["id"])?.to_owned();
            let restore = !matches!(id.as_str(), "toggle" | "quit");
            hide(app, restore, false);
            if !tray::activate(app, &id) {
                return Err("Tray menu action could not be dispatched".into());
            }
            Ok(json!({"ok": true}))
        }
        "dismiss" => {
            hide(app, true, false);
            Ok(json!({"ok": true}))
        }
        _ => Err("Unknown tray menu operation".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blur_suppression_requires_recent_click_within_available_bounds() {
        let bounds = Some((10.0, 20.0, 24.0, 24.0));
        assert!(suppress_blur_click(Some(Duration::from_millis(250)), Some((20.0, 30.0)), bounds));
        assert!(!suppress_blur_click(Some(Duration::from_millis(251)), Some((20.0, 30.0)), bounds));
        assert!(!suppress_blur_click(Some(Duration::from_millis(1)), Some((40.0, 30.0)), bounds));
        assert!(suppress_blur_click(Some(Duration::from_millis(1)), None, None));
        assert!(!suppress_blur_click(None, Some((20.0, 30.0)), bounds));
    }

    #[test]
    fn css_bounds_reject_oversized_or_nonfinite_requests() {
        assert!(css_bounds(&json!({"x":-30,"y":500,"width":240,"height":320})).is_ok());
        for invalid in [
            json!({"x":0,"y":0,"width":5000,"height":320}),
            json!({"x":0,"y":0,"width":240,"height":5000}),
            json!({"x":0,"y":0,"width":0,"height":320}),
            json!({"x":200000,"y":0,"width":240,"height":320}),
            json!({"x":0,"y":0,"width":"240","height":320}),
            json!({"x":0,"y":0,"width":240}),
        ] {
            assert!(css_bounds(&invalid).is_err(), "{invalid}");
        }
    }

    fn rect(x: i32, y: i32, width: i32, height: i32) -> PixelRect {
        PixelRect { x, y, width, height }
    }

    #[test]
    fn hit_region_is_the_panels_not_their_bounding_box() {
        // 257 px menu, 117 px flyout to its right: the union is 279x257, but a
        // ~279x140 blank block below the flyout must stay click-through.
        let window = rect(0, 0, 279, 257);
        let menu = rect(0, 0, 117, 257);
        let flyout = rect(123, 0, 156, 117);
        let region = hit_region_rects(window, &[menu, flyout]);
        assert_eq!(region, vec![menu, flyout, rect(117, 0, 6, 117)]);
        let blank = rect(123, 120, 156, 137);
        for area in &region {
            assert!(area.intersect(blank).is_none(), "{area:?} covers the blank block");
        }
    }

    #[test]
    fn hit_region_bridges_the_layout_gap_on_either_side() {
        let window = rect(0, 0, 279, 257);
        // Flyout flipped to the left of the menu.
        let flyout = rect(0, 0, 156, 117);
        let menu = rect(162, 0, 117, 257);
        assert_eq!(hit_region_rects(window, &[menu, flyout]), vec![menu, flyout, rect(156, 0, 6, 117)]);
        // A wide gap is not a layout gap: no bridge is invented.
        let far = rect(0, 0, 60, 60);
        let near = rect(200, 0, 60, 60);
        assert_eq!(hit_region_rects(window, &[near, far]), vec![near, far]);
    }

    #[test]
    fn hit_region_falls_back_to_the_whole_window_without_panels() {
        let window = rect(0, 0, 240, 257);
        assert_eq!(hit_region_rects(window, &[]), vec![window]);
        // A panel that is entirely outside the window cannot blank it.
        assert_eq!(hit_region_rects(window, &[rect(400, 0, 100, 100)]), vec![window]);
        // A panel larger than the window is clipped to the window.
        assert_eq!(hit_region_rects(window, &[rect(-5, -5, 300, 300)]), vec![window]);
    }

    #[test]
    fn css_panels_reject_panels_outside_the_requested_window() {
        let window = (100.0, 100.0, 279.0, 257.0);
        assert_eq!(
            css_panels(&json!([{"x":0,"y":0,"width":117,"height":257}]), window).unwrap(),
            vec![(0.0, 0.0, 117.0, 257.0)]);
        assert!(css_panels(&Value::Null, window).unwrap().is_empty());
        for invalid in [
            json!([]),
            json!([{"x":0,"y":0,"width":117,"height":257},{"x":123,"y":0,"width":156,"height":117},{"x":0,"y":0,"width":10,"height":10}]),
            json!([{"x":0,"y":0,"width":900,"height":257}]),
            json!([{"x":200,"y":0,"width":117,"height":257}]),
            json!([{"x":0,"y":0,"width":117}]),
            json!([{"x":0,"y":0,"width":"117","height":257}]),
        ] {
            assert!(css_panels(&invalid, window).is_err(), "{invalid}");
        }
    }

    #[test]
    fn physical_rect_preserves_physical_pixels_and_rejects_logical_rects() {
        let physical = Rect {
            position: tauri::Position::Physical(tauri::PhysicalPosition::new(100, 200)),
            size: tauri::Size::Physical(tauri::PhysicalSize::new(24, 24)),
        };
        assert_eq!(physical_rect(physical).unwrap(), (100.0, 200.0, 24.0, 24.0));
        let logical = Rect {
            position: tauri::Position::Logical(tauri::LogicalPosition::new(100.0, 200.0)),
            size: tauri::Size::Logical(tauri::LogicalSize::new(24.0, 24.0)),
        };
        assert!(physical_rect(logical).is_err(), "logical rects must not be double-converted");
    }

    #[test]
    fn action_ids_reuse_the_native_menu_vocabulary() {
        for id in ["toggle", "record", "replay", "overlay", "quit", "apply-profile:p1"] {
            assert_eq!(action_id(&json!(id)).unwrap(), id);
        }
        for invalid in [json!(""), json!("unknown"), json!(42), json!("x".repeat(MAX_ACTION_ID + 1))] {
            assert!(action_id(&invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn tray_menu_is_never_passive() {
        assert!(!crate::roles::passive(ROLE));
        assert_eq!(crate::roles::document(ROLE).as_deref(), Some("renderer/tray-menu.html"));
    }
}
