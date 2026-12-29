//! Intel Arc A770 LE native RGB controller (USB HID, per-zone static
//! + host-streamed Breathe/Rainbow effects).
//!
//! Protocol reimplemented from OpenRGB's Intel Arc A770 LE controller:
//! - `Controllers/IntelArcA770LEController/IntelArcA770LEController.cpp`
//!   (`SendEnableCommand`, `SendApplyCommand`, `SendDirectPacket` incl. the
//!   logo-LED special case), Adam Honse (CalcProgrammer1), 01 Nov 2022.
//! - `Controllers/IntelArcA770LEController/RGBController_IntelArcA770LE.cpp`
//!   (zone/LED tables: Fan 1, Fan 2, Back, Ring, Logo) and
//!   `IntelArcA770LEControllerDetect.cpp` (VID 0x2516 / PID 0x01B5).
//! Reimplemented constants/structures only; no OpenRGB code is bundled.
//! See THIRD_PARTY_NOTICES.txt (GPL-2.0-or-later, fetched 2026-12-13).
//!
//! UNVERIFIED-on-hardware (AC-H1/H2/H3, never claimed from tests):
//! - `HidD_SetOutputReport` without OpenRGB hidapi's post-write read-drain
//!   is assumed equivalent (D8); OpenRGB reads a report after every write.
//! - An all-zero colour is assumed to mean Off (black); no power promise.
//! - The 100ms host tick, Breathe/Rainbow waveform laws, and speed
//!   steps are ArcPower-invented (unitless 1..=10, never Intel units)
//!   and are NOT claimed identical to Intel's own Rainbow/effects.
//! - Breathe/Rainbow bInterval/timing behaviour on hardware unknown.
//!
//! Consent model (D7, amended for streaming): nothing is sent on load,
//! status, or any input movement. A static Apply/Off click sends one
//! 9-report sequence and closes. Play is ongoing consent: after an
//! implicit frame 0, the host streams one 9-report frame every 100ms
//! (missed ticks dropped, never queued) until Stop, page leave, or
//! the first write failure. Stop writes the pre-Play static lighting
//! back exactly once, then silence. Effects are not saved, have no
//! boot persistence, and exist only while playing. Device
//! paths/serials stay host-side: responses carry only the documented
//! state/result shapes.

use super::wire::{decode, WireValue};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

/// USB vendor id of the A770 LE RGB controller (OpenRGB detect).
pub const CONTROLLER_VID: u16 = 0x2516;
/// USB product id of the A770 LE RGB controller (OpenRGB detect).
pub const CONTROLLER_PID: u16 = 0x01B5;
/// HID usage page filter for the controller interface (OpenRGB detect).
pub const CONTROLLER_USAGE_PAGE: u16 = 0xFF00;
/// The white-only logo LED id; see the logo rule in `direct_packet`.
pub const LOGO_LED_ID: u8 = 0x96;
/// Direct-packet LED capacity (OpenRGB `SendDirectPacket` batches of 15).
pub const DIRECT_BATCH: usize = 15;

/// All 91 LED ids in OpenRGB zone order (RGBController_IntelArcA770LE
/// `SetupZones`): Fan 1 `0x01+3k` (k=0..16), Fan 2 `0x31+3k` (k=0..16),
/// Back `0x02+3k` (k=0..8), Ring `0x00+3k` (k=0..50), Logo `0x96`.
/// Rust ranges are exclusive: 16+16+8+50+1 = 91 ids.
pub const ALL_LED_IDS: [u8; 91] = {
    let mut ids = [0u8; 91];
    let mut i = 0usize;
    let mut k = 0u8;
    while k < 16 {
        ids[i] = 0x01 + 3 * k;
        i += 1;
        k += 1;
    }
    k = 0;
    while k < 16 {
        ids[i] = 0x31 + 3 * k;
        i += 1;
        k += 1;
    }
    k = 0;
    while k < 8 {
        ids[i] = 0x02 + 3 * k;
        i += 1;
        k += 1;
    }
    k = 0;
    while k < 50 {
        ids[i] = 0x00 + 3 * k;
        i += 1;
        k += 1;
    }
    ids[i] = LOGO_LED_ID;
    ids
};

/// Enable report: `00 41 03` + zeros (OpenRGB `SendEnableCommand`).
pub fn enable_packet() -> [u8; 65] {
    let mut packet = [0u8; 65];
    packet[1] = 0x41;
    packet[2] = 0x03;
    packet
}

/// Apply report: `00 51 28` + zeros (OpenRGB `SendApplyCommand`).
pub fn apply_packet() -> [u8; 65] {
    let mut packet = [0u8; 65];
    packet[1] = 0x51;
    packet[2] = 0x28;
    packet
}

/// One direct report for 1..=15 LEDs (OpenRGB `SendDirectPacket`):
/// byte0 `0x00`, bytes 1..4 `C0 01 count`, byte4 `0x00`, then per-LED
/// stride-4 entries `[id, R, G, B]` from byte 5, zero-padded to 65.
/// Logo rule: id `0x96` is a white LED driven by the strongest channel:
/// `[0x96, max(R,G,B), 0, 0]`.
pub fn direct_packet(chunk: &[(u8, [u8; 3])]) -> Result<[u8; 65], String> {
    if chunk.is_empty() || chunk.len() > DIRECT_BATCH {
        return Err(format!("direct packet needs 1..={DIRECT_BATCH} LEDs"));
    }
    let mut packet = [0u8; 65];
    packet[1] = 0xC0;
    packet[2] = 0x01;
    packet[3] = chunk.len() as u8;
    for (index, (id, [r, g, b])) in chunk.iter().enumerate() {
        let base = 5 + index * 4;
        packet[base] = *id;
        if *id == LOGO_LED_ID {
            packet[base + 1] = (*r).max(*g).max(*b);
            packet[base + 2] = 0;
            packet[base + 3] = 0;
        } else {
            packet[base + 1] = *r;
            packet[base + 2] = *g;
            packet[base + 3] = *b;
        }
    }
    Ok(packet)
}

/// Pack entries into enable + direct batches of 15 + apply. Production
/// always passes all 91 LEDs in `ALL_LED_IDS` order (9 reports); pure
/// tests pack isolated zone subsets and pin their report counts.
pub fn pack_sequence(entries: &[(u8, [u8; 3])]) -> Result<Vec<[u8; 65]>, String> {
    if entries.is_empty() {
        return Err("pack_sequence needs at least one LED entry".into());
    }
    let mut sequence = Vec::with_capacity(2 + entries.len().div_ceil(DIRECT_BATCH));
    sequence.push(enable_packet());
    for chunk in entries.chunks(DIRECT_BATCH) {
        sequence.push(direct_packet(chunk)?);
    }
    sequence.push(apply_packet());
    Ok(sequence)
}

/// The full 9-report sequence for one colour (legacy thin wrapper over
/// `pack_sequence`, wire-identical to the minimal phase: every LED,
/// logo included, carries `colour` and `direct_packet` applies the
/// logo max-channel rule). Production static applies use zone entries.
pub fn build_set_sequence(colour: [u8; 3]) -> Vec<[u8; 65]> {
    let entries: Vec<(u8, [u8; 3])> = ALL_LED_IDS.iter().map(|id| (*id, colour)).collect();
    pack_sequence(&entries).expect("91 entries pack")
}

/// One RGB zone slot of the zone model (task R-1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RgbZoneState {
    pub on: bool,
    pub colour: [u8; 3],
    pub brightness: u8,
}

/// The white-only logo zone slot (no colour).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LogoZoneState {
    pub on: bool,
    pub brightness: u8,
}

/// Per-zone static state for all five zones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZonesState {
    pub fan1: RgbZoneState,
    pub fan2: RgbZoneState,
    pub back: RgbZoneState,
    pub ring: RgbZoneState,
    pub logo: LogoZoneState,
}

impl ZonesState {
    pub fn all_off() -> Self {
        let off = RgbZoneState { on: false, colour: [0, 0, 0], brightness: 100 };
        Self { fan1: off, fan2: off, back: off, ring: off, logo: LogoZoneState { on: false, brightness: 100 } }
    }
}

/// A zone segment of `ALL_LED_IDS` (R-1): Fan 1 `0x01+3k` (16), Fan 2
/// `0x31+3k` (16), Back `0x02+3k` (8), Ring `0x00+3k` (50), Logo `0x96`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ZoneId {
    Fan1,
    Fan2,
    Back,
    Ring,
    Logo,
}

impl ZoneId {
    pub const ALL: [ZoneId; 5] = [ZoneId::Fan1, ZoneId::Fan2, ZoneId::Back, ZoneId::Ring, ZoneId::Logo];

    pub fn from_wire(id: &str) -> Option<ZoneId> {
        Some(match id {
            "fan1" => ZoneId::Fan1,
            "fan2" => ZoneId::Fan2,
            "back" => ZoneId::Back,
            "ring" => ZoneId::Ring,
            "logo" => ZoneId::Logo,
            _ => return None,
        })
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            ZoneId::Fan1 => "fan1",
            ZoneId::Fan2 => "fan2",
            ZoneId::Back => "back",
            ZoneId::Ring => "ring",
            ZoneId::Logo => "logo",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            ZoneId::Fan1 => "Fan 1",
            ZoneId::Fan2 => "Fan 2",
            ZoneId::Back => "Back",
            ZoneId::Ring => "Ring",
            ZoneId::Logo => "Logo",
        }
    }

    pub fn is_white(&self) -> bool {
        matches!(self, ZoneId::Logo)
    }

    /// This zone segment of `ALL_LED_IDS`, in order.
    pub fn led_ids(&self) -> &'static [u8] {
        match self {
            ZoneId::Fan1 => &ALL_LED_IDS[0..16],
            ZoneId::Fan2 => &ALL_LED_IDS[16..32],
            ZoneId::Back => &ALL_LED_IDS[32..40],
            ZoneId::Ring => &ALL_LED_IDS[40..90],
            ZoneId::Logo => &ALL_LED_IDS[90..91],
        }
    }

    pub fn led_count(&self) -> usize {
        self.led_ids().len()
    }
}

impl ZonesState {
    /// The RGB slot for a zone, or `None` for the white logo zone.
    pub fn rgb_zone(&self, zone: ZoneId) -> Option<RgbZoneState> {
        Some(match zone {
            ZoneId::Fan1 => self.fan1,
            ZoneId::Fan2 => self.fan2,
            ZoneId::Back => self.back,
            ZoneId::Ring => self.ring,
            ZoneId::Logo => return None,
        })
    }
}

/// Host brightness scaling, round-half-up (spec §7):
/// `scale(c, b) = (c*b + 50) / 100` integer division, c 0..=255,
/// b 0..=100. b=100 is identity, b=0 is black.
pub fn scale_channel(channel: u8, brightness: u8) -> u8 {
    let scaled = (channel as u32 * brightness as u32 + 50) / 100;
    scaled.min(255) as u8
}

