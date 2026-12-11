//! Native RTSS SharedMemoryV2 OSD publisher. Writes Arc Power's Classic
//! telemetry text, reads the foreground application's RTSS FPS/frametime, and
//! owns the OSD slot lifecycle. No Koffi or Electron process is required.
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::c_void,
    path::PathBuf,
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime},
};

const MAPPING_NAME: &str = "RTSSSharedMemoryV2";
const FILE_MAP_ALL_ACCESS: u32 = 0x000F001F;
const SIGNATURE: u32 = 0x52545353;
const MIN_VERSION: u32 = 0x00020000;
const EXT_VERSION: u32 = 0x00020007;
const BUSY_VERSION: u32 = 0x0002000E;
const FRAME_TIME_VERSION: u32 = 0x00020005;
const BUFFER_VERSION: u32 = 0x0002000C;
const API_FLAGS_VERSION: u32 = 0x0002000A;
const GRAPH_SIGNATURE: u32 = 0x47523030;
const OWNER: &[u8] = b"ArcPower";
const HEADER: Header = Header { signature: 0, version: 4, app_entry_size: 8, app_arr_offset: 12, app_arr_size: 16, osd_entry_size: 20, osd_arr_offset: 24, osd_arr_size: 28, frame: 32, busy: 36 };
const ENTRY_TEXT: usize = 0;
const ENTRY_OWNER: usize = 256;
const ENTRY_EX: usize = 512;
const ENTRY_BUFFER: usize = 4608;
const ENTRY_MIN: usize = 512;
const EX_SIZE: usize = 4096;
const BUFFER_SIZE: usize = 262144;
const MAX_TEXT: usize = 4095;
const MAX_MAPPING_BYTES: usize = 64 * 1024 * 1024;
const APP_PROCESS_ID: usize = 0;
const APP_FLAGS: usize = 264;
const APP_TIME0: usize = 268;
const APP_TIME1: usize = 272;
const APP_FRAMES: usize = 276;
const APP_FRAME_TIME_US: usize = 280;
const APP_AVG_FPS: usize = 308;
const APP_FRAME_TIME_COUNT: usize = 920;
const APP_FRAME_TIME_BUFFER: usize = 924;
const APP_FRAME_TIME_CAPACITY: usize = 1024;

const DEFAULT_STATS: &[&str] = &["cpu-util", "cpu-temp", "cpu-power", "memory-util", "gpu-util", "gpu-temp", "gpu-power", "gpu-vram", "fps", "api", "frametime"];
// Match Electron's src/main/fps-rtss.js: an unchanged RTSS token older than
// this bound is stale; the FPS row shows "-" instead of a frozen number.
const RTSS_STALE_AFTER_MS: u64 = 1_500;

struct Header {
    signature: usize, version: usize, app_entry_size: usize, app_arr_offset: usize, app_arr_size: usize,
    osd_entry_size: usize, osd_arr_offset: usize, osd_arr_size: usize, frame: usize, busy: usize,
}

struct FpsStats {
    fps: Option<f64>,
    avg: Option<f64>,
    low1: Option<f64>,
    low01: Option<f64>,
    p99: Option<f64>,
    frame_time: Option<f64>,
    api: Option<String>,
}

fn foreground_sample(pid: Option<u32>, stats: &FpsStats) -> Value {
    json!({"pid":pid,"fps":stats.fps,"frameTimeMs":stats.frame_time,"api":stats.api,
        "avgFps":stats.avg,"low1Pct":stats.low1,"low01Pct":stats.low01,"p99":stats.p99})
}

impl Default for FpsStats {
    fn default() -> Self {
        Self { fps: None, avg: None, low1: None, low01: None, p99: None, frame_time: None, api: None }
    }
}

/// One RTSS read plus the token that identifies the publisher's sample.
/// Repeated tokens are the same sample; a new token means the application
/// produced new frames.
#[derive(Default)]
struct FpsRead {
    token: String,
    stats: FpsStats,
}

fn frame_stats(times: &mut Vec<f64>) -> FpsStats {
    times.retain(|value| value.is_finite() && *value > 0.0 && *value <= 60_000_000.0);
    if times.is_empty() { return FpsStats::default(); }
    times.sort_by(|left, right| left.total_cmp(right));
    let mean = times.iter().sum::<f64>() / times.len() as f64;
    let avg = 1_000_000.0 / mean;
    if times.len() < 60 { return FpsStats { avg: Some(avg), ..FpsStats::default() }; }
    let p99_index = ((times.len() as f64 * 0.99).ceil() as usize).max(1) - 1;
    let p99_index = p99_index.min(times.len() - 1);
    let p99 = 1_000_000.0 / times[p99_index];
    let tail = &times[p99_index..];
    let low1 = 1_000_000.0 / (tail.iter().sum::<f64>() / tail.len() as f64);
    let low01 = if times.len() >= 300 {
        let index = ((times.len() as f64 * 0.999).ceil() as usize).max(1) - 1;
        let index = index.min(times.len() - 1);
        let tail = &times[index..];
        Some(1_000_000.0 / (tail.iter().sum::<f64>() / tail.len() as f64))
    } else { None };
    FpsStats { fps: None, avg: Some(avg), low1: Some(low1), low01, p99: Some(p99), frame_time: None, api: None }
}

struct Mapping {
    handle: *mut c_void,
    view: *mut u8,
    length: usize,
    version: u32,
    entry_size: usize,
    entry_offset: usize,
    count: usize,
    slot: Option<usize>,
}

unsafe impl Send for Mapping {}

impl Drop for Mapping {
    fn drop(&mut self) {
        if !self.view.is_null() { unsafe { windows_sys::Win32::System::Memory::UnmapViewOfFile(windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS { Value: self.view as *mut c_void }); } }
        if !self.handle.is_null() { unsafe { windows_sys::Win32::Foundation::CloseHandle(self.handle); } }
        self.view = std::ptr::null_mut();
        self.handle = std::ptr::null_mut();
    }
}

