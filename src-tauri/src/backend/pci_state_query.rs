//! One-shot, read-only Level Zero PCIe state query.
//!
//! This module is deliberately unadmitted: it never acquires a tuning write
//! admission, write guard, recovery flight or apply-queue slot. Each explicit
//! request spawns one fresh named OS thread that owns its own Sysman session
//! and device lookup, performs at most one `zesDevicePciGetState`, then exits.
//! The caller waits at most the fixed bound; on timeout it reports
//! `stillRunning: true` and detaches the worker without joining, cancelling,
//! freeing or unloading anything.
//!
//! Accepted residual risk: a never-returning `zesDevicePciGetState` call may
//! overlap a concurrent whole-device reset or write. The published Level Zero
//! contract guarantees simultaneous threads only for the same function, not
//! same-handle cross-API concurrency. Admission does not solve that because
//! write/reset paths ignore admission and admission is a non-exclusive
//! refcount. A zero-concurrency design would need a separate killable helper
//! process; this module does not claim that.
use super::os_gpu_inventory::OsAdapter;
use super::sysman::{
    pci_status_flags_consistent, PciStateError, PciStateErrorKind, PciStateReading,
    SysmanSession,
};
use serde_json::{json, Value};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(crate) const QUERY_TIMEOUT: Duration = Duration::from_secs(3);
const PCI_VENDOR_INTEL: u16 = 0x8086;
const LINK_WIDTHS: [i32; 7] = [1, 2, 4, 8, 12, 16, 32];
const MOCK_CAPTURED_AT: u64 = 1_700_000_000_000;