/// Static entries for a zone state: all 91 LEDs in `ALL_LED_IDS` order.
/// Off zones are black; on zones are host-scaled by brightness (logo:
/// white base 255 scaled, entry `[0x96, scaledWhite, 0, 0]` — the
/// `direct_packet` logo rule then keeps the strongest channel).
pub fn static_entries(zones: &ZonesState) -> Vec<(u8, [u8; 3])> {
    let mut entries = Vec::with_capacity(91);
    for zone in ZoneId::ALL {
        if zone.is_white() {
            let value = if zones.logo.on { scale_channel(255, zones.logo.brightness) } else { 0 };
            entries.push((LOGO_LED_ID, [value, 0, 0]));
        } else {
            let state = zones.rgb_zone(zone).expect("rgb zone");
            for id in zone.led_ids() {
                let colour = if state.on {
                    [
                        scale_channel(state.colour[0], state.brightness),
                        scale_channel(state.colour[1], state.brightness),
                        scale_channel(state.colour[2], state.brightness),
                    ]
                } else {
                    [0, 0, 0]
                };
                entries.push((*id, colour));
            }
        }
    }
    entries
}

/// One enumerated controller candidate. `path`/`serial` are HOST-SIDE
/// ONLY: they locate the device for opening and never enter a response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub path: String,
    pub vid: u16,
    pub pid: u16,
    pub serial: Option<String>,
}

/// An opened controller session. The only write the production session
/// performs is one `HidD_SetOutputReport` per 65-byte report (D8).
pub trait HidSession {
    fn write_report(&mut self, report: &[u8; 65]) -> Result<(), String>;
}

/// Enumeration/open seam. Production (`WindowsTransport`) opens by
/// candidate path; tests use `FakeTransport` and never touch a device.
pub trait HidTransport {
    fn enumerate_candidates(&self) -> Vec<Candidate>;
    fn open_candidate(&self, candidate: &Candidate) -> Result<Box<dyn HidSession>, String>;
}

/// Selection outcome: exactly one candidate selects; zero is not-found;
/// more than one is ambiguous and is refused (no serial/path heuristic).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection {
    Selected,
    NotFound,
    Ambiguous,
}

/// Pure selection over a candidate list (sorted by path first so any
/// diagnostic order is reproducible; sorting never picks a winner).
pub fn selection_for(candidates: &[Candidate]) -> Selection {
    let mut sorted: Vec<&Candidate> = candidates.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    match sorted.len() {
        0 => Selection::NotFound,
        1 => Selection::Selected,
        _ => Selection::Ambiguous,
    }
}

/// `HIDP_STATUS_SUCCESS` (hidpi.h / windows crate): HidP_GetCaps
/// returns NTSTATUS, whose success value is 0x00110000 — NOT 0.
pub const HIDP_STATUS_SUCCESS_VALUE: i32 = 0x0011_0000;

/// Pure HidP_GetCaps acceptance predicate: NTSTATUS success AND the
/// controller usage page. (All other HID APIs used here return
/// BOOLEAN, whose handling stays `if ret` / `if !ret` as written.)
pub fn caps_accepted(status: i32, usage_page: u16) -> bool {
    status == HIDP_STATUS_SUCCESS_VALUE && usage_page == CONTROLLER_USAGE_PAGE
}

/// Extract `DevicePath` from a `SP_DEVICE_INTERFACE_DETAIL_DATA_W`
/// word buffer. The struct starts with the u32 `cbSize` (two u16 units:
/// 8, 0 on 64-bit), so the null-terminated wide path starts at unit 2.
/// Pure (no Windows APIs) so the offset can be regression-tested.
pub fn device_path_from_detail_words(words: &[u16]) -> String {
    let units = words.get(2..).unwrap_or(&[]);
    String::from_utf16_lossy(&units.iter().copied().take_while(|&unit| unit != 0).collect::<Vec<u16>>())
}

/// Status state string for a transport: enumeration only, zero reports.
pub fn status_state<T: HidTransport>(transport: &T) -> &'static str {
    match selection_for(&transport.enumerate_candidates()) {
        Selection::Selected => "native-ready",
        Selection::NotFound => "controller-not-found",
        Selection::Ambiguous => "controller-ambiguous",
    }
}

fn stage_name(packet_index: usize, total: usize) -> String {
    if packet_index == 0 {
        "enable".to_owned()
    } else if packet_index + 1 == total {
        "apply".to_owned()
    } else {
        format!("direct {}", packet_index)
    }
}

/// Send a sequence in order; the first failure aborts (no further
/// directs, NO apply). Error is the bare stage name.
fn send_sequence_stage(session: &mut dyn HidSession, sequence: &[[u8; 65]]) -> Result<(), String> {
    let total = sequence.len();
    for (index, packet) in sequence.iter().enumerate() {
        session
            .write_report(packet)
            .map_err(|_| stage_name(index, total))?;
    }
    Ok(())
}

/// Send the full sequence through an opened session in order. The first
/// write failure aborts: no further directs and NO apply packet.
pub fn send_sequence(session: &mut dyn HidSession, sequence: &[[u8; 65]]) -> Result<(), String> {
    send_sequence_stage(session, sequence)
        .map_err(|stage| format!("intel-rgb-set: write failed at {stage}"))
}

/// Enumerate + select exactly one candidate + open it. Errors carry
/// the calling channel prefix; selection never guesses between
/// multiple controllers.
fn open_selected<T: HidTransport>(transport: &T, channel: &str) -> Result<Box<dyn HidSession>, String> {
    let mut candidates = transport.enumerate_candidates();
    candidates.sort_by(|a, b| a.path.cmp(&b.path));
    let candidate = match selection_for(&candidates) {
        Selection::Selected => &candidates[0],
        Selection::NotFound => return Err(format!("{channel}: controller not found")),
        Selection::Ambiguous => return Err(format!("{channel}: multiple controllers found")),
    };
    transport
        .open_candidate(candidate)
        .map_err(|_| format!("{channel}: could not open the RGB controller"))
}

/// Re-enumerate + select + open + send + close (drop). No handle is
/// cached between calls. Legacy single-colour apply (wire-identical
/// sequence via `build_set_sequence`); production static applies use
/// `apply_zones_with`.
pub fn apply_colour_with<T: HidTransport>(transport: &T, colour: [u8; 3]) -> Result<(), String> {
    let mut session = open_selected(transport, "intel-rgb-set")?;
    send_sequence(&mut *session, &build_set_sequence(colour))
}

/// Static zone apply: ONE globally packed sequence of all 91 LEDs.
pub fn apply_zones_with<T: HidTransport>(transport: &T, zones: &ZonesState) -> Result<(), String> {
    let mut session = open_selected(transport, "intel-rgb-set")?;
    let sequence = pack_sequence(&static_entries(zones)).expect("91 entries pack");
    send_sequence(&mut *session, &sequence)
}

/// Test double: records written reports and can inject a failure at one
/// 0-based packet index (that packet is not recorded). Never opens a
/// real device.
#[derive(Clone)]
pub struct FakeTransport {
    pub candidates: Vec<Candidate>,
    pub fail_at_packet: Option<usize>,
    pub reports: Rc<RefCell<Vec<[u8; 65]>>>,
    pub opened: Rc<RefCell<usize>>,
    pub open_fails: bool,
}

impl FakeTransport {
    pub fn new(candidates: Vec<Candidate>) -> Self {
        Self {
            candidates,
            fail_at_packet: None,
            reports: Rc::new(RefCell::new(Vec::new())),
            opened: Rc::new(RefCell::new(0)),
            open_fails: false,
        }
    }
    pub fn candidate(path: &str) -> Candidate {
        Candidate { path: path.to_owned(), vid: CONTROLLER_VID, pid: CONTROLLER_PID, serial: None }
    }
}

struct FakeSession {
    reports: Rc<RefCell<Vec<[u8; 65]>>>,
    fail_at_packet: Option<usize>,
    attempt: usize,
}

impl HidSession for FakeSession {
    fn write_report(&mut self, report: &[u8; 65]) -> Result<(), String> {
        if self.fail_at_packet == Some(self.attempt) {
            return Err("fake write failure".into());
        }
        self.attempt += 1;
        self.reports.borrow_mut().push(*report);
        Ok(())
    }
}

impl HidTransport for FakeTransport {
    fn enumerate_candidates(&self) -> Vec<Candidate> {
        self.candidates.clone()
    }
    fn open_candidate(&self, _candidate: &Candidate) -> Result<Box<dyn HidSession>, String> {
        *self.opened.borrow_mut() += 1;
        if self.open_fails {
            return Err("fake open failure".into());
        }
        Ok(Box::new(FakeSession {
            reports: Rc::clone(&self.reports),
            fail_at_packet: self.fail_at_packet,
            attempt: 0,
        }))
    }
}