impl Mapping {
    fn open() -> Option<Self> {
        use windows_sys::Win32::System::Memory::{MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, VirtualQuery, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS};
        let name: Vec<u16> = MAPPING_NAME.encode_utf16().chain(std::iter::once(0)).collect();
        let handle = unsafe { OpenFileMappingW(FILE_MAP_ALL_ACCESS, 0, name.as_ptr()) };
        if handle.is_null() { return None; }
        let mapped = unsafe { MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, 0) };
        let view = mapped.Value as *mut u8;
        if view.is_null() { unsafe { windows_sys::Win32::Foundation::CloseHandle(handle); } return None; }
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let queried = unsafe { VirtualQuery(view as *const c_void, &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) };
        if queried == 0 { unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view as *mut c_void }); windows_sys::Win32::Foundation::CloseHandle(handle); } return None; }
        let length = info.RegionSize;
        if length < 40 || length > MAX_MAPPING_BYTES { unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view as *mut c_void }); windows_sys::Win32::Foundation::CloseHandle(handle); } return None; }
        let mut mapping = Self { handle, view, length, version: 0, entry_size: 0, entry_offset: 0, count: 0, slot: None };
        let signature = mapping.read_u32(HEADER.signature)?;
        let version = mapping.read_u32(HEADER.version)?;
        let entry_size = mapping.read_u32(HEADER.osd_entry_size)? as usize;
        let entry_offset = mapping.read_u32(HEADER.osd_arr_offset)? as usize;
        let count = mapping.read_u32(HEADER.osd_arr_size)? as usize;
        let end = entry_offset.checked_add(entry_size.checked_mul(count)?)?;
        if signature != SIGNATURE || version < MIN_VERSION || entry_size < ENTRY_MIN || entry_size > 1024 * 1024
            || entry_offset < 40 || count < 2 || count > 256 || end > MAX_MAPPING_BYTES || end > length {
            return None;
        }
        if version >= EXT_VERSION && entry_size < ENTRY_EX + EX_SIZE { return None; }
        mapping.version = version;
        mapping.entry_size = entry_size;
        mapping.entry_offset = entry_offset;
        mapping.count = count;
        Some(mapping)
    }

    fn read_u32(&self, offset: usize) -> Option<u32> {
        if offset + 4 > self.length { return None; }
        Some(unsafe { std::ptr::read_unaligned(self.view.add(offset) as *const u32) })
    }
    fn write_u32(&self, offset: usize, value: u32) -> Option<()> {
        if offset + 4 > self.length { return None; }
        unsafe { std::ptr::write_unaligned(self.view.add(offset) as *mut u32, value); }
        Some(())
    }
    fn read_byte(&self, offset: usize) -> Option<u8> {
        if offset >= self.length { return None; }
        Some(unsafe { *self.view.add(offset) })
    }
    fn write_bytes(&self, offset: usize, bytes: &[u8]) -> Option<()> {
        if offset.checked_add(bytes.len())? > self.length { return None; }
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.view.add(offset), bytes.len()); }
        Some(())
    }
    fn zero(&self, offset: usize, size: usize) -> Option<()> {
        if offset.checked_add(size)? > self.length { return None; }
        unsafe { std::ptr::write_bytes(self.view.add(offset), 0, size); }
        Some(())
    }
    fn read_text(&self, offset: usize, size: usize) -> String {
        let mut bytes = Vec::new();
        for index in 0..size {
            match self.read_byte(offset + index) { Some(0) | None => break, Some(byte) => bytes.push(byte) }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }
    fn busy(&self) -> Option<&AtomicU32> {
        if self.version < BUSY_VERSION { return None; }
        if HEADER.busy + 4 > self.length { return None; }
        Some(unsafe { &*(self.view.add(HEADER.busy) as *const AtomicU32) })
    }
    fn acquire_busy(&self) -> bool {
        let Some(busy) = self.busy() else { return true; };
        for _ in 0..8 {
            let current = busy.load(Ordering::SeqCst);
            if current & 1 != 0 { return false; }
            if busy.compare_exchange(current, current | 1, Ordering::SeqCst, Ordering::SeqCst).is_ok() { return true; }
        }
        false
    }
    fn release_busy(&self) {
        if let Some(busy) = self.busy() {
            for _ in 0..8 {
                let current = busy.load(Ordering::SeqCst);
                if current & 1 == 0 { return; }
                if busy.compare_exchange(current, current & !1, Ordering::SeqCst, Ordering::SeqCst).is_ok() { return; }
            }
        }
    }
    fn claim_slot(&mut self) -> Option<()> {
        for pass in 0..2 {
            for index in 1..self.count {
                let base = self.entry_offset + index * self.entry_size;
                if base + ENTRY_MIN > self.length { continue; }
                let owner = self.read_text(base + ENTRY_OWNER, 256);
                if if pass == 0 { owner != "ArcPower" } else { !owner.is_empty() } { continue; }
                let lock = self.acquire_busy();
                if self.version >= BUSY_VERSION && !lock { continue; }
                let current = self.read_text(base + ENTRY_OWNER, 256);
                let claimable = if pass == 0 { current == "ArcPower" } else { current.is_empty() };
                if claimable {
                    if pass == 1 { self.write_bytes(base + ENTRY_OWNER, OWNER); self.zero(base + ENTRY_OWNER + OWNER.len(), 256usize.saturating_sub(OWNER.len())); }
                    if self.version >= BUSY_VERSION { self.release_busy(); }
                    self.slot = Some(index);
                    return Some(());
                }
                if self.version >= BUSY_VERSION { self.release_busy(); }
            }
        }
        None
    }
    fn text_span(&self) -> (usize, usize) {
        if self.version >= EXT_VERSION { (ENTRY_EX, EX_SIZE) } else { (ENTRY_TEXT, 256) }
    }
    fn write_text(&mut self, text: &str) -> Option<()> {
        let slot = self.slot?;
        let base = self.entry_offset + slot * self.entry_size;
        let (offset, size) = self.text_span();
        let ansi = ansi_bytes(text);
        let lock = self.version >= BUSY_VERSION;
        if lock && !self.acquire_busy() { return None; }
        if self.read_u32(HEADER.signature) != Some(SIGNATURE)
            || self.read_u32(HEADER.version) != Some(self.version)
            || self.read_text(base + ENTRY_OWNER, 256) != "ArcPower" {
            if lock { self.release_busy(); }
            self.slot = None;
            return None;
        }
        self.zero(base + offset, size)?;
        let count = ansi.len().min(size.saturating_sub(1));
        self.write_bytes(base + offset, &ansi[..count])?;
        let frame = self.read_u32(HEADER.frame)?;
        self.write_u32(HEADER.frame, frame.wrapping_add(1))?;
        if lock { self.release_busy(); }
        Some(())
    }

    fn graph_supported(&self) -> bool {
        self.version >= BUFFER_VERSION && self.entry_size >= ENTRY_BUFFER + BUFFER_SIZE
    }

    fn write_graph(&mut self, graph: &[u8]) -> Option<()> {
        let slot = self.slot?;
        if !self.graph_supported() { return None; }
        let base = self.entry_offset + slot * self.entry_size;
        let lock = self.version >= BUSY_VERSION;
        if lock && !self.acquire_busy() { return None; }
        if self.read_u32(HEADER.signature) != Some(SIGNATURE)
            || self.read_u32(HEADER.version) != Some(self.version)
            || self.read_text(base + ENTRY_OWNER, 256) != "ArcPower" {
            if lock { self.release_busy(); }
            self.slot = None;
            return None;
        }
        self.zero(base + ENTRY_BUFFER, BUFFER_SIZE)?;
        self.write_bytes(base + ENTRY_BUFFER, graph)?;
        if lock { self.release_busy(); }
        Some(())
    }
    fn clear(&mut self) -> bool {
        let Some(slot) = self.slot else { return true; };
        let base = self.entry_offset + slot * self.entry_size;
        if self.read_u32(HEADER.signature) != Some(SIGNATURE)
            || self.read_u32(HEADER.version) != Some(self.version) {
            self.slot = None;
            return true;
        }
        let lock = self.version >= BUSY_VERSION;
        if lock && !self.acquire_busy() { return false; }
        // An RTSS restart or another owner replacing this slot invalidates our
        // claim. Never clear a slot whose current ownership we cannot prove.
        if self.read_u32(HEADER.signature) != Some(SIGNATURE)
            || self.read_u32(HEADER.version) != Some(self.version)
            || self.read_text(base + ENTRY_OWNER, 256) != "ArcPower" {
            if lock { self.release_busy(); }
            self.slot = None;
            return true;
        }
        let (offset, size) = self.text_span();
        let _ = self.zero(base + offset, size);
        let _ = self.zero(base + ENTRY_OWNER, 256);
        if let Some(frame) = self.read_u32(HEADER.frame) {
            let _ = self.write_u32(HEADER.frame, frame.wrapping_add(1));
        }
        if lock { self.release_busy(); }
        self.slot = None;
        true
    }

    fn foreground_pid(&self) -> Option<u32> {
        #[cfg(test)]
        if self.handle.is_null() { return None; }
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_null() { return None; }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid); }
        (pid != 0).then_some(pid)
    }

    fn foreground_read(&self) -> (Option<u32>, FpsRead) {
        let Some(pid) = self.foreground_pid() else { return (None, FpsRead::default()); };
        (Some(pid), self.foreground_fps_for_pid(pid))
    }

    fn foreground_fps_for_pid(&self, pid: u32) -> FpsRead {
        let app_entry_size = self.read_u32(HEADER.app_entry_size).unwrap_or(0) as usize;
        let app_offset = self.read_u32(HEADER.app_arr_offset).unwrap_or(0) as usize;
        let app_count = self.read_u32(HEADER.app_arr_size).unwrap_or(0) as usize;
        if app_entry_size < 284 || app_entry_size > 64 * 1024 || app_offset < 40 || app_count == 0 || app_count > 256 { return FpsRead::default(); }
        for index in 0..app_count {
            let base = app_offset + index * app_entry_size;
            if base + 284 > self.length { continue; }
            if self.read_u32(base + APP_PROCESS_ID) != Some(pid) { continue; }
            let time0 = self.read_u32(base + APP_TIME0).unwrap_or(0);
            let time1 = self.read_u32(base + APP_TIME1).unwrap_or(0);
            let frames_raw = self.read_u32(base + APP_FRAMES).unwrap_or(0);
            let frame_us_raw = self.read_u32(base + APP_FRAME_TIME_US).unwrap_or(0);
            let frames = f64::from(frames_raw);
            let frame_us = f64::from(frame_us_raw);
            let token = format!("{time0}:{time1}:{frames_raw}:{frame_us_raw}");
            let elapsed = time1.wrapping_sub(time0);
            let interval = if time0 != 0 && time1 != 0 && (1..=60_000).contains(&elapsed) && frames > 0.0 {
                (frames * 1000.0) / f64::from(elapsed)
            } else { 0.0 };
            let instant = if frame_us > 0.0 { 1_000_000.0 / frame_us } else { 0.0 };
            let fps = if interval > 0.0 { interval } else { instant };
            let fps = (fps > 0.0 && fps <= 100_000.0).then_some(fps);
            let frame_time = if frame_us > 0.0 { Some(frame_us / 1000.0) } else { fps.map(|fps| 1000.0 / fps) };
            let mut times = Vec::new();
            if self.version >= FRAME_TIME_VERSION && app_entry_size >= APP_FRAME_TIME_BUFFER + APP_FRAME_TIME_CAPACITY * 4 {
                let count = (self.read_u32(base + APP_FRAME_TIME_COUNT).unwrap_or(0) as usize).min(APP_FRAME_TIME_CAPACITY);
                for point in 0..count {
                    if let Some(value) = self.read_u32(base + APP_FRAME_TIME_BUFFER + point * 4) {
                        if value > 0 && value <= 60_000_000 { times.push(f64::from(value)); }
                    }
                }
            }
            let mut stats = frame_stats(&mut times);
            if stats.avg.is_none() && app_entry_size >= APP_AVG_FPS + 4 {
                stats.avg = self.read_u32(base + APP_AVG_FPS).filter(|value| *value > 0).map(f64::from);
            }
            stats.fps = fps;
            stats.frame_time = frame_time;
            stats.api = self.api_name(base);
            return FpsRead { token, stats };
        }
        FpsRead::default()
    }

    fn api_name(&self, base: usize) -> Option<String> {
        if self.version < API_FLAGS_VERSION { return None; }
        let flags = self.read_u32(base + APP_FLAGS)?;
        api_label(flags).map(str::to_owned)
    }
}

fn api_label(flags: u32) -> Option<&'static str> {
    match flags & 0xFFFF {
        0x0001 => Some("OGL"),
        0x0002 | 0x0003 => Some("OTHER"),
        0x0004 | 0x0005 => Some("DX9"),
        0x0006 => Some("DX10"),
        0x0007 => Some("DX11"),
        0x0008 | 0x0009 => Some("DX12"),
        0x000A => Some("VULKAN"),
        _ => None,
    }
}

fn ansi_bytes(text: &str) -> Vec<u8> {
    use windows_sys::Win32::Globalization::WideCharToMultiByte;
    let wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() { return Vec::new(); }
    let required = unsafe { WideCharToMultiByte(0, 0, wide.as_ptr(), wide.len() as i32, std::ptr::null_mut(), 0, std::ptr::null(), std::ptr::null_mut()) };
    if required <= 0 { return text.chars().filter(|c| c.is_ascii()).map(|c| c as u8).collect(); }
    let mut buffer = vec![0u8; required as usize];
    let written = unsafe { WideCharToMultiByte(0, 0, wide.as_ptr(), wide.len() as i32, buffer.as_mut_ptr(), buffer.len() as i32, std::ptr::null(), std::ptr::null_mut()) };
    if written <= 0 { return Vec::new(); }
    buffer.truncate(written as usize);
    buffer
}

#[derive(Clone)]
struct Settings {
    enabled: bool,
    renderer: String,
    position: String,
    scale: f64,
    label_color: String,
    value_color: String,
    temperature_unit: String,
    stats: HashSet<String>,
    monitored_keys: Option<HashSet<String>>,
    hotkey_registered: bool,
    #[allow(dead_code)]
    chip_names: bool,
    /// The selected layout's v2 rows. Empty keeps the canonical stack.
    rows: Vec<Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false, renderer: "rtss".into(), position: "top-left".into(), scale: 1.0,
            label_color: "#FFFFFF".into(), value_color: "#FFFFFF".into(), temperature_unit: "C".into(),
            stats: DEFAULT_STATS.iter().map(|value| (*value).to_owned()).collect(), monitored_keys: None, hotkey_registered: true,
            chip_names: false, rows: Vec::new(),
        }
    }
}