pub(crate) fn system_time_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64).unwrap_or(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Speed { gen: i32, width: i32 }

impl Speed {
    fn valid(self) -> bool {
        (1..=6).contains(&self.gen) && LINK_WIDTHS.contains(&self.width)
    }
    fn at_least(self, other: Speed) -> bool {
        (self.gen, self.width) >= (other.gen, other.width)
    }
    fn json(self) -> Value { json!({"gen": self.gen, "width": self.width}) }
}

fn valid_speed(gen: i32, width: i32) -> Option<Speed> {
    let speed = Speed { gen, width };
    speed.valid().then_some(speed)
}

fn valid_max(max: Option<(i32, i32)>) -> Option<Speed> {
    let (gen, width) = max?;
    valid_speed(gen, width)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WireBdf {
    pub domain: Option<u32>,
    pub bus: u32,
    pub device: u32,
    pub function: u32,
}

impl WireBdf {
    fn is_zero(&self) -> bool { self.bus == 0 && self.device == 0 && self.function == 0 }
    fn json(&self) -> Value {
        json!({"domain": self.domain, "bus": self.bus, "device": self.device, "function": self.function})
    }
    fn parse(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let bus = object.get("bus")?.as_u64()?;
        let device = object.get("device")?.as_u64()?;
        let function = object.get("function")?.as_u64()?;
        if bus > 0xff || device > 0x1f || function > 7 { return None; }
        let domain = match object.get("domain") {
            None | Some(Value::Null) => None,
            Some(value) => Some(u32::try_from(value.as_u64()?).ok()?),
        };
        Some(Self { domain, bus: bus as u32, device: device as u32, function: function as u32 })
    }
}

fn bounded_text(value: Option<&Value>, max: usize) -> Result<String, ()> {
    match value.and_then(Value::as_str) {
        Some(text) if !text.trim().is_empty() && text.len() <= max && !text.contains('\0') =>
            Ok(text.to_owned()),
        _ => Err(()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CheckRequest {
    pub device_key: String,
    pub pnp_device_id: String,
    pub bdf: WireBdf,
    pub vendor_id: u16,
    pub device_id: u16,
    pub driver_version: Option<String>,
    pub generation: u64,
}

impl CheckRequest {
    fn parse(value: &Value) -> Result<Self, ()> {
        let object = value.as_object().ok_or(())?;
        if object.get("v").and_then(Value::as_u64) != Some(1) { return Err(()); }
        let device_key = bounded_text(object.get("deviceKey"), 512)?;
        let pnp_device_id = bounded_text(object.get("pnpDeviceId"), 512)?;
        let bdf = WireBdf::parse(object.get("bdf").ok_or(())?).ok_or(())?;
        let vendor_id = u16::try_from(object.get("vendorId").and_then(Value::as_u64).ok_or(())?)
            .map_err(|_| ())?;
        let device_id = u16::try_from(object.get("deviceId").and_then(Value::as_u64).ok_or(())?)
            .map_err(|_| ())?;
        let driver_version = match object.get("driverVersion") {
            None | Some(Value::Null) => None,
            Some(Value::String(text))
                if !text.is_empty() && text.len() <= 256 && !text.contains('\0') =>
                Some(text.clone()),
            _ => return Err(()),
        };
        let generation = object.get("generation").and_then(Value::as_u64)
            .filter(|value| *value > 0).ok_or(())?;
        Ok(Self { device_key, pnp_device_id, bdf, vendor_id, device_id,
            driver_version, generation })
    }
}

#[derive(Clone, Debug)]
struct Target {
    device_key: String,
    bdf: Option<WireBdf>,
    driver_version: Option<String>,
    generation: u64,
}

impl Target {
    fn empty() -> Self {
        Self { device_key: String::new(), bdf: None, driver_version: None, generation: 0 }
    }
    fn from_request(request: &CheckRequest) -> Self {
        Self { device_key: request.device_key.clone(), bdf: Some(request.bdf.clone()),
            driver_version: request.driver_version.clone(), generation: request.generation }
    }
    fn with_bdf(&self, bdf: WireBdf) -> Self {
        Self { device_key: self.device_key.clone(), bdf: Some(bdf),
            driver_version: self.driver_version.clone(), generation: self.generation }
    }
    fn json(&self) -> Value {
        json!({
            "deviceKey": self.device_key,
            "bdf": self.bdf.as_ref().map(WireBdf::json),
            "driverVersion": self.driver_version,
            "generation": self.generation,
        })
    }
}

#[derive(Clone, Debug)]
struct ResolvedTarget {
    target: Target,
    bdf: WireBdf,
}

fn reply_base(kind: &str, target: &Target, source: &str, captured_at: u64) -> Value {
    json!({
        "v": 1,
        "kind": kind,
        "target": target.json(),
        "source": source,
        "snapshot": true,
        "capturedAt": captured_at,
    })
}

fn unsupported_reply(target: &Target, reason: &str, source: &str, captured_at: u64) -> Value {
    let mut reply = reply_base("unsupported", target, source, captured_at);
    reply["reason"] = json!(reason);
    reply
}

fn unknown_reply(target: &Target, reason: &str, max: Option<Speed>, source: &str,
    captured_at: u64) -> Value {
    let mut reply = reply_base("unknown", target, source, captured_at);
    reply["reason"] = json!(reason);
    if let Some(max) = max { reply["max"] = max.json(); }
    reply
}

fn max_only_reply(target: &Target, max: Speed, source: &str, captured_at: u64) -> Value {
    let mut reply = reply_base("max-only", target, source, captured_at);
    reply["max"] = max.json();
    reply["reason"] = json!("current-unknown");
    reply
}

fn error_reply(target: &Target, reason: &str, still_running: bool, code: Option<u32>,
    source: &str, captured_at: u64) -> Value {
    let mut reply = reply_base("error", target, source, captured_at);
    reply["reason"] = json!(reason);
    if still_running { reply["stillRunning"] = json!(true); }
    if let Some(code) = code { reply["code"] = json!(code); }
    reply
}

fn pci_state_error_reply(target: &Target, error: PciStateError, source: &str,
    captured_at: u64) -> Value {
    match error.kind {
        PciStateErrorKind::MissingSymbol => unsupported_reply(target, "missing-symbol", source, captured_at),
        PciStateErrorKind::Unsupported => unsupported_reply(target, "driver-refused", source, captured_at),
        PciStateErrorKind::NotAvailable => error_reply(target, "not-available", false, None, source, captured_at),
        PciStateErrorKind::Permission => error_reply(target, "permission", false, None, source, captured_at),
        PciStateErrorKind::LowPower => error_reply(target, "low-power", false, None, source, captured_at),
        PciStateErrorKind::Dependency => error_reply(target, "dependency", false, None, source, captured_at),
        PciStateErrorKind::DeviceFault => error_reply(target, "device-fault", false, error.status, source, captured_at),
        PciStateErrorKind::DriverError => error_reply(target, "driver-error", false, error.status, source, captured_at),
        PciStateErrorKind::InvalidState => error_reply(target, "invalid-state", false, None, source, captured_at),
    }
}

/// Validation outcome for the speed fields, independent of the link status.
enum CurrentSpeed {
    Valid(Speed),
    Missing,
    Invalid,
    UncorroboratedGen1x1,
}

fn observe_current_speed(gen: i32, width: i32, max: Option<Speed>) -> CurrentSpeed {
    if gen == -1 || width == -1 { return CurrentSpeed::Missing; }
    let current = Speed { gen, width };
    if !current.valid() { return CurrentSpeed::Invalid; }
    // A 1x1 reading may be the idle/downtrained link OR an unpopulated
    // default; keep it only when a wider maximum corroborates it.
    if current.gen == 1 && current.width == 1
        && !max.is_some_and(|value| value.gen > 1 || value.width > 1) {
        return CurrentSpeed::UncorroboratedGen1x1;
    }
    CurrentSpeed::Valid(current)
}

fn interpret_reading(target: &Target, reading: PciStateReading, max_raw: Option<(i32, i32)>,
    source: &str, captured_at: u64) -> Value {
    let max = valid_max(max_raw);
    let speed = observe_current_speed(reading.gen, reading.width, max);
    if reading.status == 1 {
        if !pci_status_flags_consistent(reading.status, reading.quality_issues, reading.stability_issues) {
            return unknown_reply(target, "inconsistent-status-flags", max, source, captured_at);
        }
        let current = match speed {
            CurrentSpeed::Valid(current) => current,
            CurrentSpeed::Missing => return match max {
                Some(max) => max_only_reply(target, max, source, captured_at),
                None => unknown_reply(target, "current-unknown", None, source, captured_at),
            },
            CurrentSpeed::Invalid => return match max {
                Some(max) => max_only_reply(target, max, source, captured_at),
                None => unknown_reply(target, "invalid-current", None, source, captured_at),
            },
            CurrentSpeed::UncorroboratedGen1x1 =>
                return unknown_reply(target, "uncorroborated-gen1x1", None, source, captured_at),
        };
        let max_kept = max.filter(|value| value.at_least(current));
        let mut reply = reply_base("ok", target, source, captured_at);
        reply["status"] = json!("good");
        reply["current"] = current.json();
        if let Some(max) = max_kept { reply["max"] = max.json(); }
        return reply;
    }
    let status = match reading.status {
        0 => "unknown",
        2 => "quality-issues",
        3 => "stability-issues",
        4 => "link-error",
        _ => return unknown_reply(target, "invalid-status", max, source, captured_at),
    };
    if !pci_status_flags_consistent(reading.status, reading.quality_issues, reading.stability_issues) {
        return unknown_reply(target, "inconsistent-status-flags", max, source, captured_at);
    }
    let mut reply = reply_base("status", target, source, captured_at);
    reply["status"] = json!(status);
    // Status and speed are independent observations. UNKNOWN, QUALITY_ISSUES
    // and STABILITY_ISSUES keep a validated current speed; LINK_ERROR never
    // reports a current link, and a missing/invalid speed is never filled
    // from the maximum.
    let current = if reading.status == 4 { None } else {
        match speed {
            CurrentSpeed::Valid(current) => Some(current),
            CurrentSpeed::Missing | CurrentSpeed::Invalid | CurrentSpeed::UncorroboratedGen1x1 => None,
        }
    };
    if let Some(current) = current {
        reply["current"] = current.json();
        if let Some(max) = max.filter(|value| value.at_least(current)) { reply["max"] = max.json(); }
    } else if let Some(max) = max {
        reply["max"] = max.json();
    }
    reply
}

fn normalize_pnp(value: &str) -> String {
    value.chars().filter(|character| !character.is_whitespace() && *character != '\0')
        .collect::<String>().to_ascii_uppercase()
}

fn resolve_os(adapters: &[OsAdapter], request: &CheckRequest) -> Result<ResolvedTarget, &'static str> {
    if request.vendor_id != PCI_VENDOR_INTEL { return Err("not-intel"); }
    if request.bdf.is_zero() { return Err("no-bdf"); }
    let wanted = normalize_pnp(&request.pnp_device_id);
    let matches: Vec<&OsAdapter> = adapters.iter()
        .filter(|adapter| normalize_pnp(&adapter.pnp) == wanted).collect();
    if matches.is_empty() { return Err("no-device"); }
    if matches.len() > 1 { return Err("ambiguous-device"); }
    let adapter = matches[0];
    if adapter.vendor_id != request.vendor_id || adapter.device_id != request.device_id {
        return Err("identity-mismatch");
    }
    if adapter.integrated { return Err("integrated"); }
    if adapter.mobile { return Err("mobile"); }
    let Some((bus, device, function)) = adapter.bdf else { return Err("no-bdf"); };
    if (bus, device, function) == (0, 0, 0) || bus > 0xff || device > 0x1f || function > 7 {
        return Err("no-bdf");
    }
    if bus != request.bdf.bus || device != request.bdf.device || function != request.bdf.function {
        return Err("identity-mismatch");
    }
    Ok(ResolvedTarget {
        target: Target::from_request(request),
        bdf: request.bdf.clone(),
    })
}

/// Production worker body. It is only called inside the fresh worker thread,
/// so its Sysman session and device handle never cross a thread boundary.
fn read_sysman_reply(resolved: &ResolvedTarget, captured_at: u64) -> Value {
    let base_target = resolved.target.clone();
    let mut session = match SysmanSession::load_pci() {
        Ok(session) => session,
        Err(_) => return unsupported_reply(&base_target, "driver-unavailable", "sysman", captured_at),
    };
    let index = match session.resolve_pci_device_index(
        resolved.bdf.domain, resolved.bdf.bus, resolved.bdf.device, resolved.bdf.function,
    ) {
        Ok(index) => index,
        Err(_) => return unsupported_reply(&base_target, "device-not-unique", "sysman", captured_at),
    };
    let Some(resolved_bdf) = session.device_bdf(index) else {
        return unsupported_reply(&base_target, "device-not-unique", "sysman", captured_at);
    };
    let target = base_target.with_bdf(WireBdf {
        domain: Some(resolved_bdf.domain), bus: resolved_bdf.bus,
        device: resolved_bdf.device, function: resolved_bdf.function,
    });
    let (max_raw, reading_result) = {
        let Some(mut device) = session.device_at(index) else {
            return unsupported_reply(&target, "device-not-unique", "sysman", captured_at);
        };
        let max = device.pci_max_speed();
        let reading = device.pci_state();
        (max, reading)
    };
    match reading_result {
        Ok(reading) => interpret_reading(&target, reading, max_raw, "sysman", captured_at),
        Err(error) => pci_state_error_reply(&target, error, "sysman", captured_at),
    }
}

/// Run one explicit one-shot query. The caller's closure runs on a fresh named
/// OS thread; the caller waits at most `timeout`. A timeout returns
/// `stillRunning: true` and detaches the worker (no join, no cancel, no
/// FreeLibrary/handle reuse). Success returns the worker's reply.
fn check_link_with<R>(
    value: &Value,
    timeout: Duration,
    adapters: &[OsAdapter],
    read: R,
    now_ms: impl Fn() -> u64,
) -> (Value, bool)
where R: FnOnce(ResolvedTarget) -> Value + Send + 'static {
    let request = match CheckRequest::parse(value) {
        Ok(request) => request,
        Err(()) => {
            return (error_reply(&Target::empty(), "invalid-request", false, None,
                "sysman", now_ms()), false);
        }
    };
    let target = Target::from_request(&request);
    if request.vendor_id != PCI_VENDOR_INTEL {
        return (unsupported_reply(&target, "not-intel", "sysman", now_ms()), false);
    }
    let resolved = match resolve_os(adapters, &request) {
        Ok(resolved) => resolved,
        Err(reason) => return (unsupported_reply(&target, reason, "sysman", now_ms()), false),
    };
    let worker_target = resolved.target.clone();
    let (sender, receiver) = mpsc::channel::<Value>();
    let handle = match std::thread::Builder::new()
        .name("arc-power-pci-state".into())
        .spawn(move || {
            let reply = read(resolved);
            let _ = sender.send(reply);
        }) {
        Ok(handle) => handle,
        Err(_) => return (error_reply(&target, "driver-error", false, None,
            "sysman", now_ms()), false),
    };
    match receiver.recv_timeout(timeout) {
        Ok(reply) => {
            drop(handle);
            (reply, false)
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            drop(receiver);
            // Detach: drop the JoinHandle without joining or cancelling. The
            // worker may still be inside the FFI call; later explicit
            // requests are allowed to start a fresh worker.
            drop(handle);
            (error_reply(&worker_target, "timeout", true, None, "sysman", now_ms()), true)
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            drop(handle);
            (error_reply(&target, "driver-error", false, None, "sysman", now_ms()), false)
        }
    }
}

/// Production entry used by the native bridge channel. Identity resolution is
/// OS-only; the driver call runs on the fresh worker thread.
pub(crate) fn check_link(value: &Value, timeout: Duration) -> Value {
    let adapters = super::os_gpu_inventory::enumerate();
    let (reply, _) = check_link_with(value, timeout, &adapters, |resolved| {
        let captured_at = system_time_ms();
        read_sysman_reply(&resolved, captured_at)
    }, system_time_ms);
    reply
}

/// Native mock reply: honest deterministic unsupported/missing-symbol, never a
/// fake live link.
pub(crate) fn mock_reply(request: &Value) -> Value {
    let target = CheckRequest::parse(request).map(|request| Target::from_request(&request))
        .unwrap_or_else(|_| Target::empty());
    unsupported_reply(&target, "missing-symbol", "mock", MOCK_CAPTURED_AT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{atomic::{AtomicBool, AtomicUsize, Ordering}, Arc, Condvar, Mutex};
    use crate::backend::tuning_takeover::WriteAdmissions;

    fn bdf(domain: Option<u32>, bus: u32, device: u32, function: u32) -> WireBdf {
        WireBdf { domain, bus, device, function }
    }

    fn request_value(vendor: u16, device: u16, pnp: &str, bdf: WireBdf) -> Value {
        json!({
            "v": 1,
            "deviceKey": "pci:0x00008086:0x0000e20b@3:0.0",
            "pnpDeviceId": pnp,
            "bdf": {"domain": bdf.domain, "bus": bdf.bus, "device": bdf.device, "function": bdf.function},
            "vendorId": vendor,
            "deviceId": device,
            "driverVersion": "32.0.101.9263",
            "generation": 7,
        })
    }

    fn valid_request() -> Value {
        request_value(0x8086, 0xe20b, "PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000",
            bdf(None, 3, 0, 0))
    }

    fn adapter(pnp: &str, vendor: u16, device: u16, location: Option<(u32, u32, u32)>,
        integrated: bool, mobile: bool) -> OsAdapter {
        OsAdapter {
            name: "Intel Arc B580".into(), pnp: pnp.into(),
            vendor_id: vendor, device_id: device,
            subsys: None, subsys_id: None, subsys_vendor_id: None,
            bdf: location, vram_bytes: None, gpu_vendor: "intel",
            integrated, mobile,
        }
    }

    fn unique_adapter() -> OsAdapter {
        adapter("PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000", 0x8086, 0xe20b,
            Some((3, 0, 0)), false, false)
    }

    fn reading(status: u32, quality: u32, stability: u32, gen: i32, width: i32) -> PciStateReading {
        PciStateReading { status, quality_issues: quality, stability_issues: stability, gen, width }
    }

    #[test]
    fn request_validation_rejects_bad_version_ranges_and_generation() {
        assert!(CheckRequest::parse(&valid_request()).is_ok());
        let mut bad = valid_request();
        bad["v"] = json!(2);
        assert!(CheckRequest::parse(&bad).is_err());
        let mut bad = valid_request();
        bad["bdf"]["bus"] = json!(256);
        assert!(CheckRequest::parse(&bad).is_err());
        let mut bad = valid_request();
        bad["bdf"]["device"] = json!(32);
        assert!(CheckRequest::parse(&bad).is_err());
        let mut bad = valid_request();
        bad["generation"] = json!(0);
        assert!(CheckRequest::parse(&bad).is_err());
        let mut bad = valid_request();
        bad["vendorId"] = json!(70000);
        assert!(CheckRequest::parse(&bad).is_err());
        let mut bad = valid_request();
        bad["driverVersion"] = json!(42);
        assert!(CheckRequest::parse(&bad).is_err());
    }

    #[test]
    fn os_identity_must_be_unique_exact_and_discrete() {
        let request = CheckRequest::parse(&valid_request()).unwrap();
        let resolved = resolve_os(&[unique_adapter()], &request).unwrap();
        assert_eq!((resolved.bdf.bus, resolved.bdf.device, resolved.bdf.function), (3, 0, 0));
        let duplicate = resolve_os(&[unique_adapter(), unique_adapter()], &request);
        assert_eq!(duplicate.unwrap_err(), "ambiguous-device");
        let no_match = resolve_os(&[], &request);
        assert_eq!(no_match.unwrap_err(), "no-device");
        let wrong_pair = adapter("PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000", 0x8086, 0xe20c,
            Some((3, 0, 0)), false, false);
        assert_eq!(resolve_os(&[wrong_pair], &request).unwrap_err(), "identity-mismatch");
        let integrated = adapter("PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000", 0x8086, 0xe20b,
            Some((3, 0, 0)), true, false);
        assert_eq!(resolve_os(&[integrated], &request).unwrap_err(), "integrated");
        let mobile = adapter("PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000", 0x8086, 0xe20b,
            Some((3, 0, 0)), false, true);
        assert_eq!(resolve_os(&[mobile], &request).unwrap_err(), "mobile");
        let no_bdf = adapter("PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000", 0x8086, 0xe20b,
            None, false, false);
        assert_eq!(resolve_os(&[no_bdf], &request).unwrap_err(), "no-bdf");
        let zero_bdf = adapter("PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000", 0x8086, 0xe20b,
            Some((0, 0, 0)), false, false);
        assert_eq!(resolve_os(&[zero_bdf], &request).unwrap_err(), "no-bdf");
        let other_bdf = adapter("PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000", 0x8086, 0xe20b,
            Some((4, 0, 0)), false, false);
        assert_eq!(resolve_os(&[other_bdf], &request).unwrap_err(), "identity-mismatch");
        let non_intel = CheckRequest::parse(&request_value(0x1002, 0xe20b,
            "PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000", bdf(None, 3, 0, 0))).unwrap();
        assert_eq!(resolve_os(&[unique_adapter()], &non_intel).unwrap_err(), "not-intel");
        let zero_request = CheckRequest::parse(&request_value(0x8086, 0xe20b,
            "PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000", bdf(None, 0, 0, 0))).unwrap();
        assert_eq!(resolve_os(&[unique_adapter()], &zero_request).unwrap_err(), "no-bdf");
    }

    #[test]
    fn non_intel_and_ambiguous_identity_never_start_a_driver_read() {
        let called = Arc::new(AtomicBool::new(false));
        let flag = called.clone();
        let (reply, detached) = check_link_with(
            &request_value(0x1002, 0xe20b, "PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000",
                bdf(None, 3, 0, 0)),
            Duration::from_millis(50), &[unique_adapter()],
            move |_| { flag.store(true, Ordering::SeqCst); json!({}) }, || 100);
        assert!(!detached);
        assert_eq!(reply["kind"], json!("unsupported"));
        assert_eq!(reply["reason"], json!("not-intel"));
        assert!(!called.load(Ordering::SeqCst));
        let called = Arc::new(AtomicBool::new(false));
        let flag = called.clone();
        let (reply, _) = check_link_with(&valid_request(), Duration::from_millis(50),
            &[unique_adapter(), unique_adapter()],
            move |_| { flag.store(true, Ordering::SeqCst); json!({}) }, || 101);
        assert_eq!(reply["reason"], json!("ambiguous-device"));
        assert!(!called.load(Ordering::SeqCst));
    }

    #[test]
    fn interpretation_keeps_current_and_max_separate_and_never_promotes_max() {
        let target = Target::from_request(&CheckRequest::parse(&valid_request()).unwrap());
        let ok = interpret_reading(&target, reading(1, 0, 0, 4, 8), Some((4, 16)), "sysman", 55);
        assert_eq!(ok["kind"], json!("ok"));
        assert_eq!(ok["status"], json!("good"));
        assert_eq!(ok["current"], json!({"gen": 4, "width": 8}));
        assert_eq!(ok["max"], json!({"gen": 4, "width": 16}));
        assert_eq!(ok["capturedAt"], json!(55));
        // Equal max is retained as a capability, never shown as current.
        let equal = interpret_reading(&target, reading(1, 0, 0, 4, 8), Some((4, 8)), "sysman", 56);
        assert_eq!(equal["max"], json!({"gen": 4, "width": 8}));
        // Lower/narrower maximum and maxBandwidth-like values are dropped.
        let dropped = interpret_reading(&target, reading(1, 0, 0, 4, 16), Some((4, 8)), "sysman", 57);
        assert!(dropped.get("max").is_none());
        let dropped_generation = interpret_reading(&target, reading(1, 0, 0, 5, 8), Some((4, 16)), "sysman", 58);
        assert!(dropped_generation.get("max").is_none());
        // 1x1 needs a wider maximum; uncorroborated is never shown as current.
        let one = interpret_reading(&target, reading(1, 0, 0, 1, 1), Some((4, 16)), "sysman", 59);
        assert_eq!(one["kind"], json!("ok"));
        assert_eq!(one["current"], json!({"gen": 1, "width": 1}));
        let uncorroborated = interpret_reading(&target, reading(1, 0, 0, 1, 1), Some((1, 1)), "sysman", 60);
        assert_eq!(uncorroborated["kind"], json!("unknown"));
        assert_eq!(uncorroborated["reason"], json!("uncorroborated-gen1x1"));
        assert!(uncorroborated.get("current").is_none());
        // Unknown (-1) or invalid current yields max-only, never current.
        let max_only = interpret_reading(&target, reading(1, 0, 0, -1, -1), Some((4, 16)), "sysman", 61);
        assert_eq!(max_only["kind"], json!("max-only"));
        assert_eq!(max_only["max"], json!({"gen": 4, "width": 16}));
        assert_eq!(max_only["reason"], json!("current-unknown"));
        assert!(max_only.get("current").is_none());
        let invalid_current = interpret_reading(&target, reading(1, 0, 0, 0, 0), Some((4, 16)), "sysman", 62);
        assert_eq!(invalid_current["kind"], json!("max-only"));
        let unknown_current = interpret_reading(&target, reading(1, 0, 0, -1, 8), None, "sysman", 63);
        assert_eq!(unknown_current["kind"], json!("unknown"));
        assert_eq!(unknown_current["reason"], json!("current-unknown"));
        let invalid_only = interpret_reading(&target, reading(1, 0, 0, 7, 8), None, "sysman", 64);
        assert_eq!(invalid_only["reason"], json!("invalid-current"));
        // GOOD with issue flags is inconsistent, never a current link.
        let inconsistent = interpret_reading(&target, reading(1, 1, 0, 4, 8), Some((4, 16)), "sysman", 65);
        assert_eq!(inconsistent["kind"], json!("unknown"));
        assert_eq!(inconsistent["reason"], json!("inconsistent-status-flags"));
        assert!(inconsistent.get("current").is_none());
    }

    #[test]
    fn non_good_statuses_keep_a_validated_current_and_bad_status_is_invalid() {
        let target = Target::from_request(&CheckRequest::parse(&valid_request()).unwrap());
        for (status, expected) in [(0u32, "unknown"), (2, "quality-issues"),
            (3, "stability-issues")] {
            let reply = interpret_reading(&target, reading(status, 0, 0, 4, 8),
                Some((4, 16)), "sysman", 70 + status as u64);
            assert_eq!(reply["kind"], json!("status"));
            assert_eq!(reply["status"], json!(expected));
            assert_eq!(reply["current"], json!({"gen": 4, "width": 8}));
            assert_eq!(reply["max"], json!({"gen": 4, "width": 16}));
            assert!(reply.get("reason").is_none());
        }
        let link_error = interpret_reading(&target, reading(4, 0, 0, 4, 8),
            Some((4, 16)), "sysman", 74);
        assert_eq!(link_error["kind"], json!("status"));
        assert_eq!(link_error["status"], json!("link-error"));
        assert!(link_error.get("current").is_none());
        assert_eq!(link_error["max"], json!({"gen": 4, "width": 16}));
        let invalid = interpret_reading(&target, reading(7, 0, 0, 4, 8), None, "sysman", 80);
        assert_eq!(invalid["kind"], json!("unknown"));
        assert_eq!(invalid["reason"], json!("invalid-status"));
        let contradictory = interpret_reading(&target, reading(2, 0, 1, 4, 8), Some((4, 16)), "sysman", 81);
        assert_eq!(contradictory["reason"], json!("inconsistent-status-flags"));
    }

    #[test]
    fn unknown_and_issue_statuses_emit_current_only_for_a_valid_speed() {
        let target = Target::from_request(&CheckRequest::parse(&valid_request()).unwrap());
        // Unknown status with a valid speed keeps the current observation.
        let unknown = interpret_reading(&target, reading(0, 0, 0, 3, 8),
            Some((4, 8)), "sysman", 82);
        assert_eq!(unknown["kind"], json!("status"));
        assert_eq!(unknown["status"], json!("unknown"));
        assert_eq!(unknown["current"], json!({"gen": 3, "width": 8}));
        assert_eq!(unknown["max"], json!({"gen": 4, "width": 8}));
        // Unknown speed (-1) keeps no current and never promotes max or adds a reason.
        let missing = interpret_reading(&target, reading(0, 0, 0, -1, -1),
            Some((4, 8)), "sysman", 83);
        assert_eq!(missing["kind"], json!("status"));
        assert_eq!(missing["status"], json!("unknown"));
        assert!(missing.get("current").is_none());
        assert!(missing.get("reason").is_none());
        assert_eq!(missing["max"], json!({"gen": 4, "width": 8}));
        // A link error keeps no current even when the speed fields are valid.
        let link_error = interpret_reading(&target, reading(4, 0, 0, 3, 8),
            Some((4, 8)), "sysman", 84);
        assert_eq!(link_error["kind"], json!("status"));
        assert_eq!(link_error["status"], json!("link-error"));
        assert!(link_error.get("current").is_none());
        assert_eq!(link_error["max"], json!({"gen": 4, "width": 8}));
        // A current speed above a known valid max drops max, never the current.
        let above_max = interpret_reading(&target, reading(0, 0, 0, 4, 16),
            Some((4, 8)), "sysman", 85);
        assert_eq!(above_max["kind"], json!("status"));
        assert_eq!(above_max["status"], json!("unknown"));
        assert_eq!(above_max["current"], json!({"gen": 4, "width": 16}));
        assert!(above_max.get("max").is_none());
        assert!(above_max.get("reason").is_none());
        // The existing speed validation still applies to a non-good status.
        let invalid_speed = interpret_reading(&target, reading(0, 0, 0, 7, 8),
            Some((4, 16)), "sysman", 86);
        assert_eq!(invalid_speed["kind"], json!("status"));
        assert!(invalid_speed.get("current").is_none());
        let uncorroborated = interpret_reading(&target, reading(0, 0, 0, 1, 1),
            Some((1, 1)), "sysman", 87);
        assert_eq!(uncorroborated["kind"], json!("status"));
        assert!(uncorroborated.get("current").is_none());
    }

    #[test]
    fn timeout_reports_still_running_detaches_and_a_later_explicit_request_uses_a_fresh_worker() {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let gate_first = gate.clone();
        let (started_tx, started_rx) = mpsc::channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_first = calls.clone();
        let (reply, detached) = check_link_with(&valid_request(), Duration::from_millis(40),
            &[unique_adapter()],
            move |_| {
                calls_first.fetch_add(1, Ordering::SeqCst);
                started_tx.send(()).unwrap();
                let (lock, changed) = &*gate_first;
                let mut released = lock.lock().unwrap();
                while !*released { released = changed.wait(released).unwrap(); }
                json!({"released": true})
            }, || 1234);
        assert!(detached, "timeout detaches the stuck worker");
        assert_eq!(reply["kind"], json!("error"));
        assert_eq!(reply["reason"], json!("timeout"));
        assert_eq!(reply["stillRunning"], json!(true));
        assert_eq!(reply["capturedAt"], json!(1234));
        started_rx.recv_timeout(Duration::from_secs(1)).expect("worker started");
        // The fake FFI call is still blocked after the timeout: no cancel.
        {
            let (lock, _) = &*gate;
            assert!(!*lock.lock().unwrap(), "fake driver call remained blocked");
        }
        // A later explicit request succeeds on a fresh worker while the first
        // worker is still blocked.
        let calls_second = calls.clone();
        let (second, second_detached) = check_link_with(&valid_request(),
            Duration::from_millis(500), &[unique_adapter()],
            move |resolved| {
                calls_second.fetch_add(1, Ordering::SeqCst);
                interpret_reading(&resolved.target, reading(1, 0, 0, 4, 8),
                    Some((4, 16)), "sysman", 5678)
            }, || 5679);
        assert!(!second_detached);
        assert_eq!(second["kind"], json!("ok"));
        assert_eq!(second["capturedAt"], json!(5678));
        assert_eq!(calls.load(Ordering::SeqCst), 2, "two explicit requests, two workers");
        {
            let (lock, changed) = &*gate;
            *lock.lock().unwrap() = true;
            changed.notify_all();
        }
    }

    #[test]
    fn blocked_query_does_not_block_a_tuning_drain_and_holds_no_admission() {
        let admissions = WriteAdmissions::new();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let gate_worker = gate.clone();
        let (reply, detached) = check_link_with(&valid_request(), Duration::from_millis(30),
            &[unique_adapter()],
            move |_| {
                let (lock, changed) = &*gate_worker;
                let mut released = lock.lock().unwrap();
                while !*released { released = changed.wait(released).unwrap(); }
                json!({"released": true})
            }, || 2000);
        assert!(detached);
        assert_eq!(reply["stillRunning"], json!(true));
        assert_eq!(admissions.admitted(), 0, "the query owns no write admission");
        assert!(admissions.begin_drain());
        let drained = admissions.wait(Duration::from_millis(50));
        assert!(drained.drained(), "the tuning drain settles with zero outstanding writes");
        admissions.cancel_drain().expect("drain reopens with no admitted writes");
        {
            let (lock, changed) = &*gate;
            *lock.lock().unwrap() = true;
            changed.notify_all();
        }
    }

    #[test]
    fn production_worker_source_never_references_tuning_admissions_or_apply_workers() {
        // The test checks the production portion before `#[cfg(test)]`.
        let source = include_str!("pci_state_query.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or("");
        for forbidden in ["process_tuning_admissions", "WriteAdmissions", "RecoveryFlight",
            "native_apply_worker", "admit()", "setInterval"] {
            assert!(!production.contains(forbidden),
                "the one-shot read must not reference {forbidden}");
        }
    }

    #[test]
    fn mock_reply_is_honest_and_echoes_the_request_target() {
        let request: Value = serde_json::from_str(r#"{
            "v":1,"deviceKey":"pci:0x00008086:0x0000e20b@3:0.0",
            "pnpDeviceId":"PCI\\VEN_8086&DEV_E20B&SUBSYS_00000000",
            "bdf":{"domain":null,"bus":3,"device":0,"function":0},
            "vendorId":32902,"deviceId":57867,
            "driverVersion":"32.0.101.9263","generation":7}"#).unwrap();
        let reply = mock_reply(&request);
        assert_eq!(reply["kind"], json!("unsupported"));
        assert_eq!(reply["reason"], json!("missing-symbol"));
        assert_eq!(reply["source"], json!("mock"));
        assert_eq!(reply["snapshot"], json!(true));
        assert_eq!(reply["target"]["deviceKey"], json!("pci:0x00008086:0x0000e20b@3:0.0"));
        assert_eq!(reply["target"]["generation"], json!(7));
        assert!(reply.get("current").is_none());
    }
}