#[cfg(windows)]
mod windows_transport {
    use super::*;
    use windows::core::PCWSTR;
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
        SetupDiGetDeviceInterfaceDetailW, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
        DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    };
    use windows::Win32::Devices::HumanInterfaceDevice::{
        HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetPreparsedData, HidD_GetSerialNumberString,
        HidD_SetOutputReport, HidP_GetCaps, HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS, PHIDP_PREPARSED_DATA,
        GUID_DEVINTERFACE_HID,
    };
    use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE};
    // CreateFileW comes from windows-sys (already enabled features): the
    // windows-crate entry is gated behind Win32_Security, which D2 does
    // not allow adding. The raw handle converts into windows::HANDLE.
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW as SysCreateFileW, FILE_SHARE_READ as SYS_FILE_SHARE_READ,
        FILE_SHARE_WRITE as SYS_FILE_SHARE_WRITE, OPEN_EXISTING as SYS_OPEN_EXISTING,
    };

    // Tie the pure predicate constant to the windows crate value.
    const _: () = assert!(HIDP_STATUS_SUCCESS.0 == HIDP_STATUS_SUCCESS_VALUE);

    /// Production session: HidD_SetOutputReport only (D8) - no read-drain,
    /// no hidapi. UNVERIFIED-on-hardware vs OpenRGB's hid_read-after-write.
    pub struct WindowsSession {
        handle: HANDLE,
    }

    impl HidSession for WindowsSession {
        fn write_report(&mut self, report: &[u8; 65]) -> Result<(), String> {
            let ok = unsafe {
                HidD_SetOutputReport(self.handle, report.as_ptr() as *const core::ffi::c_void, 65)
            };
            if ok {
                Ok(())
            } else {
                Err("HidD_SetOutputReport failed".into())
            }
        }
    }

    impl Drop for WindowsSession {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }

    fn open_handle(path: &str) -> Option<HANDLE> {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let raw = unsafe {
            SysCreateFileW(
                wide.as_ptr(),
                (GENERIC_READ | GENERIC_WRITE).0,
                SYS_FILE_SHARE_READ | SYS_FILE_SHARE_WRITE,
                std::ptr::null(),
                SYS_OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if raw.is_null() || raw as isize == -1 {
            None
        } else {
            Some(HANDLE(raw))
        }
    }

    /// Attributes/caps filter for one opened handle; returns the serial
    /// when HidD_GetSerialNumberStringW yields a non-empty string.
    /// HidD_GetSerialNumberString is the windows-rs name for the W entry.
    fn controller_serial(handle: HANDLE) -> Option<Option<String>> {
        let mut attributes = HIDD_ATTRIBUTES { Size: std::mem::size_of::<HIDD_ATTRIBUTES>() as u32, ..Default::default() };
        if !unsafe { HidD_GetAttributes(handle, &mut attributes) }
            || attributes.VendorID != CONTROLLER_VID
            || attributes.ProductID != CONTROLLER_PID
        {
            return None;
        }
        let mut serial: Option<String> = None;
        let mut buffer = [0u16; 128];
        if unsafe { HidD_GetSerialNumberString(handle, buffer.as_mut_ptr() as *mut core::ffi::c_void, buffer.len() as u32) } {
            let text = String::from_utf16_lossy(&buffer);
            let trimmed = text.trim_matches('\0');
            if !trimmed.is_empty() {
                serial = Some(trimmed.to_owned());
            }
        }
        let mut preparsed: PHIDP_PREPARSED_DATA = unsafe { std::mem::zeroed() };
        if !unsafe { HidD_GetPreparsedData(handle, &mut preparsed) } {
            return None;
        }
        let mut caps = HIDP_CAPS::default();
        let status = unsafe { HidP_GetCaps(preparsed, &mut caps) };
        unsafe {
            let _ = HidD_FreePreparsedData(preparsed);
        }
        if !caps_accepted(status.0, caps.UsagePage) {
            return None;
        }
        // Some(serial) = controller confirmed; outer None = not ours.
        Some(serial)
    }

    fn is_controller(handle: HANDLE) -> Option<Option<String>> {
        controller_serial(handle)
    }

    /// SetupDi HID interface enumeration filtered by attributes
    /// (VID 0x2516 / PID 0x01B5) and caps (usage page 0xFF00). Sends no
    /// reports; handles are closed before returning.
    pub fn enumerate_windows() -> Vec<Candidate> {
        let mut candidates = Vec::new();
        let set = unsafe {
            match SetupDiGetClassDevsW(
                Some(&GUID_DEVINTERFACE_HID),
                PCWSTR::null(),
                None,
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            ) {
                Ok(set) => set,
                Err(_) => return candidates,
            }
        };
        let mut index = 0u32;
        loop {
            let mut iface = SP_DEVICE_INTERFACE_DATA::default();
            iface.cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
            if unsafe { SetupDiEnumDeviceInterfaces(set, None, &GUID_DEVINTERFACE_HID, index, &mut iface) }.is_err() {
                break;
            }
            index += 1;
            let mut required: u32 = 0;
            let _ = unsafe {
                SetupDiGetDeviceInterfaceDetailW(set, &iface, None, 0, Some(&mut required), None)
            };
            if required == 0 {
                continue;
            }
            // u32-backed buffer: the detail struct u32 cbSize write needs
            // 4-byte alignment (a Vec<u16> only guarantees 2).
            let mut buffer = vec![0u32; ((required as usize) + 3) / 4 + 1];
            let detail = buffer.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            unsafe {
                (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            }
            let buffer_bytes = (buffer.len() * 4) as u32;
            if unsafe {
                SetupDiGetDeviceInterfaceDetailW(set, &iface, Some(detail), buffer_bytes, Some(&mut required), None)
            }
            .is_err()
            {
                continue;
            }
            let words: &[u16] = unsafe { std::slice::from_raw_parts(buffer.as_ptr() as *const u16, buffer.len() * 2) };
            let path = device_path_from_detail_words(words);
            if path.is_empty() {
                continue;
            }
            let Some(handle) = open_handle(&path) else { continue; };
            let serial = is_controller(handle);
            unsafe {
                let _ = CloseHandle(handle);
            }
            if let Some(serial) = serial {
                candidates.push(Candidate { path, vid: CONTROLLER_VID, pid: CONTROLLER_PID, serial });
            }
        }
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(set);
        }
        candidates
    }

    pub struct WindowsTransport;

    impl HidTransport for WindowsTransport {
        fn enumerate_candidates(&self) -> Vec<Candidate> {
            enumerate_windows()
        }
        fn open_candidate(&self, candidate: &Candidate) -> Result<Box<dyn HidSession>, String> {
            let handle = open_handle(&candidate.path)
                .ok_or_else(|| "could not open path".to_owned())?;
            Ok(Box::new(WindowsSession { handle }))
        }
    }
}

#[cfg(windows)]
use windows_transport::WindowsTransport;

#[cfg(not(windows))]
struct WindowsTransport;

#[cfg(not(windows))]
impl HidTransport for WindowsTransport {
    fn enumerate_candidates(&self) -> Vec<Candidate> {
        Vec::new()
    }
    fn open_candidate(&self, _candidate: &Candidate) -> Result<Box<dyn HidSession>, String> {
        Err("only available on Windows".into())
    }
}

/// Channel-prefixed invalid-payload error for the strict parsers below.
fn invalid_payload(channel: &str) -> String {
    format!("{channel}: invalid payload")
}

/// Integral wire number in `0..=max`; rejects fractions, special
/// numbers, out-of-range, and every non-number value.
fn int_channel(value: &WireValue, channel: &str, max: u64) -> Result<u8, String> {
    let WireValue::Number(number) = value else {
        return Err(invalid_payload(channel));
    };
    let Some(unsigned) = number.as_u64().filter(|v| *v <= max) else {
        return Err(invalid_payload(channel));
    };
    u8::try_from(unsigned).map_err(|_| invalid_payload(channel).to_string())
}

fn object_entries<'a>(value: &'a WireValue, channel: &str) -> Result<&'a [(String, WireValue)], String> {
    let WireValue::Object(entries) = value else {
        return Err(invalid_payload(channel));
    };
    Ok(entries)
}

/// Parse one `{r, g, b}` colour object (channels 0..=255).
fn parse_colour_obj(value: &WireValue, channel: &str) -> Result<[u8; 3], String> {
    let entries = object_entries(value, channel)?;
    if entries.len() != 3 {
        return Err(invalid_payload(channel));
    }
    let mut colour = [0u8; 3];
    let mut seen = HashSet::new();
    for (key, channel_value) in entries {
        let slot = match key.as_str() {
            "r" => 0,
            "g" => 1,
            "b" => 2,
            _ => return Err(invalid_payload(channel)),
        };
        if !seen.insert(slot) {
            return Err(invalid_payload(channel));
        }
        colour[slot] = int_channel(channel_value, channel, 255)?;
    }
    Ok(colour)
}

fn parse_onoff(entries: &[(String, WireValue)], channel: &str) -> Result<bool, String> {
    for (key, value) in entries {
        if key == "on" {
            return match value {
                WireValue::Bool(on) => Ok(*on),
                _ => Err(invalid_payload(channel)),
            };
        }
    }
    Err(invalid_payload(channel))
}

/// Parse one RGB zone object: exactly `{on, colour, brightness}`.
fn parse_rgb_zone(value: &WireValue, channel: &str) -> Result<RgbZoneState, String> {
    let entries = object_entries(value, channel)?;
    if entries.len() != 3 {
        return Err(invalid_payload(channel));
    }
    let mut colour: Option<[u8; 3]> = None;
    let mut brightness: Option<u8> = None;
    for (key, entry) in entries {
        match key.as_str() {
            "on" => {}
            "colour" if colour.is_none() => colour = Some(parse_colour_obj(entry, channel)?),
            "brightness" if brightness.is_none() => brightness = Some(int_channel(entry, channel, 100)?),
            _ => return Err(invalid_payload(channel)),
        }
    }
    Ok(RgbZoneState {
        on: parse_onoff(entries, channel)?,
        colour: colour.ok_or_else(|| invalid_payload(channel))?,
        brightness: brightness.ok_or_else(|| invalid_payload(channel))?,
    })
}

/// Parse the logo zone object: exactly `{on, brightness}` (a colour
/// key is invalid — the logo LED is white-only).
fn parse_logo_zone(value: &WireValue, channel: &str) -> Result<LogoZoneState, String> {
    let entries = object_entries(value, channel)?;
    if entries.len() != 2 {
        return Err(invalid_payload(channel));
    }
    let mut brightness: Option<u8> = None;
    for (key, entry) in entries {
        match key.as_str() {
            "on" => {}
            "brightness" if brightness.is_none() => brightness = Some(int_channel(entry, channel, 100)?),
            _ => return Err(invalid_payload(channel)),
        }
    }
    Ok(LogoZoneState {
        on: parse_onoff(entries, channel)?,
        brightness: brightness.ok_or_else(|| invalid_payload(channel))?,
    })
}

/// Parse a zones object `Z`: exactly `{fan1, fan2, back, ring, logo}`.
pub fn parse_zones_value(value: &WireValue, channel: &str) -> Result<ZonesState, String> {
    let entries = object_entries(value, channel)?;
    if entries.len() != 5 {
        return Err(invalid_payload(channel));
    }
    let mut fan1: Option<RgbZoneState> = None;
    let mut fan2: Option<RgbZoneState> = None;
    let mut back: Option<RgbZoneState> = None;
    let mut ring: Option<RgbZoneState> = None;
    let mut logo: Option<LogoZoneState> = None;
    for (key, entry) in entries {
        match key.as_str() {
            "fan1" if fan1.is_none() => fan1 = Some(parse_rgb_zone(entry, channel)?),
            "fan2" if fan2.is_none() => fan2 = Some(parse_rgb_zone(entry, channel)?),
            "back" if back.is_none() => back = Some(parse_rgb_zone(entry, channel)?),
            "ring" if ring.is_none() => ring = Some(parse_rgb_zone(entry, channel)?),
            "logo" if logo.is_none() => logo = Some(parse_logo_zone(entry, channel)?),
            _ => return Err(invalid_payload(channel)),
        }
    }
    Ok(ZonesState {
        fan1: fan1.ok_or_else(|| invalid_payload(channel))?,
        fan2: fan2.ok_or_else(|| invalid_payload(channel))?,
        back: back.ok_or_else(|| invalid_payload(channel))?,
        ring: ring.ok_or_else(|| invalid_payload(channel))?,
        logo: logo.ok_or_else(|| invalid_payload(channel))?,
    })
}

/// Parse `intel-rgb-set` args: exactly one object `{zones: Z}`. The
/// legacy `{r, g, b}` colour shape is rejected (no Electron consumer).
fn parse_zones_args(args: &Value, channel: &str) -> Result<ZonesState, String> {
    let WireValue::Array(items) = decode(args).map_err(|_| invalid_payload(channel))? else {
        return Err(invalid_payload(channel));
    };
    if items.len() != 1 {
        return Err(invalid_payload(channel));
    }
    let entries = object_entries(&items[0], channel)?;
    if entries.len() != 1 || entries[0].0 != "zones" {
        return Err(invalid_payload(channel));
    }
    parse_zones_value(&entries[0].1, channel)
}