fn settings_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from).map(|root| root.join("ArcPower").join("settings.json"))
}

fn load_settings() -> Settings {
    let Some(path) = settings_path() else { return Settings::default(); };
    let Ok(text) = std::fs::read_to_string(path) else { return Settings::default(); };
    let Ok(value) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) else { return Settings::default(); };
    settings_from_value(&value)
}

/// Whether a persisted renderer id selects the Arc Power Overlay, including
/// the legacy `capframex` spelling from before the rename.
fn is_arc_power_overlay(renderer: &str) -> bool {
    matches!(renderer, "arcpower" | "capframex")
}

fn settings_from_value(value: &Value) -> Settings {
    let color = |key: &str, fallback: &str| value.get(key).and_then(Value::as_str)
        .filter(|value| value.len() == 7 && value.starts_with('#') && value[1..].bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(|value| value.to_ascii_uppercase()).unwrap_or_else(|| fallback.to_owned());
    let stats = match value.get("overlayStats").and_then(Value::as_array) {
        Some(items) => items.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        None => DEFAULT_STATS.iter().map(|value| (*value).to_owned()).collect(),
    };
    let hotkey = value.get("overlayHotkeyLetter").and_then(Value::as_str).unwrap_or("O");
    Settings {
        enabled: value.get("overlayEnabled").and_then(Value::as_bool) == Some(true),
        renderer: {
            let renderer = value.get("overlayRenderer").and_then(Value::as_str).unwrap_or("rtss");
            // Normalize the legacy persisted id before settings are rewritten,
            // so the RTSS lane stays hidden across the upgrade.
            if is_arc_power_overlay(renderer) { "arcpower".to_owned() } else { renderer.to_owned() }
        },
        position: value.get("overlayPosition").and_then(Value::as_str).unwrap_or("top-left").to_owned(),
        scale: value.get("overlayScale").and_then(Value::as_f64).unwrap_or(1.0),
        label_color: color("overlayLabelColor", &color("overlayColor", "#FFFFFF")),
        value_color: color("overlayValueColor", &color("overlayColor", "#FFFFFF")),
        temperature_unit: value.get("overlayTemperatureUnit").and_then(Value::as_str).unwrap_or("C").to_owned(),
        stats,
        monitored_keys: value.get("overlayDeviceKeys").and_then(Value::as_array)
            .map(|keys| keys.iter().filter_map(Value::as_str).map(str::to_owned).collect::<HashSet<_>>()),
        hotkey_registered: !hotkey.eq_ignore_ascii_case("none") && !hotkey.trim().is_empty(),
        chip_names: value.get("overlayChipNames").and_then(Value::as_bool) == Some(true),
        rows: value.get("rows").and_then(Value::as_array).cloned().unwrap_or_default(),
    }
}

fn safe_text(value: &str) -> String {
    value.chars().filter(|character| {
        let code = *character as u32;
        (0x20..=0x7E).contains(&code) || *character == '°' || matches!(*character, '\n' | '\r' | '\t')
    }).collect()
}
fn escape(value: &str) -> String {
    safe_text(value).replace('\\', "\\\\").replace('<', "\\<").replace('>', "\\>")
}
fn color(value: &str, fallback: &str) -> String {
    let value = value.trim_start_matches('#');
    if value.len() == 6 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) { value.to_ascii_uppercase() }
    else { fallback.trim_start_matches('#').to_ascii_uppercase() }
}
fn number(value: Option<f64>, digits: usize, fallback: &str) -> String {
    match value.filter(|value| value.is_finite()) {
        Some(value) => { let factor = 10f64.powi(digits as i32); format!("{}", (value * factor).round() / factor) }
        None => fallback.into(),
    }
}
fn temperature(value: Option<f64>, unit: &str) -> String {
    let displayed = value.map(|value| if unit == "F" { value * 9.0 / 5.0 + 32.0 } else { value });
    format!("{}°{}", number(displayed, 0, "-"), if unit == "F" { "F" } else { "C" })
}
fn short_gpu(name: &str) -> String {
    let normalized = safe_text(name).replace("(R)", " ").replace("(r)", " ").replace("(TM)", " ").replace("(tm)", " ");
    let tokens: Vec<&str> = normalized.split_whitespace().collect();
    // Intel Arc model: "Arc ... B580" -> "B580" (matches the software HUD's
    // chip label so a factory memory description never leaks into the label).
    if let Some(index) = tokens.iter().position(|token| token.eq_ignore_ascii_case("arc")) {
        if let Some(model) = tokens[index + 1..].iter().find(|token| is_arc_model_token(token)) {
            return model.to_ascii_uppercase();
        }
    }
    let mut parts: Vec<&str> = tokens.into_iter().filter(|token| {
        let lower = token.to_ascii_lowercase();
        !is_gpu_memory_token(&lower) && !matches!(lower.as_str(),
            "nvidia" | "geforce" | "intel" | "arc" | "amd" | "ati" | "radeon" | "graphics" | "gpu"
            | "laptop" | "mobile" | "display" | "adapter" | "controller" | "video" | "corporation" | "inc" | "r" | "tm")
    }).collect();
    if parts.is_empty() { parts.push("GPU"); }
    parts.join(" ")
}

/// A model token like "A770" / "B580" (an A/B prefix plus 3-4 digits).
fn is_arc_model_token(token: &str) -> bool {
    let bytes = token.as_bytes();
    (bytes.len() == 4 || bytes.len() == 5)
        && matches!(bytes[0], b'A' | b'B' | b'a' | b'b')
        && bytes[1..].iter().all(|byte| byte.is_ascii_digit())
}

/// A memory-size token like "12GB"/"8MB" or a "GDDR6"/"GDDR6X" token.
fn is_gpu_memory_token(token: &str) -> bool {
    for suffix in ["gib", "gb", "mib", "mb"] {
        if let Some(prefix) = token.strip_suffix(suffix) {
            return !prefix.is_empty() && prefix.bytes().all(|byte| byte.is_ascii_digit());
        }
    }
    token.strip_prefix("gddr").is_some_and(|rest| {
        !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit() || byte == b'x')
    })
}

/// Vendor/legal/prefix CPU tokens the chip-name cut-down drops.
const CPU_DROP_TOKENS: &[&str] = &["intel", "amd", "core", "r", "tm", "cpu"];
/// Core-count / "processor" tokens dropped from the END only.
const CPU_TAIL_DROP_TOKENS: &[&str] = &["eight", "quad", "dual", "six", "twelve", "core", "processor"];

/// Split a raw device name into alphanumeric tokens.
fn tokens_of(name: &str) -> Vec<&str> {
    name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|token| !token.is_empty()).collect()
}

/// A clock token like "3.00GHz" / "4300MHz" / "3600KHz".
fn is_clock_token(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    let Some(unit) = lower.strip_suffix("ghz").or_else(|| lower.strip_suffix("mhz")).or_else(|| lower.strip_suffix("khz")) else {
        return false;
    };
    if unit.is_empty() { return false; }
    let mut dot = false;
    for c in unit.chars() {
        if c == '.' { if dot { return false; } dot = true; }
        else if !c.is_ascii_digit() { return false; }
    }
    true
}

/// The CPU chip-name cut-down (port of the software HUD's `chipLabelCpu`):
/// "Intel(R) Core(TM) i7-5960X CPU @ 3.00GHz" -> "i7 5960X",
/// "AMD Ryzen 5 3600" -> "R5 3600",
/// "AMD Ryzen Threadripper 1920X" -> "TR 1920X",
/// "Intel(R) Xeon(R) CPU E5-1860V2 @ 3.40GHz" -> "Xeon 1860V2".
fn chip_label_cpu(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() { return None; }
    if let Some(label) = chip_label_ryzen(name) { return Some(label); }
    if let Some(label) = chip_label_threadripper(name) { return Some(label); }
    let cut = chip_label_xeon_e5(name).unwrap_or_else(|| name.to_owned());
    let without_clocks = cut.split_whitespace().filter(|token| !is_clock_token(token))
        .collect::<Vec<_>>().join(" ");
    let mut kept: Vec<String> = Vec::new();
    for token in tokens_of(&without_clocks) {
        let lower = token.to_ascii_lowercase();
        if CPU_DROP_TOKENS.contains(&lower.as_str()) { continue; }
        kept.push(token.to_owned());
    }
    while kept.last().is_some_and(|token| CPU_TAIL_DROP_TOKENS.contains(&token.to_ascii_lowercase().as_str())) {
        kept.pop();
    }
    if kept.is_empty() { None } else { Some(kept.join(" ")) }
}

fn chip_label_ryzen(name: &str) -> Option<String> {
    let tokens: Vec<&str> = name.split_whitespace().collect();
    for (index, token) in tokens.iter().enumerate() {
        if !token.eq_ignore_ascii_case("ryzen") { continue; }
        let (Some(tier), Some(model)) = (tokens.get(index + 1), tokens.get(index + 2)) else { return None; };
        if matches!(*tier, "3" | "5" | "7" | "9") {
            let model = model.trim_matches(|c: char| !c.is_ascii_alphanumeric());
            if !model.is_empty() { return Some(format!("R{tier} {model}")); }
        }
        return None;
    }
    None
}

fn chip_label_threadripper(name: &str) -> Option<String> {
    let tokens: Vec<&str> = name.split_whitespace().collect();
    for (index, token) in tokens.iter().enumerate() {
        if !token.eq_ignore_ascii_case("ryzen")
            || !tokens.get(index + 1).is_some_and(|next| next.eq_ignore_ascii_case("threadripper")) { continue; }
        let model = tokens_of(&tokens[index + 2..].join(" ")).join(" ");
        return Some(if model.is_empty() { "TR".to_owned() } else { format!("TR {model}") });
    }
    None
}

fn chip_label_xeon_e5(name: &str) -> Option<String> {
    // Match "Xeon" as a word: the registry name is "Intel(R) Xeon(R) CPU ...",
    // so an exact whitespace token compare would miss it.
    if !tokens_of(name).iter().any(|token| token.eq_ignore_ascii_case("xeon")) { return None; }
    let mut replaced = false;
    let mut out: Vec<String> = Vec::new();
    for token in name.split_whitespace() {
        if token.to_ascii_lowercase().strip_prefix("e5-").is_some() {
            let model = token[3..].trim_matches(|c: char| !c.is_ascii_alphanumeric());
            if !model.is_empty() {
                out.push(model.to_owned());
                replaced = true;
                continue;
            }
        }
        out.push(token.to_owned());
    }
    replaced.then(|| out.join(" "))
}
fn position_tag(position: &str) -> &'static str {
    match position { "top-right" => "<P2>", "bottom-left" => "<P6>", "bottom-right" => "<P8>", _ => "<P0>" }
}