/// Parse `intel-rgb-effect-play` args: `{effect, targets, speed,
/// colour?, zones, restoreZones}` — colour present iff breathe.
fn parse_effect_play(args: &Value) -> Result<StreamParams, String> {
    let channel = "intel-rgb-effect-play";
    let WireValue::Array(items) = decode(args).map_err(|_| invalid_payload(channel))? else {
        return Err(invalid_payload(channel));
    };
    if items.len() != 1 {
        return Err(invalid_payload(channel));
    }
    let entries = object_entries(&items[0], channel)?;
    let mut effect: Option<EffectId> = None;
    let mut targets: Option<Vec<ZoneId>> = None;
    let mut speed: Option<u8> = None;
    let mut colour: Option<Option<[u8; 3]>> = None;
    let mut zones: Option<ZonesState> = None;
    let mut restore_zones: Option<ZonesState> = None;
    for (key, entry) in entries {
        match key.as_str() {
            "effect" if effect.is_none() => {
                let WireValue::String(name) = entry else { return Err(invalid_payload(channel)) };
                effect = Some(EffectId::from_wire(name).ok_or_else(|| invalid_payload(channel))?);
            }
            "targets" if targets.is_none() => {
                let WireValue::Array(list) = entry else { return Err(invalid_payload(channel)) };
                if list.is_empty() {
                    return Err(invalid_payload(channel));
                }
                let mut seen = HashSet::new();
                let mut parsed = Vec::with_capacity(list.len());
                for item in list {
                    let WireValue::String(name) = item else { return Err(invalid_payload(channel)) };
                    let zone = ZoneId::from_wire(name).ok_or_else(|| invalid_payload(channel))?;
                    if !seen.insert(zone) {
                        return Err(invalid_payload(channel));
                    }
                    parsed.push(zone);
                }
                targets = Some(parsed);
            }
            "speed" if speed.is_none() => {
                let value = int_channel(entry, channel, 10)?;
                if value == 0 {
                    return Err(invalid_payload(channel));
                }
                speed = Some(value);
            }
            "colour" if colour.is_none() => {
                colour = Some(Some(parse_colour_obj(entry, channel)?));
            }
            "zones" if zones.is_none() => zones = Some(parse_zones_value(entry, channel)?),
            "restoreZones" if restore_zones.is_none() => restore_zones = Some(parse_zones_value(entry, channel)?),
            _ => return Err(invalid_payload(channel)),
        }
    }
    let effect = effect.ok_or_else(|| invalid_payload(channel))?;
    // Colour is required for breathe and forbidden for rainbow.
    let colour = match (effect, colour) {
        (EffectId::Breathe, Some(Some(colour))) => Some(colour),
        (EffectId::Rainbow, None) => None,
        _ => return Err(invalid_payload(channel)),
    };
    Ok(StreamParams {
        effect,
        targets: targets.ok_or_else(|| invalid_payload(channel))?,
        speed: speed.ok_or_else(|| invalid_payload(channel))?,
        colour,
        zones: zones.ok_or_else(|| invalid_payload(channel))?,
        restore_zones: restore_zones.ok_or_else(|| invalid_payload(channel))?,
    })
}

/// Parse empty-array args (`intel-rgb-status` and the effect
/// stop/status channels): exactly the empty wire array.
fn parse_empty_args_for(args: &Value, channel: &str) -> Result<(), String> {
    match decode(args) {
        Ok(WireValue::Array(items)) if items.is_empty() => Ok(()),
        _ => Err(invalid_payload(channel)),
    }
}

fn parse_empty_args(args: &Value) -> Result<(), String> {
    parse_empty_args_for(args, "intel-rgb-status")
}
/// Host-streamed effect identity (closed set).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectId {
    Breathe,
    Rainbow,
}

impl EffectId {
    pub fn from_wire(name: &str) -> Option<EffectId> {
        match name {
            "breathe" => Some(EffectId::Breathe),
            "rainbow" => Some(EffectId::Rainbow),
            _ => None,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            EffectId::Breathe => "breathe",
            EffectId::Rainbow => "rainbow",
        }
    }
}

/// Snapshot parameters for one Play (captured at click time, R-16).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamParams {
    pub effect: EffectId,
    pub targets: Vec<ZoneId>,
    pub speed: u8,
    pub colour: Option<[u8; 3]>,
    pub zones: ZonesState,
    pub restore_zones: ZonesState,
}

/// How a stream thread ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamOutcome {
    StoppedRestored,
    Failed { stage: String },
    RestoreFailed { stage: String },
}

/// Cooperative stop signal shared with the stream thread.
pub type StopFlag = std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>;

pub fn new_stop_flag() -> StopFlag {
    std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()))
}

pub fn request_stop(flag: &StopFlag) {
    let (lock, cvar) = &**flag;
    if let Ok(mut stopped) = lock.lock() {
        *stopped = true;
    }
    cvar.notify_all();
}

pub fn stop_requested(flag: &StopFlag) -> bool {
    flag.0.lock().map(|stopped| *stopped).unwrap_or(false)
}

/// Clock seam for the stream loop: production uses `RealClock`,
/// tests use a fake clock with virtual sleep/advance.
pub trait StreamClock {
    fn now_ms(&self) -> u64;
    /// Block until `deadline_ms` (clock time) or stop; true iff stopped.
    fn wait_until(&self, deadline_ms: u64, stop: &StopFlag) -> bool;
}

/// Production clock: monotonic elapsed since construction.
pub struct RealClock {
    start: std::time::Instant,
}

impl RealClock {
    pub fn new() -> Self {
        Self { start: std::time::Instant::now() }
    }
}