fn graph_bytes(values: &[f64]) -> Vec<u8> {
    let samples: Vec<f32> = values.iter().rev().take(512).rev().filter(|value| value.is_finite()).map(|value| *value as f32).collect();
    let length = 36 + samples.len() * 4;
    let mut bytes = vec![0u8; length];
    bytes[0..4].copy_from_slice(&GRAPH_SIGNATURE.to_le_bytes());
    bytes[4..8].copy_from_slice(&(length as u32).to_le_bytes());
    bytes[8..12].copy_from_slice(&(-32i32).to_le_bytes());
    bytes[12..16].copy_from_slice(&(-5i32).to_le_bytes());
    bytes[16..20].copy_from_slice(&1i32.to_le_bytes());
    bytes[20..24].copy_from_slice(&0u32.to_le_bytes());
    bytes[24..28].copy_from_slice(&0f32.to_le_bytes());
    bytes[28..32].copy_from_slice(&50f32.to_le_bytes());
    bytes[32..36].copy_from_slice(&(samples.len() as u32).to_le_bytes());
    for (index, value) in samples.iter().enumerate() {
        bytes[36 + index * 4..40 + index * 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

struct Publisher {
    mapping: Option<Mapping>,
    settings: Settings,
    last_mtime: Option<SystemTime>,
    visible: bool,
    pending_clear: bool,
    pending_publish: bool,
    stopped: bool,
    latest: BTreeMap<String, Value>,
    frame_history: Vec<f64>,
    cpu_name: Option<String>,
    fps_seen: Option<(u32, String, Instant)>,
}

impl Publisher {
    fn new() -> Self {
        Self {
            mapping: None, settings: load_settings(), last_mtime: None, visible: false, pending_clear: false, pending_publish: false, stopped: false,
            latest: BTreeMap::new(), frame_history: Vec::new(),
            cpu_name: super::native_sysinfo::cpu_name(), fps_seen: None,
        }
    }
    fn refresh(&mut self) {
        let mtime = settings_path().and_then(|path| std::fs::metadata(path).ok()).and_then(|metadata| metadata.modified().ok());
        if mtime == self.last_mtime { return; }
        self.last_mtime = mtime;
        // Settings.json owns colours/scale/stats; the active layout rows arrive
        // through apply_settings(). Preserve the last applied rows so a normal
        // settings write cannot silently flatten the RTSS line order.
        let mut next = load_settings();
        next.rows = self.settings.rows.clone();
        self.update_settings(next);
    }
    fn update_settings(&mut self, settings: Settings) {
        self.settings = settings;
        if !self.settings.enabled || self.settings.renderer == "arcpower" {
            self.visible = false;
            self.request_clear();
        }
    }
    fn request_clear(&mut self) {
        self.pending_publish = false;
        self.pending_clear = self.mapping.as_ref().is_some_and(|mapping| mapping.slot.is_some());
        self.retry_clear();
    }
    fn retry_clear(&mut self) {
        if !self.pending_clear { return; }
        if self.mapping.as_mut().map_or(true, |mapping| mapping.clear()) {
            self.pending_clear = false;
            if self.visible && !self.stopped && self.settings.enabled && self.settings.renderer != "arcpower" {
                // Reuse the validated mapping; a failed claim/write is retried
                // independently of telemetry by the same worker.
                self.pending_publish = true;
            } else {
                self.mapping = None;
            }
        }
    }
    fn retry_work(&mut self) {
        self.retry_clear();
        if self.pending_publish { self.publish(None); }
    }
    fn ensure_mapping(&mut self) -> bool {
        if self.mapping.as_ref().is_some_and(|mapping| mapping.view.is_null()
            || mapping.read_u32(HEADER.signature) != Some(SIGNATURE)
            || mapping.read_u32(HEADER.version) != Some(mapping.version)) { self.mapping = None; }
        if self.mapping.is_none() { self.mapping = Mapping::open(); }
        self.mapping.is_some()
    }
    /// Blank the FPS fields once the same publisher token has been unchanged
    /// past the stale bound. The window restarts on a foreground pid change or
    /// a new token, so a revived row is live immediately.
    fn fresh_fps(&mut self, pid: u32, read: &FpsRead, now: Instant) -> FpsStats {
        let changed = self.fps_seen.as_ref().map_or(true, |(seen_pid, seen_token, _)| {
            *seen_pid != pid || *seen_token != read.token
        });
        let changed_at = if changed {
            self.fps_seen = Some((pid, read.token.clone(), now));
            now
        } else {
            self.fps_seen.as_ref().expect("fps window is set").2
        };
        if now.duration_since(changed_at) > Duration::from_millis(RTSS_STALE_AFTER_MS) {
            return FpsStats { api: read.stats.api.clone(), ..FpsStats::default() };
        }
        FpsStats {
            fps: read.stats.fps,
            avg: read.stats.avg,
            low1: read.stats.low1,
            low01: read.stats.low01,
            p99: read.stats.p99,
            frame_time: read.stats.frame_time,
            api: read.stats.api.clone(),
        }
    }
    fn publish(&mut self, sample: Option<Value>) {
        if self.stopped { return; }
        self.refresh();
        self.retry_clear();
        if let Some(sample) = sample {
            let key = sample.get("deviceKey").and_then(Value::as_str).map(str::to_owned)
                .or_else(|| sample.get("deviceKeys").and_then(Value::as_array).and_then(|keys| keys.iter().find_map(Value::as_str)).map(str::to_owned))
                .or_else(|| sample.get("deviceId").and_then(Value::as_u64).map(|id| format!("id:{id}")))
                .unwrap_or_else(|| "default".into());
            // Hot-plugged devices must not accumulate telemetry indefinitely.
            if !self.latest.contains_key(&key) && self.latest.len() >= 32 {
                if let Some(oldest_key) = self.latest.keys().next().cloned() { self.latest.remove(&oldest_key); }
            }
            self.latest.insert(key, sample);
        }
        if self.pending_clear || !self.settings.enabled || self.settings.renderer == "arcpower" || !self.visible { return; }
        if !self.ensure_mapping() { return; }
        if let Some(mapping) = self.mapping.as_mut() {
            if mapping.slot.is_none() && mapping.claim_slot().is_none() { return; }
        }
        let (pid, read) = self.mapping.as_ref().map(Mapping::foreground_read).unwrap_or_default();
        let stats = match pid {
            Some(pid) => self.fresh_fps(pid, &read, Instant::now()),
            None => FpsStats::default(),
        };
        if let Some(frame_time) = stats.frame_time.filter(|value| *value > 0.0) {
            self.frame_history.push(frame_time);
            if self.frame_history.len() > 512 { self.frame_history.drain(0..self.frame_history.len() - 512); }
        }
        let graph_supported = self.mapping.as_ref().is_some_and(|mapping| mapping.graph_supported());
        let text = build_text(&self.settings, &self.latest, &stats, graph_supported, self.cpu_name.as_deref());
        if let Some(mapping) = self.mapping.as_mut() {
            if mapping.write_text(&text).is_none() {
                // Busy is transient: retaining the slot lets a later publish
                // or hide retry without orphaning its visible contents.
                return;
            }
            self.pending_publish = false;
            if self.settings.stats.contains("frametime") && mapping.graph_supported() {
                let graph = graph_bytes(&self.frame_history);
                let _ = mapping.write_graph(&graph);
            }
        }
    }
    fn foreground_metrics(&mut self) -> Value {
        self.refresh();
        if !self.ensure_mapping() {
            return foreground_sample(None, &FpsStats::default());
        }
        let (pid, read) = match self.mapping.as_ref() {
            Some(mapping) => mapping.foreground_read(),
            None => (None, FpsRead::default()),
        };
        let stats = match pid {
            Some(pid) => self.fresh_fps(pid, &read, Instant::now()),
            None => FpsStats::default(),
        };
        foreground_sample(pid, &stats)
    }

    fn toggle(&mut self) -> Value {
        if self.stopped { return self.state(); }
        self.refresh();
        if let Some(visible) = toggled_visibility(self.visible, &self.settings) {
            self.visible = visible;
            if self.visible { self.publish(None); } else { self.request_clear(); }
        }
        self.state()
    }
    fn state(&self) -> Value {
        json!({
            "provider": "rtss",
            "available": self.mapping.is_some(),
            "exists": self.mapping.is_some(),
            "visible": self.visible && self.settings.enabled,
            "bounds": Value::Null,
            "position": self.settings.position,
            "scale": self.settings.scale,
            "enabled": self.settings.enabled && self.settings.renderer != "arcpower",
            "hotkeyRegistered": self.settings.hotkey_registered,
        })
    }
    fn clear(&mut self) {
        self.stopped = true;
        self.visible = false;
        self.request_clear();
        if self.pending_clear { eprintln!("[rtss-osd] shutdown left a busy OSD slot pending; cleanup is not guaranteed before exit"); }
    }
}

const ROW_CATEGORIES: [&str; 7] = ["fps", "frametime", "cpu", "ram", "gpu", "vram", "api"];

fn stat_category(stat: &str) -> Option<&'static str> {
    match stat {
        "fps" | "fps-avg" | "fps-01pct-low" | "fps-1pct-low" | "fps-99pct" => Some("fps"),
        "frametime" => Some("frametime"),
        "cpu-util" | "cpu-clock" | "cpu-temp" | "cpu-power" => Some("cpu"),
        "memory-util" => Some("ram"),
        "gpu-util" | "gpu-clock" | "gpu-voltage" | "gpu-temp" | "gpu-power" | "gpu-fan" => Some("gpu"),
        "gpu-mem-clock" | "gpu-vram" | "gpu-vram-temp" => Some("vram"),
        "api" => Some("api"),
        _ => None,
    }
}

/// The emitted line-group order for a v2 row plan. A category belongs to the
/// first row that names one of its stats; unclaimed categories keep their
/// canonical slot after the plan.
fn ordered_row_categories(rows: &[Value]) -> Vec<&'static str> {
    if rows.is_empty() { return ROW_CATEGORIES.to_vec(); }
    let mut claimed = HashSet::new();
    let mut ordered = Vec::new();
    for row in rows.iter().take(12) {
        let Some(stats) = row.get("stats").and_then(Value::as_array) else { continue };
        for stat in stats {
            if let Some(category) = stat.as_str().and_then(stat_category) {
                if claimed.insert(category) { ordered.push(category); }
            }
        }
    }
    for category in ROW_CATEGORIES { if !claimed.contains(category) { ordered.push(category); } }
    ordered
}

fn push_group(groups: &mut BTreeMap<&'static str, Vec<String>>, category: &'static str, line: String) {
    if !line.is_empty() { groups.entry(category).or_default().push(line); }
}

fn build_text(settings: &Settings, latest: &BTreeMap<String, Value>, stats: &FpsStats, graph_supported: bool, cpu_name: Option<&str>) -> String {
    // The layout rows are the truth for the stock plan; union their stats so
    // a stale flat overlayStats default cannot hide a row's fields.
    let enabled = |id: &str| settings.stats.contains(id) || settings.rows.iter().any(|row| {
        row.get("stats").and_then(Value::as_array).is_some_and(|stats| stats.iter().any(|stat| stat.as_str() == Some(id)))
    });
    let label = color(&settings.label_color, "FFFFFF");
    let value = color(&settings.value_color, "FFFFFF");
    let row = |name: &str, fields: Vec<String>| {
        if fields.is_empty() { return String::new(); }
        format!("<C0={label}><C0>{}<C1={value}><C1> {}<C>", escape(name), fields.into_iter().map(|field| escape(&field)).collect::<Vec<_>>().join(" "))
    };
    let mut groups: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();

    let mut fps_fields = Vec::new();
    if enabled("fps") { fps_fields.push(number(stats.fps, 0, "-")); }
    if enabled("fps-avg") { fps_fields.push(format!("AVG {}", number(stats.avg, 0, "-"))); }
    if enabled("fps-1pct-low") { fps_fields.push(format!("1% {}", number(stats.low1, 0, "-"))); }
    if enabled("fps-01pct-low") { fps_fields.push(format!("0.1% {}", number(stats.low01, 0, "-"))); }
    if enabled("fps-99pct") { fps_fields.push(format!("99% {}", number(stats.p99, 0, "-"))); }
    push_group(&mut groups, "fps", row("FPS", fps_fields));

    let mut cpu_fields = Vec::new();
    if enabled("cpu-util") { cpu_fields.push(format!("{}%", number(latest.values().find_map(|sample| sample.get("cpuUtilPct").and_then(Value::as_f64)), 0, "-"))); }
    if enabled("cpu-clock") {
        let clock = latest.values().find_map(|sample| sample.get("cpuFreqMhz").and_then(Value::as_f64).map(|value| (sample, value)));
        let marker = match clock {
            Some((sample, value)) if value > 0.0 && matches!(sample.get("cpuFreqSource").and_then(Value::as_str), Some("pdh-estimate" | "power-information" | "registry-base")) => "~",
            _ => "",
        };
        cpu_fields.push(format!("{}{}GHz", marker, number(clock.map(|(_, value)| value / 1000.0), 1, "-")));
    }
    if enabled("cpu-temp") { cpu_fields.push(temperature(latest.values().find_map(|sample| sample.get("cpuTempC").and_then(Value::as_f64)), &settings.temperature_unit)); }
    if enabled("cpu-power") { cpu_fields.push(format!("{}W", number(latest.values().find_map(|sample| sample.get("cpuPowerW").and_then(Value::as_f64)), 1, "-"))); }
    // Row labels own naming now: the CPU heading is the compact model name
    // when a name is known, and the stock "CPU" otherwise.
    let cpu_label = cpu_name.and_then(chip_label_cpu).unwrap_or_else(|| "CPU".into());
    push_group(&mut groups, "cpu", row(&cpu_label, cpu_fields));

    if enabled("memory-util") {
        let bytes = latest.values().find_map(|sample| sample.get("memoryUsedBytes").and_then(Value::as_f64));
        push_group(&mut groups, "ram", row("RAM", vec![number(bytes.map(|value| value / 1_000_000_000.0), 1, "-") + "GB"]));
    }
    let visible: Vec<(&String, &Value)> = latest.iter()
        .filter(|(key, _)| !settings.monitored_keys.as_ref()
            .is_some_and(|keys| !keys.is_empty() && !keys.contains(*key) && !key.starts_with("id:")))
        .collect();
    let multi = visible.len() > 1;
    let mut seen_labels: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (index, (_key, sample)) in visible.into_iter().enumerate() {
        let ordinal = index + 1;
        let compact = sample.get("deviceName").and_then(Value::as_str).map(short_gpu)
            .unwrap_or_else(|| if multi { format!("GPU{ordinal}") } else { "GPU".into() });
        let occurrence = *seen_labels.get(&compact).unwrap_or(&0);
        seen_labels.insert(compact.clone(), occurrence + 1);
        let gpu_label = if occurrence == 0 || compact.to_ascii_lowercase().starts_with("gpu") {
            compact
        } else if occurrence == 1 {
            format!("{compact} Secondary")
        } else {
            format!("{compact} {ordinal}")
        };
        let mut fields = Vec::new();
        if enabled("gpu-util") { fields.push(format!("{}%", number(sample.get("gpuUtilPct").and_then(Value::as_f64), 0, "-"))); }
        if enabled("gpu-clock") { fields.push(format!("{}MHz", number(sample.get("gpuClockMhz").and_then(Value::as_f64), 0, "-"))); }
        if enabled("gpu-temp") { fields.push(temperature(sample.get("tempC").and_then(Value::as_f64), &settings.temperature_unit)); }
        if enabled("gpu-voltage") { fields.push(format!("{}V", number(sample["gpuVoltageV"].as_f64(), 3, "-"))); }
        if enabled("gpu-power") { fields.push(format!("{}W", number(sample.get("powerW").and_then(Value::as_f64), 0, "-"))); }
        if enabled("gpu-fan") {
            let rpm = sample.get("fanRpm").and_then(|value| value.as_f64().or_else(|| value.as_array().and_then(|items| items.first()).and_then(Value::as_f64)));
            fields.push(format!("{}RPM", number(rpm, 0, "-")));
        }
        push_group(&mut groups, "gpu", row(&gpu_label, fields));
        let mut fields = Vec::new();
        if enabled("gpu-mem-clock") { fields.push(format!("{}MHz", number(sample["memClockMhz"].as_f64(), 0, "-"))); }
        if enabled("gpu-vram") {
            let used = sample.get("gpuMemUsedBytes").or_else(|| sample.get("vramUsedBytes")).and_then(Value::as_f64);
            let total = sample.get("vramTotalBytes").and_then(Value::as_f64);
            fields.push(match (used, total) {
                (Some(used), Some(total)) => format!("{:.1}/{:.1}GB", used / 1_000_000_000.0, total / 1_000_000_000.0),
                (Some(used), None) => format!("{:.0}GB", used / 1_000_000_000.0),
                _ => "-".into(),
            });
        }
        if enabled("gpu-vram-temp") { fields.push(temperature(sample["vramTempC"].as_f64(), &settings.temperature_unit)); }
        let vram_label = if multi { format!("VRAM{ordinal}") } else { "VRAM".into() };
        push_group(&mut groups, "vram", row(&vram_label, fields));
    }
    if enabled("api") {
        if let Some(api) = stats.api.as_ref().filter(|api| !api.is_empty()) {
            push_group(&mut groups, "api", row("API", vec![api.clone()]));
        }
    }
    if enabled("frametime") {
        push_group(&mut groups, "frametime", row("Frametime", vec![format!("{}ms", number(stats.frame_time, 2, "-"))]));
    }

    // Emit the groups in the layout's row order. The graph object belongs to
    // the Frametime row, so it follows that row instead of always sitting at
    // the very end of the block.
    let mut lines = Vec::new();
    for category in ordered_row_categories(&settings.rows) {
        if let Some(group) = groups.get(category) { lines.extend(group.iter().cloned()); }
        if category == "frametime" && enabled("frametime") && graph_supported {
            lines.push("<OBJ=00000000>".to_owned());
        }
    }
    let body = lines.join("\n");
    let font = (((settings.scale.clamp(0.5, 2.0)) * 14.0).round().max(8.0).min(28.0)) as u32;
    format!("{}{}<FNT=Tahoma,{font},700,1><C0={label}><C0><C1={value}><C1>{body}",
        position_tag(&settings.position), "")
        .chars().take(MAX_TEXT).collect()
}

/// The explicit overlay toggle is the only visibility-on path. Settings
/// updates may hide an unavailable provider, but enabling or selecting a
/// provider never reveals the overlay by itself.
fn toggled_visibility(visible: bool, settings: &Settings) -> Option<bool> {
    (settings.enabled && settings.renderer != "arcpower").then_some(!visible)
}

pub struct RtssOsdHub {
    publisher: Arc<Mutex<Publisher>>,
}

impl RtssOsdHub {
    pub fn new() -> Self {
        let publisher = Arc::new(Mutex::new(Publisher::new()));
        let weak = Arc::downgrade(&publisher);
        // One bounded-attempt worker per hub. It never holds a strong reference
        // while sleeping, so dropping the hub cannot strand the process.
        std::thread::spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(200));
            let Some(publisher) = weak.upgrade() else { break; };
            if let Ok(mut publisher) = publisher.lock() { publisher.retry_work(); };
        });
        Self { publisher }
    }
    pub fn publish(&self, sample: &Value) {
        if let Ok(mut publisher) = self.publisher.lock() { publisher.publish(Some(sample.clone())); }
    }
    pub fn foreground_metrics(&self) -> Value {
        self.publisher.lock().map(|mut publisher| publisher.foreground_metrics())
            .unwrap_or_else(|_| json!({"pid":Value::Null,"fps":Value::Null,"frameTimeMs":Value::Null,"api":Value::Null}))
    }
    pub fn toggle(&self) -> Value {
        self.publisher.lock().map(|mut publisher| publisher.toggle()).unwrap_or_else(|_| json!({}))
    }
    pub fn state(&self) -> Value {
        self.publisher.lock().map(|mut publisher| {
            publisher.refresh();
            if !publisher.stopped && !publisher.pending_clear { publisher.ensure_mapping(); }
            publisher.state()
        }).unwrap_or_else(|_| json!({}))
    }
    pub fn apply_settings(&self, value: &Value, rows: Option<Value>) {
        let mut merged = value.clone();
        if let Some(rows) = rows {
            if let Some(object) = merged.as_object_mut() {
                object.insert("rows".to_owned(), rows);
            }
        }
        if let Ok(mut publisher) = self.publisher.lock() {
            publisher.update_settings(settings_from_value(&merged));
            publisher.publish(None);
        }
    }
    pub fn clear(&self) {
        if let Ok(mut publisher) = self.publisher.lock() { publisher.clear(); }
    }
    pub fn handles_overlay(store: &super::native_store::NativeStore) -> bool {
        let Ok(args) = super::wire::encode_json(&json!([])) else { return true; };
        store.invoke("load-settings", &args).ok()
            .and_then(|reply| super::wire::decode(&reply).ok())
            .and_then(|value| value.into_json().ok())
            .map(|value| !is_arc_power_overlay(value.get("overlayRenderer").and_then(Value::as_str).unwrap_or("rtss")))
            .unwrap_or(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimated_cpu_clock_is_marked_only_for_positive_values() {
        let settings = Settings { stats: ["cpu-clock".to_string()].into_iter().collect(), ..Settings::default() };
        for source in [Some("pdh-estimate"), Some("power-information"), Some("registry-base"), Some("lhm-msr"), None] {
            let mut latest = BTreeMap::new();
            latest.insert("cpu".into(), json!({"cpuFreqMhz": 2435, "cpuFreqSource": source}));
            let text = build_text(&settings, &latest, &FpsStats::default(), false, None);
            let expected = if matches!(source, Some("pdh-estimate" | "power-information" | "registry-base")) { "~2.4GHz" } else { "2.4GHz" };
            assert!(text.contains(expected), "{text}");
            if source.is_none() || source == Some("lhm-msr") { assert!(!text.contains('~')); }
        }
        for value in [json!(null), json!(0), json!(-100)] {
            let mut latest = BTreeMap::new();
            latest.insert("cpu".into(), json!({"cpuFreqMhz": value, "cpuFreqSource": "pdh-estimate"}));
            let marked = build_text(&settings, &latest, &FpsStats::default(), false, None);
            latest.insert("cpu".into(), json!({"cpuFreqMhz": value}));
            assert_eq!(marked, build_text(&settings, &latest, &FpsStats::default(), false, None));
        }
    }

    #[test]
    fn legacy_overlay_renderer_keeps_the_rtss_lane_hidden() {
        let legacy = settings_from_value(&json!({"overlayEnabled": true, "overlayRenderer": "capframex"}));
        assert_eq!(legacy.renderer, "arcpower");
        assert!(!is_arc_power_overlay("rtss"));
        assert!(is_arc_power_overlay("arcpower"));
        assert!(is_arc_power_overlay("capframex"));
    }

    fn fake_publisher(memory: &mut [u32]) -> std::mem::ManuallyDrop<Publisher> {
        let mapping = Mapping { handle: std::ptr::null_mut(), view: memory.as_mut_ptr().cast(),
            length: memory.len() * 4, version: BUSY_VERSION, entry_size: ENTRY_EX + EX_SIZE,
            entry_offset: 40, count: 1, slot: Some(0) };
        mapping.write_u32(HEADER.signature, SIGNATURE).unwrap();
        mapping.write_u32(HEADER.version, BUSY_VERSION).unwrap();
        mapping.write_bytes(40 + ENTRY_OWNER, OWNER).unwrap();
        mapping.write_bytes(40 + ENTRY_EX, b"visible").unwrap();
        let mtime = settings_path().and_then(|p| std::fs::metadata(p).ok()).and_then(|m| m.modified().ok());
        std::mem::ManuallyDrop::new(Publisher { mapping: Some(mapping),
            settings: Settings { enabled: true, ..Settings::default() }, last_mtime: mtime,
            visible: true, pending_clear: false, pending_publish: false, stopped: false, latest: BTreeMap::new(), frame_history: Vec::new(), cpu_name: None, fps_seen: None })
    }

    #[test]
    fn toggle_off_retains_busy_slot_until_a_retry_clears_it() {
        let mut memory = vec![0u32; 2048];
        let mut publisher = fake_publisher(&mut memory);
        publisher.mapping.as_ref().unwrap().write_u32(HEADER.busy, 1).unwrap();
        publisher.toggle();
        assert!(!publisher.visible);
        assert!(publisher.mapping.is_some(), "busy slot must remain available for retry");
        for _ in 0..100 { publisher.retry_clear(); }
        assert!(publisher.pending_clear && !publisher.visible);
        publisher.mapping.as_ref().unwrap().write_u32(HEADER.busy, 0).unwrap();
        publisher.publish(None);
        assert!(!publisher.visible);
        assert_eq!(memory[(40 + ENTRY_OWNER) / 4], 0);
        assert_eq!(memory[(40 + ENTRY_EX) / 4], 0);
    }

    #[test]
    fn explicit_reenable_waits_for_pending_clear_before_publishing() {
        let mut memory = vec![0u32; 4096];
        let mut publisher = fake_publisher(&mut memory);
        let mapping = publisher.mapping.as_mut().unwrap();
        mapping.zero(40 + ENTRY_OWNER, 256).unwrap();
        mapping.zero(40 + ENTRY_EX, EX_SIZE).unwrap();
        let base = 40 + mapping.entry_size;
        mapping.count = 2;
        mapping.slot = Some(1);
        mapping.write_bytes(base + ENTRY_OWNER, OWNER).unwrap();
        mapping.write_bytes(base + ENTRY_EX, b"visible").unwrap();
        publisher.latest.insert("gpu".into(), json!({"gpuUtilPct":42}));
        publisher.mapping.as_ref().unwrap().write_u32(HEADER.busy, 1).unwrap();
        publisher.toggle();
        publisher.toggle();
        assert!(publisher.visible && publisher.pending_clear);
        assert_eq!(memory[(base + ENTRY_EX) / 4], u32::from_le_bytes(*b"visi"));
        publisher.mapping.as_ref().unwrap().write_u32(HEADER.busy, 0).unwrap();
        publisher.retry_work();
        assert!(publisher.visible && !publisher.pending_clear);
        assert_ne!(memory[(base + ENTRY_EX) / 4], 0, "retry must republish without another telemetry sample");

        // A slot can be taken between clearing and the republish attempt.
        // Keep retrying instead of writing over the other owner or going blank.
        publisher.mapping.as_ref().unwrap().write_u32(HEADER.busy, 1).unwrap();
        publisher.toggle();
        publisher.toggle();
        publisher.mapping.as_ref().unwrap().write_u32(HEADER.busy, 0).unwrap();
        publisher.retry_clear();
        let mapping = publisher.mapping.as_ref().unwrap();
        mapping.write_bytes(base + ENTRY_OWNER, b"Other").unwrap();
        publisher.retry_work();
        assert!(publisher.pending_publish);
        assert_eq!(publisher.mapping.as_ref().unwrap().read_text(base + ENTRY_OWNER, 256), "Other");
        publisher.mapping.as_ref().unwrap().zero(base + ENTRY_OWNER, 256).unwrap();
        publisher.retry_work();
        assert!(!publisher.pending_publish);
        assert_ne!(memory[(base + ENTRY_EX) / 4], 0);
    }

    #[test]
    fn hide_or_provider_switch_cancels_pending_republish() {
        for provider_switch in [false, true] {
            let mut memory = vec![0u32; 2048];
            let mut publisher = fake_publisher(&mut memory);
            publisher.mapping.as_ref().unwrap().write_u32(HEADER.busy, 1).unwrap();
            publisher.toggle();
            publisher.toggle();
            if provider_switch {
                publisher.update_settings(Settings { enabled: true, renderer: "arcpower".into(), ..Settings::default() });
            } else {
                publisher.toggle();
            }
            publisher.mapping.as_ref().unwrap().write_u32(HEADER.busy, 0).unwrap();
            publisher.retry_work();
            assert!(!publisher.visible && !publisher.pending_publish);
            assert_eq!(memory[(40 + ENTRY_OWNER) / 4], 0);
            assert_eq!(memory[(40 + ENTRY_EX) / 4], 0);
        }
    }

    #[test]
    fn pending_clear_does_not_touch_replaced_or_restarted_slots() {
        for restart in [false, true] {
            let mut memory = vec![0u32; 2048];
            let mut publisher = fake_publisher(&mut memory);
            publisher.mapping.as_ref().unwrap().write_u32(HEADER.busy, 1).unwrap();
            publisher.update_settings(Settings { enabled: false, ..Settings::default() });
            assert!(publisher.pending_clear);
            let mapping = publisher.mapping.as_ref().unwrap();
            if restart { mapping.write_u32(HEADER.signature, 0xdead).unwrap(); }
            else { mapping.zero(40 + ENTRY_OWNER, 256).unwrap(); mapping.write_bytes(40 + ENTRY_OWNER, b"Other").unwrap(); }
            mapping.write_u32(HEADER.busy, 0).unwrap();
            publisher.retry_clear();
            assert!(!publisher.pending_clear);
            assert_eq!(memory[(40 + ENTRY_EX) / 4], u32::from_le_bytes(*b"visi"));
        }
    }

    #[test]
    fn provider_switch_and_shutdown_keep_busy_cleanup_pending_without_revealing_overlay() {
        let mut memory = vec![0u32; 2048];
        let mut publisher = fake_publisher(&mut memory);
        publisher.mapping.as_ref().unwrap().write_u32(HEADER.busy, 1).unwrap();
        publisher.update_settings(Settings { enabled: true, renderer: "arcpower".into(), ..Settings::default() });
        publisher.clear();
        assert!(publisher.pending_clear && !publisher.visible && publisher.stopped);
        publisher.update_settings(Settings { enabled: true, ..Settings::default() });
        publisher.toggle();
        assert!(!publisher.visible);
        publisher.mapping.as_ref().unwrap().write_u32(HEADER.busy, 0).unwrap();
        publisher.retry_clear();
        assert!(!publisher.pending_clear && !publisher.visible);
        assert_eq!(memory[(40 + ENTRY_OWNER) / 4], 0);
    }

    #[test]
    fn fps_interval_handles_tick_counter_wrap_without_instant_frametime() {
        let mut memory = vec![0u32; 2048];
        let publisher = fake_publisher(&mut memory);
        let mapping = publisher.mapping.as_ref().unwrap();
        let base = 5000;
        mapping.write_u32(HEADER.app_entry_size, 312).unwrap();
        mapping.write_u32(HEADER.app_arr_offset, base as u32).unwrap();
        mapping.write_u32(HEADER.app_arr_size, 1).unwrap();
        mapping.write_u32(base + APP_PROCESS_ID, 42).unwrap();
        mapping.write_u32(base + APP_TIME0, u32::MAX - 499).unwrap();
        mapping.write_u32(base + APP_TIME1, 500).unwrap();
        mapping.write_u32(base + APP_FRAMES, 60).unwrap();
        assert_eq!(mapping.foreground_fps_for_pid(42).stats.fps, Some(60.0));
        assert_eq!(mapping.foreground_fps_for_pid(43).stats.fps, None);
    }

    fn fps_read(token: &str) -> FpsRead {
        FpsRead { token: token.into(), stats: FpsStats {
            fps: Some(60.0), avg: Some(58.0), low1: Some(40.0), low01: Some(30.0),
            p99: Some(42.0), frame_time: Some(16.7), api: None } }
    }

    #[test]
    fn a_repeated_rtss_token_keeps_the_fps_row_live_until_the_stale_bound() {
        let mut memory = vec![0u32; 2048];
        let mut publisher = fake_publisher(&mut memory);
        let read = fps_read("10:20:600:16666");
        let start = Instant::now();
        assert_eq!(publisher.fresh_fps(42, &read, start).fps, Some(60.0));
        assert_eq!(publisher.fresh_fps(42, &read, start + Duration::from_millis(100)).fps, Some(60.0));
        assert_eq!(publisher.fresh_fps(42, &read, start + Duration::from_millis(1400)).fps, Some(60.0));
        assert_eq!(publisher.fresh_fps(42, &read, start + Duration::from_millis(1500)).fps, Some(60.0),
            "the 1500 ms bound is exclusive");
        let stale = publisher.fresh_fps(42, &read, start + Duration::from_millis(1600));
        assert!(stale.fps.is_none() && stale.avg.is_none() && stale.low1.is_none()
            && stale.low01.is_none() && stale.p99.is_none() && stale.frame_time.is_none(),
            "an unchanged token past the bound must blank every FPS field");
    }

    #[test]
    fn a_new_token_restarts_the_staleness_window() {
        let mut memory = vec![0u32; 2048];
        let mut publisher = fake_publisher(&mut memory);
        let start = Instant::now();
        let first = fps_read("a");
        let second = fps_read("b");
        assert_eq!(publisher.fresh_fps(42, &first, start).fps, Some(60.0));
        assert_eq!(publisher.fresh_fps(42, &first, start + Duration::from_millis(1400)).fps, Some(60.0));
        assert_eq!(publisher.fresh_fps(42, &second, start + Duration::from_millis(1450)).fps, Some(60.0),
            "a new token revives the row immediately");
        assert_eq!(publisher.fresh_fps(42, &second, start + Duration::from_millis(2900)).fps, Some(60.0),
            "the window restarted at the token change");
        assert!(publisher.fresh_fps(42, &second, start + Duration::from_millis(3000)).fps.is_none());
    }

    #[test]
    fn a_foreground_pid_change_restarts_the_staleness_window() {
        let mut memory = vec![0u32; 2048];
        let mut publisher = fake_publisher(&mut memory);
        let read = fps_read("same");
        let start = Instant::now();
        assert_eq!(publisher.fresh_fps(42, &read, start).fps, Some(60.0));
        assert_eq!(publisher.fresh_fps(42, &read, start + Duration::from_millis(1400)).fps, Some(60.0));
        assert_eq!(publisher.fresh_fps(43, &read, start + Duration::from_millis(1450)).fps, Some(60.0),
            "a pid change starts a fresh window even with the same token");
        assert_eq!(publisher.fresh_fps(43, &read, start + Duration::from_millis(2900)).fps, Some(60.0));
        assert!(publisher.fresh_fps(43, &read, start + Duration::from_millis(3000)).fps.is_none());
    }

    #[test]
    fn a_stale_read_returns_a_nulled_sample_not_a_null_reply() {
        let mut memory = vec![0u32; 2048];
        let mut publisher = fake_publisher(&mut memory);
        let read = fps_read("token");
        let start = Instant::now();
        publisher.fresh_fps(42, &read, start);
        let stale = publisher.fresh_fps(42, &read, start + Duration::from_millis(1600));
        let reply = foreground_sample(Some(42), &stale);
        assert!(reply.is_object(), "a stale read must keep the object reply, not null");
        assert_eq!(reply["pid"], json!(42));
        assert_eq!(reply["fps"], Value::Null);
    }

    #[test]
    fn foreground_sample_exposes_available_frame_pacing_metrics() {
        let stats = FpsStats { fps: Some(60.0), frame_time: Some(16.7), avg: Some(58.0),
            low1: Some(40.0), low01: Some(30.0), p99: Some(42.0), api: Some("DX12".into()) };
        let sample = foreground_sample(Some(123), &stats);
        assert_eq!(sample["avgFps"], 58.0);
        assert_eq!(sample["low1Pct"], 40.0);
        assert_eq!(sample["low01Pct"], 30.0);
        assert_eq!(sample["p99"], 42.0);
        assert_eq!(foreground_sample(None, &FpsStats::default())["avgFps"], Value::Null);
    }

    #[test]
    fn rtss_overlay_starts_hidden_and_settings_do_not_reveal_it() {
        assert!(!Publisher::new().visible, "the native publisher must begin hidden on boot");
        let mut publisher = Publisher {
            mapping: None,
            settings: Settings::default(),
            last_mtime: None,
            visible: false,
            pending_clear: false,
            pending_publish: false,
            stopped: false,
            latest: BTreeMap::new(),
            frame_history: Vec::new(),
            cpu_name: None,
            fps_seen: None,
        };
        publisher.update_settings(Settings { enabled: true, ..Settings::default() });
        assert!(!publisher.visible, "enabling the master switch must not reveal the OSD");
        assert_eq!(toggled_visibility(publisher.visible, &publisher.settings), Some(true),
            "the shortcut can reveal an enabled RTSS overlay");

        publisher.visible = true;
        publisher.update_settings(Settings { enabled: true, scale: 1.5, ..Settings::default() });
        assert!(publisher.visible, "appearance changes preserve shortcut-selected visibility");
        publisher.update_settings(Settings { enabled: false, ..Settings::default() });
        assert!(!publisher.visible, "disabling the master switch still hides the OSD");
        assert_eq!(toggled_visibility(publisher.visible, &publisher.settings), None,
            "the shortcut remains gated while the master switch is off");
    }

    #[test]
    fn text_contains_classic_rows_and_escapes_values() {
        let settings = Settings { enabled: true, chip_names: true, ..Settings::default() };
        let mut latest = BTreeMap::new();
        latest.insert("gpu".into(), json!({"deviceName":"Intel Arc B580","gpuUtilPct":42.0,"tempC":61.0,"powerW":180.0}));
        let stats = FpsStats { fps: Some(60.0), avg: Some(59.0), frame_time: Some(16.67), api: Some("DX12".into()), ..FpsStats::default() };
        let text = build_text(&settings, &latest, &stats, true, Some("Intel(R) Core(TM) i7-5960X CPU @ 3.00GHz"));
        assert!(text.starts_with("<P0>"));
        assert!(text.contains("<C0=FFFFFF><C0>FPS<C1=FFFFFF><C1> 60<C>"));
        assert!(text.contains("i7 5960X"), "chip names replace the CPU prefix: {text}");
        assert!(text.contains("B580"));
        assert!(text.contains("VRAM"));
        assert!(!text.contains("VRAM1"), "a single adapter must not number its VRAM row: {text}");
        assert!(!text.contains("B580 VRAM"), "the VRAM row must not repeat the chip name");
        assert!(text.contains("DX12"));
        assert!(text.len() <= MAX_TEXT);
    }

    #[test]
    fn chip_name_drops_memory_tokens_and_vram_row_stays_plain() {
        assert_eq!(short_gpu("Intel(R) Arc(TM) B580 Graphics 12GB GDDR6"), "B580");
        assert_eq!(short_gpu("Intel(R) Arc(TM) A770 Graphics"), "A770");
        assert_eq!(short_gpu("NVIDIA GeForce RTX 4070 12GB GDDR6X"), "RTX 4070");

        let settings = Settings { enabled: true, ..Settings::default() };
        let mut latest = BTreeMap::new();
        latest.insert("gpu".into(), json!({"deviceName":"Intel Arc B580 12GB GDDR6","vramTotalBytes":12.9e9,"gpuMemUsedBytes":3.2e9}));
        let text = build_text(&settings, &latest, &FpsStats::default(), false, None);
        assert!(text.contains("B580"), "the compact model name is the default GPU label: {text}");
        assert!(text.contains(">VRAM<"), "the VRAM row is always plain: {text}");
        assert!(text.contains(">CPU<"), "an absent CPU name keeps the stock CPU label: {text}");
        assert!(!text.contains("12GB") && !text.contains("GDDR6"), "the model label must not leak memory tokens: {text}");
    }

    #[test]
    fn single_gpu_keeps_plain_gpu_and_vram_labels() {
        let settings = Settings {
            enabled: true,
            stats: ["gpu-util", "gpu-vram"].into_iter().map(str::to_owned).collect(),
            ..Settings::default()
        };
        let mut latest = BTreeMap::new();
        latest.insert("gpu".into(), json!({"gpuUtilPct": 42.0, "gpuMemUsedBytes": 3.2e9}));
        let text = build_text(&settings, &latest, &FpsStats::default(), false, None);
        assert!(text.contains(">GPU<"), "single adapter keeps the plain GPU heading: {text}");
        assert!(text.contains(">VRAM<"), "single adapter keeps the plain VRAM heading: {text}");
        assert!(!text.contains(">GPU1<") && !text.contains(">VRAM1<"), "single adapter must not gain an ordinal: {text}");
    }

    #[test]
    fn multiple_gpus_without_names_keep_ordered_ordinals() {
        let settings = Settings {
            enabled: true,
            stats: ["gpu-util", "gpu-vram"].into_iter().map(str::to_owned).collect(),
            ..Settings::default()
        };
        let mut latest = BTreeMap::new();
        latest.insert("gpu-a".into(), json!({"gpuUtilPct": 42.0, "gpuMemUsedBytes": 3.2e9}));
        latest.insert("gpu-b".into(), json!({"gpuUtilPct": 30.0, "gpuMemUsedBytes": 4e9}));
        let text = build_text(&settings, &latest, &FpsStats::default(), false, None);
        assert!(text.contains(">GPU1<") && text.contains(">GPU2<"), "{text}");
        assert!(text.contains(">VRAM1<") && text.contains(">VRAM2<"), "{text}");
    }

    #[test]
    fn multiple_gpus_disambiguate_duplicate_model_names() {
        let settings = Settings { enabled: true, ..Settings::default() };
        let mut latest = BTreeMap::new();
        latest.insert("gpu-a".into(), json!({"deviceName":"Intel Arc B580"}));
        latest.insert("gpu-b".into(), json!({"deviceName":"Intel Arc B580"}));
        let text = build_text(&settings, &latest, &FpsStats::default(), false, None);
        assert!(text.contains("B580"), "{text}");
        assert!(text.contains("B580 Secondary"), "{text}");
        assert!(text.contains(">VRAM1<") && text.contains(">VRAM2<"), "{text}");
    }

    #[test]
    fn frametime_graph_tag_requires_buffer_support() {
        let settings = Settings {
            enabled: true,
            stats: ["fps", "frametime"].into_iter().map(str::to_owned).collect(),
            ..Settings::default()
        };
        let latest = BTreeMap::new();
        let stats = FpsStats { fps: Some(60.0), frame_time: Some(16.67), ..FpsStats::default() };
        assert!(build_text(&settings, &latest, &stats, true, None).contains("<OBJ=00000000>"));
        assert!(!build_text(&settings, &latest, &stats, false, None).contains("<OBJ="));
    }

    #[test]
    fn row_order_moves_line_groups_and_the_frametime_graph() {
        let settings = Settings {
            enabled: true,
            stats: ["fps", "frametime", "gpu-util", "cpu-util"].into_iter().map(str::to_owned).collect(),
            rows: vec![
                json!({"id":"gpu","stats":["gpu-util"]}),
                json!({"id":"fps","stats":["fps"]}),
                json!({"id":"frametime","stats":["frametime"]}),
                json!({"id":"cpu","stats":["cpu-util"]}),
            ],
            ..Settings::default()
        };
        let mut latest = BTreeMap::new();
        latest.insert("gpu".into(), json!({"deviceName":"Intel Arc B580","gpuUtilPct":42.0}));
        let stats = FpsStats { fps: Some(60.0), frame_time: Some(16.67), ..FpsStats::default() };
        let text = build_text(&settings, &latest, &stats, true, Some("Intel Core i7-5960X"));
        let gpu = text.find("B580").unwrap();
        let fps = text.find(">FPS<").unwrap();
        let frametime = text.find("Frametime").unwrap();
        let graph = text.find("<OBJ=").unwrap();
        let cpu = text.find("i7 5960X").unwrap();
        assert!(gpu < fps && fps < frametime && frametime < graph && graph < cpu, "{text}");
    }

    #[test]
    fn legacy_fps_plus_frametime_row_keeps_frametime_after_fps() {
        let settings = Settings {
            enabled: true,
            stats: ["fps", "frametime"].into_iter().map(str::to_owned).collect(),
            rows: vec![json!({"id":"fps","stats":["fps","frametime"]})],
            ..Settings::default()
        };
        let stats = FpsStats { fps: Some(60.0), frame_time: Some(16.67), ..FpsStats::default() };
        let text = build_text(&settings, &BTreeMap::new(), &stats, true, None);
        let fps = text.find(">FPS<").unwrap();
        let frametime = text.find("Frametime").unwrap();
        let graph = text.find("<OBJ=").unwrap();
        assert!(fps < frametime && frametime < graph, "{text}");
    }

    #[test]
    fn frametime_row_at_top_puts_the_graph_before_fps() {
        let settings = Settings {
            enabled: true,
            stats: ["fps", "frametime"].into_iter().map(str::to_owned).collect(),
            rows: vec![
                json!({"id":"frametime","stats":["frametime"]}),
                json!({"id":"fps","stats":["fps"]}),
            ],
            ..Settings::default()
        };
        let stats = FpsStats { fps: Some(60.0), frame_time: Some(16.67), ..FpsStats::default() };
        let text = build_text(&settings, &BTreeMap::new(), &stats, true, None);
        let frametime = text.find("Frametime").unwrap();
        let graph = text.find("<OBJ=").unwrap();
        let fps = text.find(">FPS<").unwrap();
        assert!(frametime < graph && graph < fps, "{text}");
    }

    #[test]
    fn cpu_chip_label_matches_the_software_hud() {
        assert_eq!(chip_label_cpu("Intel(R) Core(TM) i7-5960X CPU @ 3.00GHz").as_deref(), Some("i7 5960X"));
        assert_eq!(chip_label_cpu("AMD Ryzen 5 3600 6-Core Processor").as_deref(), Some("R5 3600"));
        assert_eq!(chip_label_cpu("AMD Ryzen Threadripper 1920X").as_deref(), Some("TR 1920X"));
        assert_eq!(chip_label_cpu("Intel(R) Xeon(R) CPU E5-1860V2 @ 3.40GHz").as_deref(), Some("Xeon 1860V2"));
        assert_eq!(chip_label_cpu("AMD Athlon(tm) 860K Quad Core").as_deref(), Some("Athlon 860K"));
        assert_eq!(chip_label_cpu(""), None);
    }

    #[test]
    fn api_labels_match_the_canonical_overlay_vocabulary() {
        assert_eq!(api_label(0x0001), Some("OGL"));
        assert_eq!(api_label(0x0002), Some("OTHER"));
        assert_eq!(api_label(0x0004), Some("DX9"));
        assert_eq!(api_label(0x0006), Some("DX10"));
        assert_eq!(api_label(0x0007), Some("DX11"));
        assert_eq!(api_label(0x0009), Some("DX12"));
        assert_eq!(api_label(0x000A), Some("VULKAN"));
        assert_eq!(api_label(0), None);
    }

    #[test]
    fn ansi_encoding_keeps_degree_text_safe() {
        let bytes = ansi_bytes("CPU 55°C");
        assert!(!bytes.is_empty());
        assert_eq!(bytes.last(), Some(&b'C'));
    }

    #[test]
    fn settings_parser_defaults_and_colors_are_bounded() {
        let settings = Settings::default();
        assert!(settings.stats.contains("gpu-util"));
        assert_eq!(color("#12abef", "FFFFFF"), "12ABEF");
        assert_eq!(color("bad", "abcdef"), "ABCDEF");
        assert_eq!(short_gpu("Intel(R) Arc(TM) B580 Graphics"), "B580");
    }

    #[test]
    fn clearing_a_slot_notifies_rtss_of_the_changed_frame() {
        let mut memory = vec![0u32; 2048];
        let mut mapping = std::mem::ManuallyDrop::new(Mapping {
            handle: std::ptr::null_mut(), view: memory.as_mut_ptr().cast(),
            length: memory.len() * 4, version: EXT_VERSION,
            entry_size: ENTRY_EX + EX_SIZE, entry_offset: 40, count: 1, slot: Some(0),
        });
        let base = mapping.entry_offset;
        mapping.write_u32(HEADER.signature, SIGNATURE).unwrap();
        mapping.write_u32(HEADER.version, EXT_VERSION).unwrap();
        mapping.write_bytes(base + ENTRY_OWNER, OWNER).unwrap();
        mapping.write_bytes(base + ENTRY_EX, b"visible").unwrap();
        mapping.write_u32(HEADER.frame, 7).unwrap();
        mapping.clear();
        assert!(mapping.read_text(base + ENTRY_OWNER, 256).is_empty());
        assert!(mapping.read_text(base + ENTRY_EX, EX_SIZE).is_empty());
        assert_eq!(mapping.read_u32(HEADER.frame), Some(8));
    }

    #[test]
    #[ignore = "live RTSS shared-memory slot write/read; requires RTSS running"]
    fn live_rtss_mapping_claim_write_and_clear() {
        let mut mapping = Mapping::open().expect("RTSSSharedMemoryV2");
        mapping.claim_slot().expect("claim OSD slot");
        let slot = mapping.slot.expect("claimed OSD slot");
        mapping.write_text("ArcPower native OSD test").expect("write OSD text");
        let (offset, _) = mapping.text_span();
        let base = mapping.entry_offset + slot * mapping.entry_size;
        let text = mapping.read_text(base + offset, 256);
        assert!(text.contains("ArcPower native OSD test"), "{text}");
        mapping.clear();
        assert!(mapping.read_text(base + offset, 256).is_empty());
    }

    #[test]
    #[ignore = "live RTSS OSD hub publish/read; requires RTSS running and overlayRenderer=rtss"]
    fn live_rtss_hub_publishes_classic_text() {
        let hub = RtssOsdHub::new();
        let sample = json!({
            "deviceKey":"gpu-a","deviceName":"Intel(R) Arc(TM) B580 Graphics",
            "cpuUtilPct":12.0,"cpuTempC":51.0,"cpuPowerW":65.0,"memoryUsedBytes":8_000_000_000.0,
            "gpuUtilPct":42.0,"tempC":61.0,"powerW":180.0,"gpuMemUsedBytes":2_000_000_000.0,
            "vramTotalBytes":12_000_000_000.0
        });
        let mut text = String::new();
        for _ in 0..20 {
            hub.publish(&sample);
            std::thread::sleep(std::time::Duration::from_millis(50));
            let mapping = Mapping::open().expect("RTSSSharedMemoryV2");
            let Some(slot) = (1..mapping.count).find(|slot| {
                mapping.read_text(mapping.entry_offset + slot * mapping.entry_size + ENTRY_OWNER, 256) == "ArcPower"
            }) else { continue; };
            let (offset, size) = mapping.text_span();
            let base = mapping.entry_offset + slot * mapping.entry_size;
            text = mapping.read_text(base + offset, size.min(4096));
            if text.contains("CPU") { break; }
        }
        assert!(text.contains("CPU"), "{text}");
        assert!(text.contains("B580"), "{text}");
        assert!(text.contains("FPS"), "{text}");
        hub.clear();
    }
}