impl Default for RealClock {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamClock for RealClock {
    fn now_ms(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
    fn wait_until(&self, deadline_ms: u64, stop: &StopFlag) -> bool {
        let (lock, cvar) = &**stop;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if *guard {
                return true;
            }
            let now = self.now_ms();
            if now >= deadline_ms {
                return false;
            }
            let wait = std::time::Duration::from_millis(deadline_ms - now);
            guard = cvar.wait_timeout(guard, wait).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

/// Effect period in ms for a unitless ArcPower speed step 1..=10
/// (never an Intel unit): `(11 - speed) * 1000`.
pub fn effect_period_ms(speed: u8) -> u64 {
    let speed = speed.clamp(1, 10) as u64;
    (11 - speed) * 1000
}

/// Breathe cosine level: 1.0 at t=0, 0.0 at half period.
fn breathe_level(t_ms: u64, period_ms: u64) -> f64 {
    if period_ms == 0 {
        return 1.0;
    }
    let phase = (t_ms % period_ms) as f64 / period_ms as f64;
    (0.5 + 0.5 * (2.0 * std::f64::consts::PI * phase).cos()).clamp(0.0, 1.0)
}

fn round_channel(component: f64) -> u8 {
    (component * 255.0 + 0.5).floor().clamp(0.0, 255.0) as u8
}

/// Hexcone HSV (S=V=1) hue in degrees to RGB bytes (spec §7 sectors).
fn hue_to_rgb(hue: f64) -> [u8; 3] {
    let hue = hue.rem_euclid(360.0);
    let x = 1.0 - ((hue / 60.0) % 2.0 - 1.0).abs();
    let sector = (hue / 60.0).floor() as u32 % 6;
    let components = match sector {
        0 => (1.0, x, 0.0),
        1 => (x, 1.0, 0.0),
        2 => (0.0, 1.0, x),
        3 => (0.0, x, 1.0),
        4 => (x, 0.0, 1.0),
        _ => (1.0, 0.0, x),
    };
    [round_channel(components.0), round_channel(components.1), round_channel(components.2)]
}

fn scaled_colour(colour: [u8; 3], brightness: u8) -> [u8; 3] {
    [
        scale_channel(colour[0], brightness),
        scale_channel(colour[1], brightness),
        scale_channel(colour[2], brightness),
    ]
}

/// The 91 frame entries for `params` at time `t_ms`, in ALL_LED_IDS
/// order. Non-target zones hold their static (zones payload) state;
/// targeted zones override on/off with the effect waveform.
fn frame_entries(params: &StreamParams, t_ms: u64) -> Vec<(u8, [u8; 3])> {
    let period = effect_period_ms(params.speed);
    let mut entries = Vec::with_capacity(91);
    for zone in ZoneId::ALL {
        let targeted = params.targets.contains(&zone);
        if zone.is_white() {
            let logo = params.zones.logo;
            let value = if targeted {
                let level = breathe_level(t_ms, period);
                let base = scale_channel(255, logo.brightness) as f64;
                (base * level + 0.5).floor().clamp(0.0, 255.0) as u8
            } else if logo.on {
                scale_channel(255, logo.brightness)
            } else {
                0
            };
            entries.push((LOGO_LED_ID, [value, 0, 0]));
            continue;
        }
        let state = params.zones.rgb_zone(zone).expect("rgb zone");
        for (k, id) in zone.led_ids().iter().enumerate() {
            let colour = if !targeted {
                if state.on { scaled_colour(state.colour, state.brightness) } else { [0, 0, 0] }
            } else {
                match params.effect {
                    EffectId::Breathe => {
                        let base_colour = params.colour.unwrap_or([255, 255, 255]);
                        let level = breathe_level(t_ms, period);
                        let scaled = scaled_colour(base_colour, state.brightness);
                        scaled.map(|c| (c as f64 * level + 0.5).floor().clamp(0.0, 255.0) as u8)
                    }
                    EffectId::Rainbow => {
                        let n = zone.led_count() as f64;
                        let phase = if period == 0 { 0.0 } else { (t_ms % period) as f64 / period as f64 };
                        let hue = (360.0 * phase + k as f64 * 360.0 / n).rem_euclid(360.0);
                        scaled_colour(hue_to_rgb(hue), state.brightness)
                    }
                }
            };
            entries.push((*id, colour));
        }
    }
    entries
}

/// Send the restore sequence on the streaming session (exactly once,
/// by the stream thread itself before dropping the session).
fn restore_on_session(session: &mut dyn HidSession, params: &StreamParams) -> StreamOutcome {
    let sequence = pack_sequence(&static_entries(&params.restore_zones)).expect("91 entries pack");
    match send_sequence_stage(session, &sequence) {
        Ok(()) => StreamOutcome::StoppedRestored,
        Err(stage) => StreamOutcome::RestoreFailed { stage },
    }
}

/// The stream loop. Enumeration/selection/open happen here (inside the
/// calling thread — production spawns this on a dedicated thread so no
/// HANDLE crosses threads). Writes frame t=0 immediately, then ticks
/// every 100ms on deadline scheduling (missed ticks are dropped,
/// never queued). Each frame is a full proven sequence (enable every\n/// frame). First write failure aborts the frame and terminates with\n/// no restore attempt. `ready` (Play only) reports frame-0 success or\n/// the open/first-frame failure without the loop continuing\n/// on failure.
pub fn run_stream<T: HidTransport, C: StreamClock>(
    transport: &T,
    clock: &C,
    stop: &StopFlag,
    params: &StreamParams,
    ready: Option<&std::sync::mpsc::Sender<Result<(), String>>>,
) -> StreamOutcome {
    let mut session = match open_selected(transport, "intel-rgb-effect-play") {
        Ok(session) => session,
        Err(message) => {
            if let Some(tx) = ready {
                let _ = tx.send(Err(message));
            }
            return StreamOutcome::Failed { stage: "open".to_owned() };
        }
    };
    let start_ms = clock.now_ms();
    let mut ready_sent = false;
    let mut frame_index: u64 = 0;
    loop {
        let t_ms = clock.now_ms();
        let sequence = pack_sequence(&frame_entries(params, t_ms)).expect("91 entries pack");
        if let Err(stage) = send_sequence_stage(&mut *session, &sequence) {
            if !ready_sent {
                if let Some(tx) = ready {
                    let _ = tx.send(Err(format!("intel-rgb-effect-play: write failed at {stage}")));
                }
            }
            return StreamOutcome::Failed { stage };
        }
        if !ready_sent {
            ready_sent = true;
            if let Some(tx) = ready {
                let _ = tx.send(Ok(()));
            }
        }
        if stop_requested(stop) {
            return restore_on_session(&mut *session, params);
        }
        frame_index += 1;
        let now = clock.now_ms();
        let mut next_k = frame_index;
        while start_ms + next_k * 100 <= now {
            next_k += 1;
        }
        if clock.wait_until(start_ms + next_k * 100, stop) {
            return restore_on_session(&mut *session, params);
        }
    }
}

/// Stream UI state latched in the control slot. `Stopping` is
/// internal only: a stop join is in flight but not yet settled.
/// Readers/guards always treat it as playing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectState {
    Stopped,
    Playing,
    Stopping,
    Failed,
}

fn control_is_playing(control: &StreamControl) -> bool {
    matches!(control.state, EffectState::Playing | EffectState::Stopping)
}

struct StreamControl {
    stop: StopFlag,
    handle: Option<std::thread::JoinHandle<StreamOutcome>>,
    effect: EffectId,
    state: EffectState,
}

static STREAM_CONTROL: std::sync::OnceLock<std::sync::Mutex<Option<StreamControl>>> = std::sync::OnceLock::new();

fn stream_control() -> &'static std::sync::Mutex<Option<StreamControl>> {
    STREAM_CONTROL.get_or_init(|| std::sync::Mutex::new(None))
}

/// Join a finished stream thread and latch its outcome.
fn reconcile_stream_control(slot: &mut Option<StreamControl>) {
    let finished = matches!(slot, Some(control) if control.state == EffectState::Playing && control.handle.as_ref().is_some_and(|h| h.is_finished()));
    if finished {
        let mut control = slot.take().expect("checked above");
        let outcome = control.handle.take().expect("finished handle").join();
        control.state = match outcome {
            Ok(StreamOutcome::Failed { .. }) | Ok(StreamOutcome::RestoreFailed { .. }) | Err(_) => EffectState::Failed,
            Ok(StreamOutcome::StoppedRestored) => EffectState::Stopped,
        };
        *slot = Some(control);
    }
}

/// `(state, effect)` for status replies and the set-while-playing guard.
fn effect_snapshot() -> (EffectState, Option<EffectId>) {
    let mut slot = stream_control().lock().unwrap_or_else(|e| e.into_inner());
    reconcile_stream_control(&mut slot);
    match &*slot {
        Some(control) if control_is_playing(control) => (EffectState::Playing, Some(control.effect)),
        Some(control) if control.state == EffectState::Failed => (EffectState::Failed, Some(control.effect)),
        _ => (EffectState::Stopped, None),
    }
}

fn effect_status_value() -> Value {
    let (state, effect) = effect_snapshot();
    json!({
        "state": match state {
            EffectState::Stopped => "stopped",
            EffectState::Playing | EffectState::Stopping => "playing",
            EffectState::Failed => "failed",
        },
        "effect": effect.map(|e| e.as_str()),
    })
}

/// Spawn the stream thread and block until frame 0 lands (or fails).
/// The control lock is held across spawn + recv: a racing set either
/// completes before Play or is refused `effect playing` — never
/// interleaved. Open failures latch nothing; first-frame failures
/// latch `failed`.
fn start_stream_with<T, C>(transport: T, clock: C, params: StreamParams) -> Result<(), String>
where
    T: HidTransport + Send + 'static,
    C: StreamClock + Send + 'static,
{
    let effect = params.effect;
    let mut slot = stream_control().lock().unwrap_or_else(|e| e.into_inner());
    reconcile_stream_control(&mut slot);
    if matches!(&*slot, Some(control) if control_is_playing(control)) {
        return Err("intel-rgb-effect-play: already playing".into());
    }
    let stop = new_stop_flag();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let thread_stop = std::sync::Arc::clone(&stop);
    let handle = std::thread::spawn(move || {
        run_stream(&transport, &clock, &thread_stop, &params, Some(&ready_tx))
    });
    match ready_rx.recv() {
        Ok(Ok(())) => {
            *slot = Some(StreamControl { stop, handle: Some(handle), effect, state: EffectState::Playing });
            Ok(())
        }
        Ok(Err(message)) => {
            let _ = handle.join();
            let first_frame_failed = message.contains(": write failed at ");
            *slot = if first_frame_failed {
                Some(StreamControl { stop, handle: None, effect, state: EffectState::Failed })
            } else {
                None
            };
            Err(message)
        }
        Err(_) => {
            let _ = handle.join();
            *slot = Some(StreamControl { stop, handle: None, effect, state: EffectState::Failed });
            Err("intel-rgb-effect-play: write failed at enable".into())
        }
    }
}

/// Settle a finished stop join into the slot — but only if the slot
/// still holds the SAME control (stop-flag identity). A newer control
/// seeded meanwhile (its `Arc` differs) is never clobbered/cleared.
fn settle_stop_completion(slot: &mut Option<StreamControl>, identity: &StopFlag, effect: EffectId, failed: bool) {
    let still_ours = matches!(&*slot, Some(control) if std::sync::Arc::ptr_eq(&control.stop, identity));
    if !still_ours {
        return;
    }
    *slot = if failed {
        Some(StreamControl { stop: std::sync::Arc::clone(identity), handle: None, effect, state: EffectState::Failed })
    } else {
        None
    };
}

/// Stop the stream: signal + join; the thread itself writes the single
/// restore sequence on its still-open session before dropping it.
/// While the join is in flight the slot sits in `Stopping`, which
/// readers/guards treat as playing. Stopped/failed are idempotent
/// no-ops (and clear a latched failure) with zero reports; a second
/// concurrent stop is a no-op that leaves the in-flight slot intact.
fn stop_stream_control() -> Result<Value, String> {
    let (stop, handle, effect) = {
        let mut slot = stream_control().lock().unwrap_or_else(|e| e.into_inner());
        reconcile_stream_control(&mut slot);
        match &mut *slot {
            Some(control) if control.state == EffectState::Playing => {
                control.state = EffectState::Stopping;
                (
                    std::sync::Arc::clone(&control.stop),
                    control.handle.take().expect("playing stream has a handle"),
                    control.effect,
                )
            }
            Some(control) if control.state == EffectState::Stopping => {
                return Ok(json!({"playing": false, "restored": false}));
            }
            _ => {
                *slot = None;
                return Ok(json!({"playing": false, "restored": false}));
            }
        }
    };
    request_stop(&stop);
    let outcome = handle.join();
    match outcome {
        Ok(StreamOutcome::StoppedRestored) => {
            if let Ok(mut slot) = stream_control().lock() {
                settle_stop_completion(&mut slot, &stop, effect, false);
            }
            Ok(json!({"playing": false, "restored": true}))
        }
        Ok(StreamOutcome::RestoreFailed { stage }) | Ok(StreamOutcome::Failed { stage }) => {
            if let Ok(mut slot) = stream_control().lock() {
                settle_stop_completion(&mut slot, &stop, effect, true);
            }
            Err(format!("intel-rgb-effect-stop: write failed at {stage}"))
        }
        Err(_) => {
            if let Ok(mut slot) = stream_control().lock() {
                settle_stop_completion(&mut slot, &stop, effect, true);
            }
            Err("intel-rgb-effect-stop: write failed at enable".into())
        }
    }
}
/// The five native Intel LE RGB channels, claimed unconditionally
/// beside `rgb-vendor-*` by the service layer: mock sessions and
/// non-Windows hosts get honest answers here instead of the
/// compatibility service. Status channels send zero reports; static
/// set re-enumerates + selects every call and is refused while an
/// effect streams; Play opens its session inside the stream thread.
pub fn invoke(channel: &str, args: &Value, mock_mode: bool) -> Result<Value, String> {
    match channel {
        "intel-rgb-status" => {
            parse_empty_args(args)?;
            if mock_mode {
                return Ok(json!({"state": "controller-not-found"}));
            }
            #[cfg(not(windows))]
            {
                return Err("intel-rgb-status: only available on Windows".into());
            }
            #[cfg(windows)]
            {
                let state = status_state(&WindowsTransport);
                Ok(json!({"state": state}))
            }
        }
        "intel-rgb-set" => {
            let zones = parse_zones_args(args, channel)?;
            if mock_mode {
                return Err("intel-rgb-set: not available in mock mode".into());
            }
            #[cfg(not(windows))]
            {
                let _ = zones;
                return Err("intel-rgb-set: only available on Windows".into());
            }
            #[cfg(windows)]
            {
                // Hold the control lock across check + apply: a racing
                // Play either already owns the stream (refused here) or
                // waits until this static apply completes.
                let mut control = stream_control().lock().unwrap_or_else(|e| e.into_inner());
                reconcile_stream_control(&mut control);
                if matches!(&*control, Some(c) if control_is_playing(c)) {
                    return Err("intel-rgb-set: effect playing".into());
                }
                apply_zones_with(&WindowsTransport, &zones)?;
                Ok(json!({"applied": true}))
            }
        }
        "intel-rgb-effect-play" => {
            let params = parse_effect_play(args)?;
            if mock_mode {
                return Err("intel-rgb-effect-play: not available in mock mode".into());
            }
            #[cfg(not(windows))]
            {
                let _ = params;
                return Err("intel-rgb-effect-play: only available on Windows".into());
            }
            #[cfg(windows)]
            {
                let effect = params.effect.as_str();
                start_stream_with(WindowsTransport, RealClock::new(), params)?;
                Ok(json!({"playing": true, "effect": effect}))
            }
        }
        "intel-rgb-effect-stop" => {
            parse_empty_args_for(args, channel)?;
            if mock_mode {
                return Ok(json!({"playing": false, "restored": false}));
            }
            #[cfg(not(windows))]
            {
                return Ok(json!({"playing": false, "restored": false}));
            }
            #[cfg(windows)]
            {
                stop_stream_control()
            }
        }
        "intel-rgb-effect-status" => {
            parse_empty_args_for(args, channel)?;
            if mock_mode {
                return Ok(json!({"state": "stopped", "effect": null}));
            }
            #[cfg(not(windows))]
            {
                return Ok(json!({"state": "stopped", "effect": null}));
            }
            #[cfg(windows)]
            {
                Ok(effect_status_value())
            }
        }
        _ => Err(format!("{channel}: unknown channel")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn wire_colour(value: Value) -> Value {
        super::super::wire::encode_args_with_one(&value).unwrap()
    }

    fn expected65(prefix: &[u8]) -> [u8; 65] {
        let mut packet = [0u8; 65];
        packet[..prefix.len()].copy_from_slice(prefix);
        packet
    }

    #[test]
    fn v1_enable_packet() {
        assert_eq!(enable_packet(), expected65(&[0x00, 0x41, 0x03]));
    }

    #[test]
    fn v2_apply_packet() {
        assert_eq!(apply_packet(), expected65(&[0x00, 0x51, 0x28]));
    }

    #[test]
    fn v3_direct_one_led() {
        let packet = direct_packet(&[(0x00, [0xFF, 0x00, 0x00])]).unwrap();
        assert_eq!(packet, expected65(&[0x00, 0xC0, 0x01, 0x01, 0x00, 0x00, 0xFF, 0x00, 0x00]));
    }

    #[test]
    fn v4_direct_two_leds() {
        let packet = direct_packet(&[(0x01, [0x00, 0xFF, 0x00]), (0x04, [0x00, 0x00, 0xFF])]).unwrap();
        assert_eq!(
            packet,
            expected65(&[0x00, 0xC0, 0x01, 0x02, 0x00, 0x01, 0x00, 0xFF, 0x00, 0x04, 0x00, 0x00, 0xFF])
        );
    }

    #[test]
    fn v5_logo_uses_max_channel() {
        let packet = direct_packet(&[(0x96, [0x12, 0xFF, 0x34])]).unwrap();
        assert_eq!(packet, expected65(&[0x00, 0xC0, 0x01, 0x01, 0x00, 0x96, 0xFF, 0x00, 0x00]));
    }

    #[test]
    fn v6_logo_uses_max_channel_small() {
        let packet = direct_packet(&[(0x96, [0x0A, 0x14, 0x1E])]).unwrap();
        assert_eq!(packet, expected65(&[0x00, 0xC0, 0x01, 0x01, 0x00, 0x96, 0x1E, 0x00, 0x00]));
    }

    #[test]
    fn v7_logo_black_is_all_zero() {
        // UNVERIFIED-on-hardware: all-zero = off vs black (see module docs).
        let packet = direct_packet(&[(0x96, [0x00, 0x00, 0x00])]).unwrap();
        assert_eq!(packet, expected65(&[0x00, 0xC0, 0x01, 0x01, 0x00, 0x96, 0x00, 0x00, 0x00]));
    }

    #[test]
    fn direct_packet_rejects_empty_and_overfull() {
        assert!(direct_packet(&[]).is_err());
        let sixteen: Vec<(u8, [u8; 3])> = (0..16).map(|i| (i, [0, 0, 0])).collect();
        assert!(direct_packet(&sixteen).is_err());
        let fifteen: Vec<(u8, [u8; 3])> = (0..15).map(|i| (i, [1, 2, 3])).collect();
        let packet = direct_packet(&fifteen).unwrap();
        assert_eq!(packet[3], 15);
    }

    #[test]
    fn led_ids_are_91_unique_in_openrgb_zone_order() {
        assert_eq!(ALL_LED_IDS.len(), 91);
        let unique: HashSet<u8> = ALL_LED_IDS.iter().copied().collect();
        assert_eq!(unique.len(), 91, "LED ids must be unique");
        assert_eq!(&ALL_LED_IDS[0..3], &[0x01, 0x04, 0x07], "Fan 1 start");
        assert_eq!(ALL_LED_IDS[15], 0x2E, "Fan 1 last");
        assert_eq!(ALL_LED_IDS[16], 0x31, "Fan 2 start");
        assert_eq!(ALL_LED_IDS[31], 0x5E, "Fan 2 last");
        assert_eq!(ALL_LED_IDS[32], 0x02, "Back start");
        assert_eq!(ALL_LED_IDS[39], 0x17, "Back last");
        assert_eq!(ALL_LED_IDS[40], 0x00, "Ring start");
        assert_eq!(ALL_LED_IDS[89], 0x93, "Ring last");
        assert_eq!(ALL_LED_IDS[90], 0x96, "Logo");
    }

    #[test]
    fn set_sequence_is_nine_reports_final_direct_is_logo_only() {
        let sequence = build_set_sequence([0x12, 0x34, 0x56]);
        assert_eq!(sequence.len(), 9);
        assert_eq!(sequence[0], enable_packet());
        assert_eq!(sequence[8], apply_packet());
        for (index, packet) in sequence.iter().enumerate() {
            assert_eq!(packet.len(), 65);
            if (1..=7).contains(&index) {
                assert_eq!(packet[1], 0xC0);
                assert_eq!(packet[2], 0x01);
            }
        }
        let counts: Vec<u8> = sequence[1..8].iter().map(|packet| packet[3]).collect();
        assert_eq!(counts, vec![15, 15, 15, 15, 15, 15, 1]);
        let last_direct = sequence[7];
        assert_eq!(last_direct[5], 0x96, "final direct batch is the logo only");
        assert_eq!(last_direct[6], 0x56, "logo uses max channel");
        assert_eq!(last_direct[7], 0);
        assert_eq!(last_direct[8], 0);
    }

    #[test]
    fn status_selection_zero_one_many() {
        assert_eq!(status_state(&FakeTransport::new(vec![])), "controller-not-found");
        assert_eq!(
            status_state(&FakeTransport::new(vec![FakeTransport::candidate("\\\\?\\hid#a")])),
            "native-ready"
        );
        assert_eq!(
            status_state(&FakeTransport::new(vec![
                FakeTransport::candidate("\\\\?\\hid#b"),
                FakeTransport::candidate("\\\\?\\hid#a"),
            ])),
            "controller-ambiguous"
        );
    }

    #[test]
    fn fake_happy_path_sends_all_nine_in_order() {
        let transport = FakeTransport::new(vec![FakeTransport::candidate("\\\\?\\hid#a")]);
        let reports = Rc::clone(&transport.reports);
        apply_colour_with(&transport, [0xFF, 0x00, 0x00]).unwrap();
        let sent = reports.borrow();
        assert_eq!(sent.len(), 9);
        assert_eq!(sent[0], enable_packet());
        assert_eq!(sent[8], apply_packet());
        assert_eq!(*transport.opened.borrow(), 1);
    }

    #[test]
    fn fake_mid_sequence_failure_aborts_without_apply() {
        let mut transport = FakeTransport::new(vec![FakeTransport::candidate("\\\\?\\hid#a")]);
        transport.fail_at_packet = Some(3);
        let reports = Rc::clone(&transport.reports);
        let error = apply_colour_with(&transport, [1, 2, 3]).unwrap_err();
        assert!(error.contains("write failed at direct 3"), "{error}");
        let sent = reports.borrow();
        assert_eq!(sent.len(), 3, "only enable + two directs succeeded");
        assert!(!sent.iter().any(|packet| *packet == apply_packet()), "no apply after abort");
    }

    #[test]
    fn fake_enable_and_apply_failures_name_their_stage() {
        let mut transport = FakeTransport::new(vec![FakeTransport::candidate("\\\\?\\hid#a")]);
        transport.fail_at_packet = Some(0);
        assert!(apply_colour_with(&transport, [1, 2, 3]).unwrap_err().contains("write failed at enable"));
        let mut transport = FakeTransport::new(vec![FakeTransport::candidate("\\\\?\\hid#a")]);
        transport.fail_at_packet = Some(8);
        let reports = Rc::clone(&transport.reports);
        assert!(apply_colour_with(&transport, [1, 2, 3]).unwrap_err().contains("write failed at apply"));
        assert_eq!(reports.borrow().len(), 8);
    }

    #[test]
    fn fake_not_found_ambiguous_and_open_failure() {
        let empty = FakeTransport::new(vec![]);
        assert_eq!(apply_colour_with(&empty, [1, 2, 3]).unwrap_err(), "intel-rgb-set: controller not found");
        assert_eq!(*empty.opened.borrow(), 0);
        let many = FakeTransport::new(vec![
            FakeTransport::candidate("\\\\?\\hid#a"),
            FakeTransport::candidate("\\\\?\\hid#b"),
        ]);
        assert_eq!(apply_colour_with(&many, [1, 2, 3]).unwrap_err(), "intel-rgb-set: multiple controllers found");
        assert_eq!(*many.opened.borrow(), 0);
        let mut failing = FakeTransport::new(vec![FakeTransport::candidate("\\\\?\\hid#a")]);
        failing.open_fails = true;
        assert_eq!(
            apply_colour_with(&failing, [1, 2, 3]).unwrap_err(),
            "intel-rgb-set: could not open the RGB controller"
        );
    }

    fn zones_json() -> Value {
        json!({
            "fan1": {"on": true, "colour": {"r": 255, "g": 0, "b": 0}, "brightness": 100},
            "fan2": {"on": true, "colour": {"r": 0, "g": 255, "b": 0}, "brightness": 50},
            "back": {"on": false, "colour": {"r": 0, "g": 0, "b": 255}, "brightness": 100},
            "ring": {"on": true, "colour": {"r": 10, "g": 20, "b": 30}, "brightness": 33},
            "logo": {"on": true, "brightness": 50}
        })
    }

    fn zones_all(colour: [u8; 3], brightness: u8, on: bool) -> ZonesState {
        let rgb = RgbZoneState { on, colour, brightness };
        ZonesState { fan1: rgb, fan2: rgb, back: rgb, ring: rgb, logo: LogoZoneState { on, brightness } }
    }

    #[test]
    fn payload_rejection_matrix() {
        let invalid: Vec<Value> = vec![
            json!({}),
            json!([{"r": 1, "g": 2, "b": 3}]),
            json!([{"zones": {"fan1": {"on": true, "colour": {"r": 1, "g": 2, "b": 3}, "brightness": 100}}}]),
            json!([{"zone": {}}]),
            json!([null]),
            json!([1, 2, 3]),
        ];
        for value in &invalid {
            let error = invoke("intel-rgb-set", &wire_colour(value.clone()), true).unwrap_err();
            assert!(error.contains("invalid payload"), "{value}: {error}");
        }
        let mut mutations: Vec<fn(&mut Value)> = vec![
            |z| { z["logo"]["colour"] = json!({"r": 1, "g": 2, "b": 3}); },
            |z| { z["fan1"]["brightness"] = json!(101); },
            |z| { z["fan1"]["brightness"] = json!(50.5); },
            |z| { z["fan1"]["on"] = json!("yes"); },
            |z| { z["fan1"]["colour"]["r"] = json!(256); },
            |z| { z["fan1"]["colour"]["g"] = json!(null); },
            |z| { z["fan1"]["extra"] = json!(1); },
            |z| { z["ring"]["colour"] = json!([1, 2, 3]); },
            |z| { z.as_object_mut().unwrap().remove("back"); },
        ];
        for mutate in mutations.drain(..) {
            let mut zones = zones_json();
            mutate(&mut zones);
            let error = invoke("intel-rgb-set", &wire_colour(json!({"zones": zones})), true).unwrap_err();
            assert!(error.contains("invalid payload"), "{error}");
        }
        let bare = super::super::wire::encode_json(&json!({"zones": zones_json()})).unwrap();
        assert!(invoke("intel-rgb-set", &bare, true).unwrap_err().contains("invalid payload"));
        let special = json!({"t": "array", "v": [{"t": "object", "v": [["zones", {"t": "object", "v": [
            ["fan1", {"t": "object", "v": [["on", {"t": "boolean", "v": true}], ["colour", {"t": "object", "v": [["r", {"t": "number", "v": 1}], ["g", {"t": "number", "v": 2}], ["b", {"t": "number", "v": 3}]]}], ["brightness", {"t": "number", "v": "NaN"}]]}],
            ["fan2", {"t": "null"}], ["back", {"t": "null"}], ["ring", {"t": "null"}], ["logo", {"t": "null"}],
        ]}]]}]});
        let error = invoke("intel-rgb-set", &special, true).unwrap_err();
        assert!(error.contains("invalid payload"), "{error}");
    }

    #[test]
    fn effect_play_payload_rejection_matrix() {
        let base = |effect: &str| json!({
            "effect": effect, "targets": ["fan1", "logo"], "speed": 5,
            "colour": {"r": 255, "g": 0, "b": 0},
            "zones": zones_json(), "restoreZones": zones_json()
        });
        let mut bad: Vec<Value> = vec![
            base("rainbow"),
            { let mut v = base("breathe"); v.as_object_mut().unwrap().remove("colour"); v },
            { let mut v = base("breathe"); v["targets"] = json!([]); v },
            { let mut v = base("breathe"); v["targets"] = json!(["fan1", "fan1"]); v },
            { let mut v = base("breathe"); v["targets"] = json!(["chase"]); v },
            { let mut v = base("breathe"); v["speed"] = json!(0); v },
            { let mut v = base("breathe"); v["speed"] = json!(11); v },
            { let mut v = base("breathe"); v.as_object_mut().unwrap().remove("restoreZones"); v },
            base("strobe"),
        ];
        for value in bad.drain(..) {
            let error = invoke("intel-rgb-effect-play", &wire_colour(value), true).unwrap_err();
            assert!(error.contains("invalid payload"), "{error}");
        }
        let rainbow = { let mut v = base("rainbow"); v.as_object_mut().unwrap().remove("colour"); v };
        assert_eq!(
            invoke("intel-rgb-effect-play", &wire_colour(rainbow), true).unwrap_err(),
            "intel-rgb-effect-play: not available in mock mode"
        );
        assert_eq!(
            invoke("intel-rgb-effect-play", &wire_colour(base("breathe")), true).unwrap_err(),
            "intel-rgb-effect-play: not available in mock mode"
        );
    }

    #[test]
    fn mock_semantics_never_touch_transport() {
        let status = invoke("intel-rgb-status", &json!({"t": "array", "v": []}), true).unwrap();
        assert_eq!(status, json!({"state": "controller-not-found"}));
        assert!(invoke("intel-rgb-status", &wire_colour(json!(1)), true).unwrap_err().contains("invalid payload"));
        assert!(invoke("intel-rgb-status", &wire_colour(json!([1])), true).unwrap_err().contains("invalid payload"));
        let error = invoke("intel-rgb-set", &wire_colour(json!({"zones": zones_json()})), true).unwrap_err();
        assert_eq!(error, "intel-rgb-set: not available in mock mode");
        let parsed = parse_zones_args(&wire_colour(json!({"zones": zones_json()})), "intel-rgb-set").unwrap();
        assert_eq!(parsed.fan1.colour, [255, 0, 0]);
        assert_eq!(parsed.logo.brightness, 50);
        let empty = json!({"t": "array", "v": []});
        assert_eq!(
            invoke("intel-rgb-effect-status", &empty, true).unwrap(),
            json!({"state": "stopped", "effect": null})
        );
        for _ in 0..2 {
            assert_eq!(
                invoke("intel-rgb-effect-stop", &empty, true).unwrap(),
                json!({"playing": false, "restored": false})
            );
        }
        assert!(invoke("intel-rgb-effect-stop", &wire_colour(json!(1)), true).unwrap_err().contains("invalid payload"));
    }

    #[test]
    fn scale_channel_round_half_up() {
        assert_eq!(scale_channel(255, 100), 255);
        assert_eq!(scale_channel(255, 0), 0);
        assert_eq!(scale_channel(255, 50), 128);
        assert_eq!(scale_channel(128, 50), 64);
        assert_eq!(scale_channel(1, 50), 1);
        assert_eq!(scale_channel(10, 33), 3);
        assert_eq!(scale_channel(0, 100), 0);
    }

    #[test]
    fn pack_sequence_isolated_zone_counts() {
        let expected = [(ZoneId::Fan1, 4), (ZoneId::Fan2, 4), (ZoneId::Back, 3), (ZoneId::Ring, 6), (ZoneId::Logo, 3)];
        for (zone, reports) in expected {
            let entries: Vec<(u8, [u8; 3])> = zone.led_ids().iter().map(|id| (*id, [9, 9, 9])).collect();
            assert_eq!(pack_sequence(&entries).unwrap().len(), reports, "zone {}", zone.label());
        }
        assert!(pack_sequence(&[]).is_err());
    }

    #[test]
    fn build_set_sequence_wrapper_is_wire_identical() {
        for colour in [[255, 0, 0], [0x12, 0xFF, 0x34], [0, 0, 0]] {
            let entries: Vec<(u8, [u8; 3])> = ALL_LED_IDS.iter().map(|id| (id.to_owned(), colour)).collect();
            assert_eq!(build_set_sequence(colour), pack_sequence(&entries).unwrap());
        }
        let sequence = build_set_sequence([0x12, 0xFF, 0x34]);
        assert_eq!(sequence[0], enable_packet());
        assert_eq!(sequence[8], apply_packet());
        assert_eq!(sequence[7][5], 0x96);
        assert_eq!(sequence[7][6], 0xFF, "logo entry keeps the max-channel rule");
    }

    #[test]
    fn zones_static_entries_apply_scaling_off_and_logo() {
        let zones = ZonesState {
            fan1: RgbZoneState { on: true, colour: [255, 0, 0], brightness: 100 },
            fan2: RgbZoneState { on: false, colour: [0, 255, 0], brightness: 100 },
            back: RgbZoneState { on: true, colour: [0, 255, 0], brightness: 50 },
            ring: RgbZoneState { on: true, colour: [10, 20, 30], brightness: 33 },
            logo: LogoZoneState { on: true, brightness: 50 },
        };
        let entries = static_entries(&zones);
        assert_eq!(entries.len(), 91);
        assert_eq!(entries[0], (0x01, [255, 0, 0]));
        assert_eq!(entries[16], (0x31, [0, 0, 0]), "fan2 off is black");
        assert_eq!(entries[32], (0x02, [0, 128, 0]), "back scaled by brightness");
        assert_eq!(entries[90], (0x96, [128, 0, 0]), "logo white scaled by its brightness");
        let sequence = pack_sequence(&entries).unwrap();
        assert_eq!(sequence.len(), 9);
        assert_eq!(sequence[7][6], 128);
        let mut logo_off = zones;
        logo_off.logo.on = false;
        assert_eq!(static_entries(&logo_off)[90], (0x96, [0, 0, 0]));
        let transport = FakeTransport::new(vec![FakeTransport::candidate("\\\\?\\hid#a")]);
        let reports = Rc::clone(&transport.reports);
        apply_zones_with(&transport, &zones).unwrap();
        assert_eq!(*reports.borrow(), sequence);
    }

    #[test]
    fn generator_vectors_breathe_and_rainbow() {
        assert_eq!(effect_period_ms(1), 10_000);
        assert_eq!(effect_period_ms(5), 6_000);
        assert_eq!(effect_period_ms(10), 1_000);
        assert!((breathe_level(0, 6_000) - 1.0).abs() < 1e-9);
        assert!(breathe_level(3_000, 6_000).abs() < 1e-9);
        assert_eq!(hue_to_rgb(0.0), [255, 0, 0]);
        assert_eq!(hue_to_rgb(30.0), [255, 128, 0]);
        assert_eq!(hue_to_rgb(120.0), [0, 255, 0]);
        assert_eq!(hue_to_rgb(240.0), [0, 0, 255]);

        let mut params = StreamParams {
            effect: EffectId::Breathe,
            targets: vec![ZoneId::Fan1, ZoneId::Logo],
            speed: 5,
            colour: Some([200, 100, 0]),
            zones: zones_all([255, 255, 255], 100, true),
            restore_zones: zones_all([255, 255, 255], 100, true),
        };
        let at_zero = frame_entries(&params, 0);
        assert_eq!(at_zero[0], (0x01, [200, 100, 0]), "breathe t=0 full level");
        assert_eq!(at_zero[90], (0x96, [255, 0, 0]), "logo pulses white");
        let at_half = frame_entries(&params, 3_000);
        assert_eq!(at_half[0], (0x01, [0, 0, 0]), "breathe half period black");
        assert_eq!(at_half[90], (0x96, [0, 0, 0]), "logo dark at half period");
        assert_eq!(at_zero[16], (0x31, [255, 255, 255]));

        params.effect = EffectId::Rainbow;
        params.colour = None;
        let rainbow = frame_entries(&params, 0);
        assert_eq!(rainbow[0], (0x01, [255, 0, 0]), "rainbow k=0 hue 0");
        assert_eq!(rainbow[90], (0x96, [255, 0, 0]), "rainbow logo stays white pulse at t0");
        let rainbow_half = frame_entries(&params, 3_000);
        assert_eq!(rainbow_half[90], (0x96, [0, 0, 0]), "rainbow logo white pulse dark at half");
    }

    struct FakeClock {
        now: Rc<std::cell::Cell<u64>>,
        waits: Rc<std::cell::Cell<usize>>,
        stop_after_waits: usize,
    }

    impl StreamClock for FakeClock {
        fn now_ms(&self) -> u64 {
            self.now.get()
        }
        fn wait_until(&self, deadline_ms: u64, stop: &StopFlag) -> bool {
            self.waits.set(self.waits.get() + 1);
            if self.now.get() < deadline_ms {
                self.now.set(deadline_ms);
            }
            if self.waits.get() >= self.stop_after_waits {
                request_stop(stop);
            }
            stop_requested(stop)
        }
    }

    fn stream_params() -> StreamParams {
        StreamParams {
            effect: EffectId::Breathe,
            targets: vec![ZoneId::Fan1, ZoneId::Logo],
            speed: 5,
            colour: Some([255, 0, 0]),
            zones: zones_all([255, 255, 255], 100, true),
            restore_zones: zones_all([0, 255, 0], 100, true),
        }
    }

    #[test]
    fn stream_stop_restores_distinct_restore_zones_once() {
        let transport = FakeTransport::new(vec![FakeTransport::candidate("\\\\?\\hid#a")]);
        let reports = Rc::clone(&transport.reports);
        let clock = FakeClock { now: Rc::new(std::cell::Cell::new(0)), waits: Rc::new(std::cell::Cell::new(0)), stop_after_waits: 2 };
        let params = stream_params();
        let outcome = run_stream(&transport, &clock, &new_stop_flag(), &params, None);
        assert_eq!(outcome, StreamOutcome::StoppedRestored);
        let sent = reports.borrow();
        assert_eq!(sent.len(), 27, "frame0 + frame1 + restore, 9 each");
        let restore = pack_sequence(&static_entries(&params.restore_zones)).unwrap();
        assert_eq!(&sent[18..27], &restore[..], "final 9 reports are the restore pack");
        assert_ne!(&sent[0..9], &restore[..], "effect frames differ from restore bytes");
    }

    #[test]
    fn stream_mid_frame_failure_aborts_without_restore() {
        let mut transport = FakeTransport::new(vec![FakeTransport::candidate("\\\\?\\hid#a")]);
        transport.fail_at_packet = Some(12);
        let reports = Rc::clone(&transport.reports);
        let clock = FakeClock { now: Rc::new(std::cell::Cell::new(0)), waits: Rc::new(std::cell::Cell::new(0)), stop_after_waits: 99 };
        let outcome = run_stream(&transport, &clock, &new_stop_flag(), &stream_params(), None);
        assert_eq!(outcome, StreamOutcome::Failed { stage: "direct 3".to_owned() });
        assert_eq!(reports.borrow().len(), 12, "one full frame + 3 packets, then abort");
    }

    #[test]
    fn stream_dropped_ticks_are_bounded_never_queued() {
        struct AdvancingSession {
            stamps: Rc<RefCell<Vec<u64>>>,
            clock: Rc<std::cell::Cell<u64>>,
        }
        impl HidSession for AdvancingSession {
            fn write_report(&mut self, _report: &[u8; 65]) -> Result<(), String> {
                self.stamps.borrow_mut().push(self.clock.get());
                self.clock.set(self.clock.get() + 120);
                Ok(())
            }
        }
        struct AdvancingTransport {
            clock: Rc<std::cell::Cell<u64>>,
            stamps: Rc<RefCell<Vec<u64>>>,
        }
        impl HidTransport for AdvancingTransport {
            fn enumerate_candidates(&self) -> Vec<Candidate> {
                vec![FakeTransport::candidate("\\\\?\\hid#a")]
            }
            fn open_candidate(&self, _c: &Candidate) -> Result<Box<dyn HidSession>, String> {
                Ok(Box::new(AdvancingSession { stamps: Rc::clone(&self.stamps), clock: Rc::clone(&self.clock) }))
            }
        }
        let now = Rc::new(std::cell::Cell::new(0));
        let stamps = Rc::new(RefCell::new(Vec::new()));
        let transport = AdvancingTransport { clock: Rc::clone(&now), stamps: Rc::clone(&stamps) };
        let clock = FakeClock { now: Rc::clone(&now), waits: Rc::new(std::cell::Cell::new(0)), stop_after_waits: 2 };
        let outcome = run_stream(&transport, &clock, &new_stop_flag(), &stream_params(), None);
        assert_eq!(outcome, StreamOutcome::StoppedRestored);
        let stamps = stamps.borrow();
        assert_eq!(stamps.len(), 27, "3 frames (2 effect + restore) of 9 writes");
        let frame_starts: Vec<u64> = stamps.iter().step_by(9).copied().collect();
        assert_eq!(frame_starts.len(), 3);
        for pair in frame_starts.windows(2) {
            assert!(pair[1] >= pair[0] + 100, "no catch-up burst: {pair:?}");
        }
    }

    static SLOT_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[cfg(windows)]
    #[test]
    fn stream_failure_latches_then_stop_noop_clears() {
        let _serial = SLOT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let handle = std::thread::spawn(|| StreamOutcome::Failed { stage: "direct 3".to_owned() });
        while !handle.is_finished() {
            std::thread::yield_now();
        }
        {
            let mut slot = stream_control().lock().unwrap();
            *slot = Some(StreamControl { stop: new_stop_flag(), handle: Some(handle), effect: EffectId::Breathe, state: EffectState::Playing });
        }
        let empty = json!({"t": "array", "v": []});
        assert_eq!(
            invoke("intel-rgb-effect-status", &empty, false).unwrap(),
            json!({"state": "failed", "effect": "breathe"})
        );
        assert_eq!(
            invoke("intel-rgb-effect-stop", &empty, false).unwrap(),
            json!({"playing": false, "restored": false})
        );
        assert_eq!(
            invoke("intel-rgb-effect-status", &empty, false).unwrap(),
            json!({"state": "stopped", "effect": null})
        );
    }
    #[test]
    fn stop_completion_never_clobbers_newer_control() {
        // B1 regression: settling Stop-A must not touch a newer control B.
        // Old logic overwrote the slot unconditionally (*slot = None /
        // Some(Failed)), erasing B while its thread kept streaming.
        let flag_a = new_stop_flag();
        let flag_b = new_stop_flag();
        let mut slot = Some(StreamControl { stop: std::sync::Arc::clone(&flag_a), handle: None, effect: EffectId::Breathe, state: EffectState::Stopping });
        slot = Some(StreamControl { stop: std::sync::Arc::clone(&flag_b), handle: None, effect: EffectId::Rainbow, state: EffectState::Playing });
        settle_stop_completion(&mut slot, &flag_a, EffectId::Breathe, false);
        let control = slot.as_ref().expect("newer control B intact");
        assert_eq!(control.effect, EffectId::Rainbow);
        assert_eq!(control.state, EffectState::Playing);
        assert!(std::sync::Arc::ptr_eq(&control.stop, &flag_b));
        settle_stop_completion(&mut slot, &flag_a, EffectId::Breathe, true);
        assert_eq!(slot.as_ref().unwrap().state, EffectState::Playing, "stale failure settlement also leaves B intact");
        settle_stop_completion(&mut slot, &flag_b, EffectId::Rainbow, false);
        assert!(slot.is_none(), "settling B itself clears the slot");
        let flag_c = new_stop_flag();
        let mut slot2 = Some(StreamControl { stop: std::sync::Arc::clone(&flag_c), handle: None, effect: EffectId::Breathe, state: EffectState::Stopping });
        settle_stop_completion(&mut slot2, &flag_c, EffectId::Breathe, true);
        assert_eq!(slot2.as_ref().unwrap().state, EffectState::Failed, "own-identity failure latches Failed");
    }

    #[cfg(windows)]
    #[test]
    fn stop_in_flight_counts_as_playing_for_guards() {
        let _serial = SLOT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut slot = stream_control().lock().unwrap();
            *slot = Some(StreamControl { stop: new_stop_flag(), handle: None, effect: EffectId::Breathe, state: EffectState::Stopping });
        }
        assert_eq!(effect_snapshot(), (EffectState::Playing, Some(EffectId::Breathe)));
        let empty = json!({"t": "array", "v": []});
        assert_eq!(
            invoke("intel-rgb-effect-status", &empty, false).unwrap(),
            json!({"state": "playing", "effect": "breathe"})
        );
        let play_args = wire_colour(json!({"effect": "breathe", "targets": ["fan1"], "speed": 5, "colour": {"r": 1, "g": 2, "b": 3}, "zones": zones_json(), "restoreZones": zones_json()}));
        assert_eq!(
            invoke("intel-rgb-effect-play", &play_args, false).unwrap_err(),
            "intel-rgb-effect-play: already playing"
        );
        assert_eq!(
            invoke("intel-rgb-set", &wire_colour(json!({"zones": zones_json()})), false).unwrap_err(),
            "intel-rgb-set: effect playing"
        );
        {
            let mut slot = stream_control().lock().unwrap();
            *slot = None;
        }
        assert_eq!(effect_snapshot(), (EffectState::Stopped, None));
    }

    #[test]
    fn caps_accepted_requires_real_hidp_success_and_usage_page() {
        // HIDP_STATUS_SUCCESS = 0x00110000 (not 0); 0xC0110001 is
        // HIDP_STATUS_INVALID_PREPARSED_DATA.
        assert!(caps_accepted(0x0011_0000, CONTROLLER_USAGE_PAGE));
        assert!(!caps_accepted(0x0011_0000, 0x0001), "wrong usage page rejected");
        assert!(!caps_accepted(0, CONTROLLER_USAGE_PAGE), "NTSTATUS 0 is not HIDP success");
        assert!(!caps_accepted(0xC011_0001u32 as i32, CONTROLLER_USAGE_PAGE), "error NTSTATUS rejected");
    }

    #[test]
    fn device_path_skips_cb_size_prefix() {
        // Regression (B1): SP_DEVICE_INTERFACE_DETAIL_DATA_W starts with
        // the u32 cbSize (units 8, 0); the path follows. The old logic
        // read from unit 0 and returned "\u{8}" for every device.
        let path = r"\\?\HID#VID_2516&PID_01B5#7&1a2b3c&0&0000{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let mut words: Vec<u16> = vec![8, 0];
        words.extend(path.encode_utf16());
        words.push(0);
        words.push('X' as u16);
        words.push('Y' as u16);
        assert_eq!(device_path_from_detail_words(&words), path);
    }

    #[test]
    fn device_path_empty_unterminated_and_short_buffers() {
        assert_eq!(device_path_from_detail_words(&[8, 0, 0, 65]), "");
        let unterminated: Vec<u16> = {
            let mut v = vec![8u16, 0];
            v.extend("abc".encode_utf16());
            v
        };
        assert_eq!(device_path_from_detail_words(&unterminated), "abc");
        assert_eq!(device_path_from_detail_words(&[]), "");
        assert_eq!(device_path_from_detail_words(&[8]), "");
    }

    #[test]
    fn responses_never_carry_path_or_serial() {
        let transport = FakeTransport::new(vec![Candidate {
            path: "\\\\?\\hid#super-secret-path".into(),
            vid: CONTROLLER_VID,
            pid: CONTROLLER_PID,
            serial: Some("SUPERSECRET".into()),
        }]);
        let state = status_state(&transport);
        assert!(!state.contains("secret") && !state.contains("SUPERSECRET"));
        apply_colour_with(&transport, [9, 9, 9]).unwrap();
        let mock = invoke("intel-rgb-status", &json!({"t": "array", "v": []}), true).unwrap();
        let text = mock.to_string();
        assert!(!text.contains("secret") && !text.contains("SUPERSECRET"));
    }
}