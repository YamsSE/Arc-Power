//! Bounded D3D11 Stability Lab workload matching the Koffi reference.
//! Adapter selection is pure and fail-closed; the GPU resources are created
//! only by the native Windows path and are never touched by tests.
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// How long `stop()` waits for the submit thread before detaching it. A wedged
/// driver must not turn a run finish (or an app close) into an unbounded wait.
const WORKLOAD_STOP_DEADLINE: Duration = Duration::from_secs(2);

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum JoinOutcome { Finished, Panicked, Detached }

/// Bounded join: poll `is_finished` against a deadline, then detach. The
/// detached thread keeps its shared counters alive; the caller reports what it
/// actually observed instead of trusting a join that may never return.
pub(crate) fn join_with_deadline(handle: JoinHandle<()>, deadline: Duration) -> JoinOutcome {
    let until = Instant::now() + deadline;
    while !handle.is_finished() && Instant::now() < until {
        thread::sleep(Duration::from_millis(10));
    }
    if !handle.is_finished() { return JoinOutcome::Detached; }
    if handle.join().is_err() { JoinOutcome::Panicked } else { JoinOutcome::Finished }
}

const TEXTURE_WIDTH: u32 = 3072;
const TEXTURE_HEIGHT: u32 = 3072;
const TEXTURE_BYTES: u64 = TEXTURE_WIDTH as u64 * TEXTURE_HEIGHT as u64 * 4;
const MAX_TEXTURE_COUNT: usize = 512;
/// The plan is now sized by **watts**, and the measurements say where watts do
/// not come from.
///
/// Run f099ca9e (16 x 576-iteration passes + 576 copies) read **106 W mean /
/// 112 W max / 60 C** with the 3-D node at 93 % and the D3DKMT copy node at
/// **13.6 %**. The previous run (same draws, 64 copies) held a 207 ms period;
/// this one held 229 ms. 512 extra copies of 36 MiB are 36.8 GB of DRAM traffic
/// arriving in 22 ms, i.e. an implied 1.7 TB/s on a 456 GB/s part — impossible.
/// The copies are not moving the memory they claim: the driver fast-paths them,
/// so `CopyResource` cannot be the load, and the earlier 576-copy "copy-bound"
/// model was wrong on this driver.
///
/// The shader was not collapsed: 16 x 9,437,184 px x 576 iterations x ~20 FLOP
/// is ~1.7 TFLOP inside a ~200 ms draw phase, ~8.7 TFLOP/s, i.e. already ~64 %
/// of the B580's ~13.7 TFLOP/s FP32 peak. An ALU-only load that high is the most
/// efficient shape this part can run, which is why it draws only ~106 W. More
/// shader iterations lengthen the period at the same watts.
///
/// So the memory load moves *into the draw path*, where it cannot be
/// fast-pathed: each pass samples a source render target (`Texture2D.Load`, a
/// real 36 MiB read), blends into a different target (the ROP reads and writes
/// another 72 MiB), and the target rotates every pass. That is 108 MiB of DRAM
/// per pass — a FurMark-shaped fill/blend load with a light ILP-4 shader on top,
/// so neither the ALU nor the memory path is starved.
///
/// Sizing (3072x3072 RGBA = 36 MiB per target):
/// - 384 passes x 108 MiB = 40.5 GiB (43.5 GB) of DRAM per submission;
/// - at the 210 GB/s a blend-bound fill sustains (~46 % of peak) that is a
///   ~207 ms period, ~145 submissions per 30 s;
/// - the shader is 384 x 9,437,184 px x 8 iterations x 24 FLOP = 0.70 TFLOP,
///   ~51-80 ms, so the memory path, not the ALU, sets the period.
const CLEARS_PER_TICK: usize = 2;
/// A token memory path, kept only so the workload still issues copies. They are
/// demonstrably not the load on this driver (see above).
const COPIES_PER_TICK: usize = 64;
const DRAW_PASSES_PER_TICK: usize = 384;
/// Loop count of the pixel shader. The shader source is generated from it so the
/// plan and the HLSL cannot drift apart. Deliberately light: this workload is
/// fill/blend-bound, and a heavier shader would trade the memory load away.
const SHADER_ITERATIONS: usize = 8;
/// Four independent `float3` chains, one multiply-add each per iteration:
/// 4 x 3 x 2 FLOP.
const SHADER_FLOPS_PER_ITERATION: u64 = 24;
/// DRAM a single pass touches, in whole render targets: the sampled source, the
/// blend destination read, and the write.
const PASS_DRAM_MULTIPLIER: u64 = 3;
const PIXELS_PER_PASS: u64 = TEXTURE_WIDTH as u64 * TEXTURE_HEIGHT as u64;
/// Sustainable read+write throughput of a blend-bound fill: 46 % of the B580's
/// 456 GB/s, the band the old copy-bound plan also held. Test-only basis.
#[cfg(test)]
const BLEND_DRAM_BYTES_PER_SEC: f64 = 210.0e9;
#[cfg(test)]
const DRAM_PEAK_BYTES_PER_SEC: f64 = 456.0e9;
/// Measured practical ALU throughput of the previous shader (~64 % of peak) and
/// the theoretical peak. Test-only: they bracket the shader's contribution.
#[cfg(test)]
const SHADER_FLOPS_PER_SEC_FLOOR: f64 = 8.7e12;
#[cfg(test)]
const SHADER_FLOPS_PER_SEC_CEILING: f64 = 13.7e12;
const BUSY_RETRY_MS: u64 = 1;
/// Floor on the submission period. One submission already carries hundreds of
/// milliseconds of GPU work, so this never idles a loaded adapter; it only stops
/// an unexpectedly fast batch from spinning the submit thread.
const MIN_SUBMIT_INTERVAL_MS: u64 = 25;
/// Render-integrity probe. A 64x64 RGBA target is 16 KiB: drawing it, copying it
/// to a staging texture and mapping it back costs a fraction of one 3072x3072
/// submission while still being large enough that corrupted output changes
/// hundreds of pixels.
const ARTIFACT_SIZE: u32 = 64;
/// Submissions between probe readbacks. A submission carries hundreds of
/// milliseconds of GPU work, so one readback every eighth submission lands
/// roughly every 1-2 s and never dominates the load.
const ARTIFACT_CHECK_INTERVAL: u64 = 8;

/// The per-run probe cadence: submissions between render-integrity checks.
/// A VRAM step asks for 1 (every submission); a long validation keeps the
/// default 8. The probe itself is a rotating 64-row band of the poured target,
/// never a full 3072-row readback: a full 36 MiB map/compare every submission
/// would perturb the memory-bound load it is meant to measure.
fn probe_interval_from(target: &Value) -> u64 {
    let raw = target.get("probeInterval");
    raw.and_then(Value::as_u64)
        .or_else(|| raw.and_then(Value::as_f64)
            .filter(|value| value.is_finite() && *value >= 1.0)
            .map(|value| value.round() as u64))
        .unwrap_or(ARTIFACT_CHECK_INTERVAL)
        .clamp(1, 64)
}
/// DXGI device-loss HRESULTs. `GetDeviceRemovedReason` returns one of these
/// after a TDR, and a failed `GetData`/`Map` can surface the same codes, so
/// both paths classify through this list instead of guessing at a message.
const DXGI_ERROR_DEVICE_REMOVED_CODE: u32 = 0x887a_0005;
const DXGI_ERROR_DEVICE_HUNG_CODE: u32 = 0x887a_0006;
const DXGI_ERROR_DEVICE_RESET_CODE: u32 = 0x887a_0007;
const DXGI_ERROR_DRIVER_INTERNAL_ERROR_CODE: u32 = 0x887a_0020;

/// True when an HRESULT is a DXGI device-loss code: a TDR, a hung device, a
/// reset, or a driver-internal failure that removed the device.
fn is_device_removed_code(code: u32) -> bool {
    matches!(code, DXGI_ERROR_DEVICE_REMOVED_CODE | DXGI_ERROR_DEVICE_HUNG_CODE
        | DXGI_ERROR_DEVICE_RESET_CODE | DXGI_ERROR_DRIVER_INTERNAL_ERROR_CODE)
}

fn device_removed_description(code: u32) -> &'static str {
    match code {
        DXGI_ERROR_DEVICE_REMOVED_CODE => "device removed",
        DXGI_ERROR_DEVICE_HUNG_CODE => "device hung (TDR)",
        DXGI_ERROR_DEVICE_RESET_CODE => "device reset",
        DXGI_ERROR_DRIVER_INTERNAL_ERROR_CODE => "driver internal error",
        _ => "device lost",
    }
}

/// The work one submission issues: blended sampled passes for the load, copies
/// for a token memory touch, clears for the target rotation. Pure, so the
/// bandwidth plan is testable without a GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TickWork {
    pub copies: usize,
    pub draws: usize,
    pub clears: usize,
}

impl TickWork {
    pub fn plan(texture_count: usize) -> Self {
        Self {
            copies: if texture_count > 1 { COPIES_PER_TICK } else { 0 },
            draws: DRAW_PASSES_PER_TICK,
            clears: CLEARS_PER_TICK,
        }
    }

    /// DRAM bytes the copies move: each copy reads one full texture and writes
    /// another, so the traffic is twice the copied volume.
    pub fn copy_dram_bytes(&self) -> u64 { self.copies as u64 * TEXTURE_BYTES * 2 }

    /// DRAM bytes the blended, sampled passes move. A pass reads one target
    /// (`Load`), blends into a second (ROP read + write) and writes it back.
    pub fn blend_dram_bytes(&self) -> u64 {
        self.draws as u64 * TEXTURE_BYTES * PASS_DRAM_MULTIPLIER
    }

    /// Shader FLOPs the same passes issue. Used to prove the memory path, not
    /// the ALU, sets the submission period.
    pub fn shader_flops(&self) -> u64 {
        self.draws as u64 * PIXELS_PER_PASS * SHADER_ITERATIONS as u64 * SHADER_FLOPS_PER_ITERATION
    }
}

#[derive(Clone, Debug)]
struct AllocationPlan {
    target_bytes: u64,
    texture_count: usize,
}

#[derive(Clone, Debug)]
struct AllocationSummary {
    target_bytes: u64,
    allocated_bytes: u64,
    complete: bool,
    reason: Option<String>,
}

fn allocation_plan(nominal_bytes: u64) -> AllocationPlan {
    let target_bytes = ((nominal_bytes as u128 * 80 + 99) / 100).min(u64::MAX as u128) as u64;
    let requested = target_bytes.saturating_add(TEXTURE_BYTES - 1) / TEXTURE_BYTES;
    AllocationPlan {
        target_bytes,
        texture_count: requested.min(MAX_TEXTURE_COUNT as u64) as usize,
    }
}

fn allocation_summary(plan: &AllocationPlan, allocated_textures: usize) -> AllocationSummary {
    let allocated_bytes = (allocated_textures as u64).saturating_mul(TEXTURE_BYTES);
    let complete = plan.target_bytes > 0 && allocated_bytes >= plan.target_bytes;
    AllocationSummary {
        target_bytes: plan.target_bytes,
        allocated_bytes,
        complete,
        reason: (!complete).then(|| "the workload could not reach its nominal VRAM target".to_owned()),
    }
}

impl AllocationSummary {
    fn to_json(&self) -> Value {
        json!({
            "targetBytes":self.target_bytes,
            "allocatedBytes":self.allocated_bytes,
            "complete":self.complete,
            "reason":self.reason,
        })
    }
}

/// Health counters shared by the submit thread and the controller. They are the
/// fake seam for the stress checks: a test (or the runtime's fake workload) can
/// inject a device-removed event or an artifact mismatch through `record_*`
/// without a GPU, and the controller status carries the totals.
#[derive(Debug, Default)]
pub struct WorkloadHealth {
    tdr_count: AtomicU64,
    artifact_error_count: AtomicU64,
    artifact_checks: AtomicU64,
    /// Times the device stopped retiring work (event query never completed).
    hang_count: AtomicU64,
}

impl WorkloadHealth {
    pub fn new() -> Self { Self::default() }

    /// Records one device-removed/TDR observation and returns the new total.
    pub fn record_tdr(&self) -> u64 { self.tdr_count.fetch_add(1, Ordering::SeqCst) + 1 }
    /// The query deadline expired with the device still present: the GPU
    /// stopped retiring work without being removed.
    pub fn record_hang(&self) -> u64 { self.hang_count.fetch_add(1, Ordering::SeqCst) + 1 }
    pub fn hang_count(&self) -> u64 { self.hang_count.load(Ordering::SeqCst) }

    /// Records one render-integrity mismatch and returns the new total.
    pub fn record_artifact_mismatch(&self) -> u64 {
        self.artifact_error_count.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Records one completed probe readback, whether it matched or not.
    pub fn record_artifact_check(&self) -> u64 {
        self.artifact_checks.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn tdr_count(&self) -> u64 { self.tdr_count.load(Ordering::SeqCst) }
    pub fn artifact_error_count(&self) -> u64 { self.artifact_error_count.load(Ordering::SeqCst) }
    pub fn artifact_checks(&self) -> u64 { self.artifact_checks.load(Ordering::SeqCst) }
}

/// The expected RGBA8 bytes of the render-integrity probe. The HLSL writes the
/// same integer formula from `SV_Position`, so the expected image is a pure
/// function that tests can prove instead of a GPU-only constant.
fn artifact_expected_pattern() -> Vec<u8> {
    let size = ARTIFACT_SIZE as usize;
    let mut bytes = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            bytes.push(x as u8);
            bytes.push(y as u8);
            bytes.push(((x * 7 + y * 13) % 256) as u8);
            bytes.push(255);
        }
    }
    bytes
}

/// Bytes in a readback that differ from the expected pattern. A short row (the
/// driver returned less than the map claimed) counts as mismatched, so a broken
/// readback can never look clean.
/// The rotating row band the stress pass writes with an EXACT pattern.
const ARTIFACT_BAND_HEIGHT: u32 = ARTIFACT_SIZE;

/// The rotating band start for a submission (multiple of the band height).
fn artifact_band_start(tick: u64) -> u32 {
    let span = (TEXTURE_HEIGHT - ARTIFACT_BAND_HEIGHT) as u64;
    if span == 0 { 0 } else { ((tick * ARTIFACT_BAND_HEIGHT as u64) % span) as u32 }
}

/// The stressed target probed for a submission: the one drawn last.
fn artifact_probe_target(tick: u64, count: usize) -> usize {
    if count == 0 { 0 } else { ((tick as usize).wrapping_sub(1)) % count }
}

/// The fixed expectation of one band row: R=x%64, G=row%64,
/// B=(x*7+row*13)%256, A=255. The pass shader writes the same formula in the
/// band with alpha 1, so the blend stores it byte-exactly.
fn artifact_band_expected() -> Vec<u8> {
    let width = TEXTURE_WIDTH as usize;
    let height = ARTIFACT_BAND_HEIGHT as usize;
    let mut out = vec![0u8; width * height * 4];
    for row in 0..height {
        for x in 0..width {
            let i = (row * width + x) * 4;
            out[i] = (x % ARTIFACT_SIZE as usize) as u8;
            out[i + 1] = (row % ARTIFACT_SIZE as usize) as u8;
            out[i + 2] = ((x * 7 + row * 13) % 256) as u8;
            out[i + 3] = 255;
        }
    }
    out
}

/// Debug-only fault injection: flip one expected byte so the whole chain
/// (workload -> counter -> status -> abort -> runner) can be proven. The env
/// read is compiled out of release builds.
fn fault_injection_enabled() -> bool {
    #[cfg(debug_assertions)]
    {
        return std::env::var("ARC_STABILITY_FAULT_INJECT").as_deref() == Ok("1");
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

fn band_mismatched_bytes(
    expected: &[u8], width: u32, height: u32, row_pitch: u32, data: &[u8], inject: bool,
) -> u64 {
    let mut mismatched = 0u64;
    for row in 0..height as usize {
        let row_start = row * row_pitch as usize;
        for x in 0..width as usize {
            let got = row_start + x * 4;
            let want = (row * width as usize + x) * 4;
            if got + 4 > data.len() || want + 4 > expected.len() {
                mismatched += 1;
                continue;
            }
            for channel in 0..4 {
                let mut want_byte = expected[want + channel];
                if inject && row == 0 && x == 0 && channel == 0 { want_byte ^= 0xff; }
                if data[got + channel] != want_byte { mismatched += 1; }
            }
        }
    }
    mismatched
}

fn artifact_mismatched_bytes(expected: &[u8], size: u32, row_pitch: u32, data: &[u8]) -> u64 {
    let row_bytes = size as usize * 4;
    let mut mismatched = 0u64;
    for y in 0..size as usize {
        let Some(expected_row) = expected.get(y * row_bytes..(y + 1) * row_bytes) else {
            return mismatched + row_bytes as u64;
        };
        let start = y.saturating_mul(row_pitch as usize);
        let Some(row) = data.get(start..start.saturating_add(row_bytes)) else {
            return mismatched + (size as usize - y) as u64 * row_bytes as u64;
        };
        mismatched += expected_row.iter().zip(row).filter(|(expected, actual)| expected != actual).count() as u64;
    }
    mismatched
}

pub trait WorkloadController: Send + Sync {
    /// Starts the workload. A refusal is returned as `{started:false,reason}`
    /// so the Stability Lab can stay monitor-only without delegating.
    fn start(&self, target: &Value) -> Result<Value, String>;
    fn stop(&self) -> Result<(), String>;
    fn status(&self) -> Value;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterRow {
    pub luid: Option<String>,
    pub vendor_id: u16,
    pub device_id: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterIdentity {
    pub luid: Option<String>,
    pub vendor_id: Option<u16>,
    pub device_id: Option<u16>,
}

fn field<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|key| value.get(*key).filter(|value| !value.is_null()))
}

fn number_to_u32(value: &Value) -> Option<u32> {
    let number = value.as_f64()?;
    if !number.is_finite() || number.fract() != 0.0 || number.abs() > 9_007_199_254_740_991.0 { return None; }
    Some(number as i64 as u32)
}

fn parse_luid_part(text: &str) -> Option<u32> {
    let text = text.trim();
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        if hex.is_empty() || hex.len() > 8 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) { return None; }
        return u32::from_str_radix(hex, 16).ok();
    }
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) { return None; }
    text.parse::<u32>().ok()
}

/// Returns `(high, low)` because DXGI and the renderer key use high:low order.
pub fn normalize_luid(value: &Value) -> Option<(u32, u32)> {
    if let Some(text) = value.as_str() {
        let (high, low) = text.split_once(':')?;
        return Some((parse_luid_part(high)?, parse_luid_part(low)?));
    }
    if let Some(items) = value.as_array() {
        if items.len() < 2 { return None; }
        return Some((number_to_u32(&items[1])?, number_to_u32(&items[0])?));
    }
    if value.is_object() {
        let low = field(value, &["low", "LowPart", "lowPart"]).and_then(number_to_u32)?;
        let high = field(value, &["high", "HighPart", "highPart"]).and_then(number_to_u32)?;
        return Some((high, low));
    }
    None
}

fn normalize_pci_id(value: &Value) -> Option<u16> {
    if let Some(number) = value.as_f64() {
        if !number.is_finite() || number.fract() != 0.0 || number.abs() > 9_007_199_254_740_991.0 { return None; }
        return Some((number as i64 as u32 & 0xffff) as u16);
    }
    let text = value.as_str()?.trim();
    let text = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")).unwrap_or(text);
    if text.is_empty() || text.len() > 8 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) { return None; }
    u32::from_str_radix(text, 16).ok().map(|value| (value & 0xffff) as u16)
}

pub fn adapter_identity_of(target: &Value) -> AdapterIdentity {
    let physical = target.get("physicalTarget").filter(|value| value.is_object()).unwrap_or(target);
    let luid = field(physical, &["osLuid", "controllerLuid", "luid", "adapterLuid"])
        .and_then(normalize_luid)
        .map(|(high, low)| format!("{high}:{low}"));
    let vendor_id = field(physical, &["pciVendorId", "vendorId"]).and_then(normalize_pci_id);
    let device_id = field(physical, &["pciDeviceId", "deviceId"]).and_then(normalize_pci_id);
    AdapterIdentity { luid, vendor_id, device_id }
}

/// Exact DXGI identity first, then a unique PCI vendor/device pair. Ambiguous
/// or missing identities fail closed instead of falling back to adapter zero.
pub fn choose_adapter(rows: &[AdapterRow], target: &Value) -> Result<usize, String> {
    let wanted = adapter_identity_of(target);
    if wanted.luid.is_none() && (wanted.vendor_id.is_none() || wanted.device_id.is_none()) {
        return Err("the selected GPU has no stable DXGI identity".into());
    }
    if let Some(luid) = wanted.luid.as_deref() {
        let exact: Vec<usize> = rows.iter().enumerate()
            .filter(|(_, row)| row.luid.as_deref() == Some(luid))
            .map(|(index, _)| index).collect();
        if exact.len() == 1 { return Ok(exact[0]); }
        if exact.len() > 1 { return Err("the selected GPU identity is ambiguous".into()); }
    }
    if let (Some(vendor_id), Some(device_id)) = (wanted.vendor_id, wanted.device_id) {
        let pci: Vec<usize> = rows.iter().enumerate()
            .filter(|(_, row)| row.vendor_id == vendor_id && row.device_id == device_id)
            .map(|(index, _)| index).collect();
        if pci.len() == 1 { return Ok(pci[0]); }
    }
    Err("DXGI could not match the selected GPU".into())
}

struct ActiveWorkload {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    adapter_luid: String,
    tick: Arc<AtomicU64>,
    errors: Arc<AtomicU64>,
    draws: Arc<AtomicU64>,
    copies: Arc<AtomicU64>,
    health: Arc<WorkloadHealth>,
    last_error: Arc<Mutex<Option<String>>>,
    allocation: Value,
}

pub struct D3d11Workload {
    active: Mutex<Option<ActiveWorkload>>,
    last: Mutex<Value>,
}

impl D3d11Workload {
    pub fn new() -> Self {
        Self { active: Mutex::new(None), last: Mutex::new(empty_workload_status()) }
    }
}

impl Default for D3d11Workload { fn default() -> Self { Self::new() } }

fn empty_workload_status() -> Value {
    json!({"active":false,"tick":0,"workloadSubmits":0,"workloadErrors":0,
        "workloadDraws":0,"workloadCopies":0,
        "tdrCount":0,"artifactErrorCount":0,"artifactChecks":0,
        "workloadError":null,"workloadThreadFinished":false})
}

fn active_workload_status(active: &ActiveWorkload) -> Value {
    let error = active.last_error.lock().ok().and_then(|error| error.clone());
    json!({
        "active":true,
        "adapterLuid":active.adapter_luid,
        "tick":active.tick.load(Ordering::SeqCst),
        "workloadSubmits":active.tick.load(Ordering::SeqCst),
        "workloadErrors":active.errors.load(Ordering::SeqCst),
        "workloadDraws":active.draws.load(Ordering::SeqCst),
        "workloadCopies":active.copies.load(Ordering::SeqCst),
        // Stress-check evidence: a non-zero tdrCount or artifactErrorCount is a
        // run failure, not a diagnostic. artifactChecks proves the probe ran.
        "tdrCount":active.health.tdr_count(),
        "artifactErrorCount":active.health.artifact_error_count(),
        "artifactChecks":active.health.artifact_checks(),
        "workloadHangs":active.health.hang_count(),
        "workloadError":error,
        "workloadThreadFinished":active.handle.as_ref().is_some_and(JoinHandle::is_finished),
        "allocation":active.allocation,
    })
}

impl WorkloadController for D3d11Workload {
    fn start(&self, target: &Value) -> Result<Value, String> {
        let _ = self.stop();
        if let Ok(mut last) = self.last.lock() { *last = empty_workload_status(); }
        #[cfg(windows)]
        { Ok(native_start(self, target)) }
        #[cfg(not(windows))]
        {
            let _ = target;
            Ok(json!({"started":false,"reason":"the selected GPU workload is unavailable on this platform"}))
        }
    }

    fn stop(&self) -> Result<(), String> {
        let active = self.active.lock().map_err(|_| "stability workload lock failed")?.take();
        let Some(mut active) = active else { return Ok(()); };
        active.stop.store(true, Ordering::Release);
        let mut detached = false;
        if let Some(handle) = active.handle.take() {
            match join_with_deadline(handle, WORKLOAD_STOP_DEADLINE) {
                JoinOutcome::Finished => {}
                JoinOutcome::Panicked => {
                    active.errors.fetch_add(1, Ordering::SeqCst);
                    if let Ok(mut error) = active.last_error.lock() {
                        *error = Some("stability workload thread panicked".into());
                    }
                }
                JoinOutcome::Detached => {
                    detached = true;
                    active.errors.fetch_add(1, Ordering::SeqCst);
                    if let Ok(mut error) = active.last_error.lock() {
                        *error = Some("stability workload did not stop within 2 s; the thread was detached".into());
                    }
                }
            }
        }
        let mut last = active_workload_status(&active);
        last["active"] = json!(false);
        if detached {
            last["workloadThreadDetached"] = json!(true);
        } else {
            last["workloadThreadFinished"] = json!(true);
        }
        if let Ok(mut saved) = self.last.lock() { *saved = last; }
        Ok(())
    }

    fn status(&self) -> Value {
        if let Ok(active) = self.active.lock() {
            if let Some(active) = active.as_ref() { return active_workload_status(active); }
        }
        self.last.lock().map(|last| last.clone()).unwrap_or_else(|_| empty_workload_status())
    }
}

#[cfg(windows)]
fn native_start(workload: &D3d11Workload, target: &Value) -> Value {
    let health = Arc::new(WorkloadHealth::new());
    match d3d::build_and_spawn(target, health.clone()) {
        Ok((resources, adapter_luid, device_key)) => {
            let allocation = resources.allocation.to_json();
            let stop = Arc::new(AtomicBool::new(false));
            let tick = Arc::new(AtomicU64::new(0));
            let errors = Arc::new(AtomicU64::new(0));
            let draws = Arc::new(AtomicU64::new(0));
            let copies = Arc::new(AtomicU64::new(0));
            let last_error = Arc::new(Mutex::new(None));
            let thread_stop = stop.clone();
            let thread_tick = tick.clone();
            let thread_errors = errors.clone();
            let thread_draws = draws.clone();
            let thread_copies = copies.clone();
            let thread_last_error = last_error.clone();
            let thread_health = health.clone();
            let spawned = thread::Builder::new().name("arc-stability-workload".into())
                .spawn(move || {
                    let mut resources = resources;
                    // A device that stops retiring work without being removed
                    // never signals the event query. Bound the wait and record
                    // its own reason, so the run cannot finish "passed".
                    const HANG_DEADLINE_MS: u64 = 5000;
                    let mut busy_since: Option<std::time::Instant> = None;
                    // Set when the loop leaves on an error; the window-end probe
                    // only runs on a clean stop so it cannot double-count.
                    let mut failed = false;
                    while !thread_stop.load(Ordering::Acquire) {
                        let submitted_at = std::time::Instant::now();
                        // Counts before this submission: a submit that gets past
                        // the event-query gate means the previous batch has
                        // retired, so these totals are completed (retired) work.
                        // Publishing them proves the 3-D path executes rather
                        // than only being queued.
                        let (retired_draws, retired_copies) = resources.issued();
                        match resources.submit() {
                            d3d::Submit::Submitted => {
                                busy_since = None;
                                thread_tick.fetch_add(1, Ordering::SeqCst);
                                thread_draws.store(retired_draws, Ordering::SeqCst);
                                thread_copies.store(retired_copies, Ordering::SeqCst);
                            }
                            // The event query is the submission backpressure.
                            // Re-check immediately after each submit; only a
                            // pending query sleeps, avoiding an artificial
                            // idle gap without busy-spinning.
                            d3d::Submit::Busy => {
                                let since = *busy_since.get_or_insert_with(std::time::Instant::now);
                                if since.elapsed() >= Duration::from_millis(HANG_DEADLINE_MS) {
                                    thread_health.record_hang();
                                    if let Ok(mut last_error) = thread_last_error.lock() {
                                        *last_error = Some(format!(
                                            "the stability workload stopped retiring work for {HANG_DEADLINE_MS} ms without a device-removed event"
                                        ));
                                    }
                                    failed = true;
                                    break;
                                }
                                thread::sleep(Duration::from_millis(BUSY_RETRY_MS));
                            }
                            d3d::Submit::DeviceRemoved(code) => {
                                // The counter was raised by `Submit::submit` through
                                // the shared health seam; the runtime sees it on its
                                // next status poll and aborts the run.
                                thread_errors.fetch_add(1, Ordering::SeqCst);
                                if let Ok(mut last_error) = thread_last_error.lock() {
                                    *last_error = Some(format!(
                                        "D3D11 {} (0x{code:08x}) during the stability workload",
                                        device_removed_description(code)));
                                }
                                failed = true;
                                break;
                            }
                            d3d::Submit::ArtifactMismatch => {
                                // The health counter is the signal; the workload
                                // must not keep rendering after a mismatched probe.
                                if let Ok(mut last_error) = thread_last_error.lock() {
                                    *last_error = Some("stability workload render-integrity check failed".into());
                                }
                                failed = true;
                                break;
                            }
                            d3d::Submit::Failed(error) => {
                                thread_errors.fetch_add(1, Ordering::SeqCst);
                                if let Ok(mut last_error) = thread_last_error.lock() {
                                    *last_error = Some(error);
                                }
                                failed = true;
                                break;
                            }
                        }
                        if let Some(idle) = Duration::from_millis(MIN_SUBMIT_INTERVAL_MS)
                            .checked_sub(submitted_at.elapsed())
                        {
                            thread::sleep(idle);
                        }
                    }
                    if !failed {
                        // Window-end probe: the window is ending, so the
                        // last-drawn band is checked before the report is built.
                        match resources.probe_now() {
                            d3d::ArtifactCheck::Clean => {}
                            d3d::ArtifactCheck::Mismatch => {
                                thread_health.record_artifact_mismatch();
                                if let Ok(mut last_error) = thread_last_error.lock() {
                                    *last_error = Some("stability workload final band probe failed".into());
                                }
                            }
                            d3d::ArtifactCheck::DeviceRemoved(code) => {
                                thread_health.record_tdr();
                                thread_errors.fetch_add(1, Ordering::SeqCst);
                                if let Ok(mut last_error) = thread_last_error.lock() {
                                    *last_error = Some(format!(
                                        "D3D11 {} during the final band probe",
                                        device_removed_description(code)));
                                }
                            }
                            d3d::ArtifactCheck::Failed(error) => {
                                thread_errors.fetch_add(1, Ordering::SeqCst);
                                if let Ok(mut last_error) = thread_last_error.lock() {
                                    *last_error = Some(error);
                                }
                            }
                        }
                    }
                });
            let handle = match spawned {
                Ok(handle) => handle,
                Err(error) => return json!({"started":false,"reason":error.to_string()}),
            };
            let active = ActiveWorkload {
                stop, handle: Some(handle), adapter_luid: adapter_luid.clone(),
                tick, errors, draws, copies, health, last_error, allocation: allocation.clone(),
            };
            match workload.active.lock() {
                Ok(mut slot) => *slot = Some(active),
                Err(_) => {
                    active.stop.store(true, Ordering::Release);
                    if let Some(handle) = active.handle { let _ = handle.join(); }
                    return json!({"started":false,"reason":"stability workload lock failed"});
                }
            }
            json!({"started":true,"adapterLuid":adapter_luid,"deviceKey":device_key,"allocation":allocation})
        }
        Err(error) => json!({
            "started":false,
            "reason":error.reason,
            "allocation":error.allocation.map(|allocation| allocation.to_json()),
        }),
    }
}

#[cfg(windows)]
mod d3d {
    use super::*;
    use std::ffi::c_void;
    use windows::core::PCSTR;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::{
        ID3DBlob, ID3DInclude, D3D_DRIVER_TYPE_UNKNOWN, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11BlendState, ID3D11Buffer, ID3D11ClassLinkage, ID3D11DepthStencilView,
        ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader, ID3D11Query,
        ID3D11RenderTargetView, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
        D3D11_ASYNC_GETDATA_DONOTFLUSH, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET,
        D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_BUFFER_DESC,
        D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD,
        D3D11_BLEND_SRC_ALPHA, D3D11_BLEND_ZERO, D3D11_COLOR_WRITE_ENABLE_ALL,
        D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_FLAG, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
        D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11_VIEWPORT,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, DXGI_ERROR_NOT_FOUND,
    };

    const VERTEX_SHADER: &str = r#"
struct VSOut { float4 position : SV_Position; float2 uv : TEXCOORD0; };
VSOut main(uint vertexId : SV_VertexID) {
  float2 position = vertexId == 0 ? float2(-1, -1) : (vertexId == 1 ? float2(-1, 3) : float2(3, -1));
  VSOut output; output.position = float4(position, 0, 1); output.uv = position * 0.5 + 0.5; return output;
}"#;

    /// The pass shader, generated from the sizing constants so the plan and the
    /// HLSL cannot drift apart. The `Load` is the pass's DRAM read; the blend
    /// state (not the shader) is what turns the write into a read-modify-write.
    pub(super) fn pixel_shader_source() -> String {
        format!(r#"
Texture2D<float4> g_input : register(t0);
cbuffer Band : register(b0) {{ uint g_band; }};
struct VSOut {{ float4 position : SV_Position; float2 uv : TEXCOORD0; }};
float4 main(VSOut input) : SV_Target {{
  // The rotating band is written with an EXACT pattern and alpha 1, so the
  // SRC_ALPHA/INV_SRC_ALPHA blend stores it byte-exactly. That is what makes
  // the probe validate data produced by the stress passes on the real targets.
  uint2 px = uint2(input.position.xy);
  if (px.y >= g_band && px.y < g_band + {band}u) {{
    uint row = px.y - g_band;
    return float4(
      float(px.x % {size}u) / 255.0,
      float(row % {size}u) / 255.0,
      float((px.x * 7u + row * 13u) % 256u) / 255.0,
      1.0);
  }}
  float4 tex = g_input.Load(int3(int2(input.uv * float2({width}.0, {height}.0)), 0));
  float3 seed = tex.rgb * 0.37 + float3(input.uv, 0.37);
  // Four independent accumulators: with a light loop this keeps the ALU busy
  // without letting it become the bottleneck the memory path is meant to be.
  float3 a = seed;
  float3 b = frac(seed * 1.6180339 + 0.113);
  float3 c = frac(b * 1.7320508 + 0.271);
  float3 d = frac(c * 2.2360679 + 0.419);
  [loop] for (uint i = 0; i < {iterations}; ++i) {{
    a = frac(a * 1.6180339 + 0.6180339);
    b = frac(b * 1.7320508 + 0.7320508);
    c = frac(c * 2.2360679 + 0.2360679);
    d = frac(d * 2.6457513 + 0.6457513);
  }}
  // Alpha 0.25 into a SRC_ALPHA/INV_SRC_ALPHA blend: the ROP folds the pass into
  // the target, so the surface is read as well as written.
  return float4((a + b + c + d) * 0.25, 0.25);
}}"#, width = TEXTURE_WIDTH, height = TEXTURE_HEIGHT, iterations = SHADER_ITERATIONS,
            band = ARTIFACT_BAND_HEIGHT, size = ARTIFACT_SIZE)
    }

    /// The render-integrity probe shader. It writes the same integer formula as
    /// `artifact_expected_pattern`, so the readback has a byte-exact expectation
    /// instead of a tolerance. `SV_Position` carries the pixel centre
    /// (x + 0.5), and the `uint2` cast truncates back to the integer pixel.
    pub(super) fn artifact_shader_source() -> String {
        format!(r#"
struct VSOut {{ float4 position : SV_Position; float2 uv : TEXCOORD0; }};
float4 main(VSOut input) : SV_Target {{
  uint2 pixel = uint2(input.position.xy);
  return float4(
    float(pixel.x % {size}u) / 255.0,
    float(pixel.y % {size}u) / 255.0,
    float((pixel.x * 7u + pixel.y * 13u) % 256u) / 255.0,
    1.0);
}}"#, size = ARTIFACT_SIZE)
    }

    pub enum Submit {
        Submitted,
        Busy,
        Failed(String),
        /// The device returned a device-loss HRESULT; the health counter has
        /// already been raised.
        DeviceRemoved(u32),
        /// The render-integrity probe did not match; the counter is raised.
        ArtifactMismatch,
    }

    pub(super) enum ArtifactCheck { Clean, Mismatch, DeviceRemoved(u32), Failed(String) }

    pub struct BuildError {
        pub reason: String,
        pub allocation: Option<AllocationSummary>,
    }

    impl From<String> for BuildError {
        fn from(reason: String) -> Self { Self { reason, allocation: None } }
    }

    impl From<&str> for BuildError {
        fn from(reason: &str) -> Self { Self { reason: reason.to_owned(), allocation: None } }
    }

    pub struct Resources {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        query: ID3D11Query,
        vertex: ID3D11VertexShader,
        pixel: ID3D11PixelShader,
        blend: ID3D11BlendState,
        /// STAGING copy of one 3072 x 64 band of a stressed target.
        band_staging: ID3D11Texture2D,
        /// 16-byte constant buffer carrying the rotating band start.
        band_buffer: ID3D11Buffer,
        band_expected: Vec<u8>,
        band: u32,
        /// Submissions left before the next probe readback.
        probe_countdown: u64,
        /// Submissions between probe readbacks for this run.
        probe_interval: u64,
        health: Arc<WorkloadHealth>,
        textures: Vec<ID3D11Texture2D>,
        views: Vec<ID3D11RenderTargetView>,
        srvs: Vec<ID3D11ShaderResourceView>,
        viewport: D3D11_VIEWPORT,
        color: [f32; 4],
        tick: usize,
        query_pending: bool,
        work: TickWork,
        issued_draws: u64,
        issued_copies: u64,
        pub(super) allocation: AllocationSummary,
    }

    impl Resources {
        /// Cumulative draws and copies the renderer has issued. The caller
        /// publishes both so a run can prove the 3-D path executes rather than
        /// being queued behind copies forever.
        pub fn issued(&self) -> (u64, u64) { (self.issued_draws, self.issued_copies) }

        /// `GetDeviceRemovedReason`. Any failure here is a device-loss
        /// observation: the DXGI call returns S_OK while the device is alive, and
        /// a non-zero reason after a TDR. This is the authoritative signal behind
        /// `tdrCount`; a failed `GetData`/`Map` classified through
        /// `is_device_removed_code` is the closest fallback when the device
        /// cannot even report a reason.
        fn device_removed_code(&self) -> Option<u32> {
            match unsafe { self.device.GetDeviceRemovedReason() } {
                Ok(()) => None,
                Err(error) => Some(error.code().0 as u32),
            }
        }

        /// Reads back the rotating 64-row band of a STRESSED target: the pass
        /// shader writes that band with an exact pattern (alpha 1), so the copy
        /// proves the surface the stress passes render into, not a private
        /// canary texture. Runs every `ARTIFACT_CHECK_INTERVAL` submissions,
        /// before the heavy batch, so the blocking map waits for 768 KiB.
        /// One probe of the most recently drawn target/band. Runs when a window
        /// ends, so the final state of the window is checked even if the
        /// periodic probe never landed on that band.
        pub(super) fn probe_now(&mut self) -> ArtifactCheck {
            self.check_band(self.tick as u64)
        }

        fn check_band(&mut self, tick: u64) -> ArtifactCheck {
            // Submission 0 has not rendered the band yet.
            if tick == 0 { return ArtifactCheck::Clean; }
            let count = self.textures.len();
            if count == 0 { return ArtifactCheck::Failed("D3D11 workload has no render targets".into()); }
            let index = artifact_probe_target(tick, count);
            let band = artifact_band_start(tick - 1);
            let source = self.textures[index].clone();
            let region = D3D11_BOX {
                left: 0, top: band, front: 0,
                right: TEXTURE_WIDTH, bottom: band + ARTIFACT_BAND_HEIGHT, back: 1,
            };
            unsafe {
                self.context.CopySubresourceRegion(&self.band_staging, 0, 0, 0, 0, &source, 0, Some(&region));
                self.context.Flush();
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if let Err(error) = unsafe {
                self.context.Map(&self.band_staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            } {
                let code = error.code().0 as u32;
                return if is_device_removed_code(code) {
                    ArtifactCheck::DeviceRemoved(code)
                } else {
                    ArtifactCheck::Failed(format!("D3D11 artifact readback map failed (0x{code:08x})"))
                };
            }
            let bytes = (mapped.RowPitch as usize).saturating_mul(ARTIFACT_BAND_HEIGHT as usize);
            let result = if mapped.pData.is_null() || bytes == 0 {
                ArtifactCheck::Failed("D3D11 artifact readback returned no data".into())
            } else {
                let data = unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, bytes) };
                let mismatched = band_mismatched_bytes(
                    &self.band_expected, TEXTURE_WIDTH, ARTIFACT_BAND_HEIGHT, mapped.RowPitch, data,
                    fault_injection_enabled(),
                );
                if mismatched == 0 { ArtifactCheck::Clean } else { ArtifactCheck::Mismatch }
            };
            unsafe { self.context.Unmap(&self.band_staging, 0); }
            self.health.record_artifact_check();
            result
        }

        pub fn submit(&mut self) -> Submit {
            // Before the event-query gate: a hung device may never signal the
            // query, so a `Busy` return here could otherwise spin forever
            // without ever observing the removal.
            if let Some(code) = self.device_removed_code() {
                self.health.record_tdr();
                return Submit::DeviceRemoved(code);
            }
            if self.query_pending {
                let mut complete = 0u32;
                let result = unsafe {
                    self.context.GetData(&self.query, Some(&mut complete as *mut u32 as *mut c_void),
                        4, D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32)
                };
                if let Err(error) = result {
                    let code = error.code().0 as u32;
                    // A removed device commonly surfaces here first; count it as
                    // a TDR rather than a generic workload error.
                    if is_device_removed_code(code) {
                        self.health.record_tdr();
                        return Submit::DeviceRemoved(code);
                    }
                    return Submit::Failed(format!("D3D11 event query GetData failed (0x{code:08x})"));
                }
                if complete == 0 { return Submit::Busy; }
                self.query_pending = false;
            }
            if self.probe_countdown == 0 {
                self.probe_countdown = self.probe_interval;
                match self.check_band(self.tick as u64) {
                    ArtifactCheck::Clean => {}
                    ArtifactCheck::Mismatch => {
                        self.health.record_artifact_mismatch();
                        return Submit::ArtifactMismatch;
                    }
                    ArtifactCheck::DeviceRemoved(code) => {
                        self.health.record_tdr();
                        return Submit::DeviceRemoved(code);
                    }
                    ArtifactCheck::Failed(error) => return Submit::Failed(error),
                }
            }
            self.probe_countdown -= 1;
            let count = self.textures.len();
            if count == 0 { return Submit::Failed("D3D11 workload has no render targets".into()); }
            let work = self.work;
            for pass in 0..work.copies {
                let source = &self.textures[(pass + self.tick) % count];
                let destination = &self.textures[(pass + self.tick + 1) % count];
                unsafe { self.context.CopyResource(destination, source); }
            }
            // The rotating exact-pattern band the probe reads back next time.
            let band = artifact_band_start(self.tick as u64);
            if band != self.band {
                self.band = band;
                unsafe {
                    self.context.UpdateSubresource(
                        &self.band_buffer, 0, None,
                        &band as *const u32 as *const c_void, 0, 0,
                    );
                }
            }
            unsafe {
                self.context.VSSetShader(&self.vertex, None);
                self.context.PSSetShader(&self.pixel, None);
                self.context.PSSetConstantBuffers(0, Some(&[Some(self.band_buffer.clone())]));
                self.context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                self.context.RSSetViewports(Some(&[self.viewport]));
                // The blend is what makes each pass a read-modify-write of the
                // whole target: a write-only pass would be compressible and the
                // memory load would vanish again, exactly like the copies did.
                self.context.OMSetBlendState(Some(&self.blend), None, u32::MAX);
            }
            for pass in 0..work.draws {
                let index = (pass + self.tick) % count;
                // Sample one target while rendering another: a render target may
                // not be bound as an SRV at the same time, and the pass needs a
                // real read on top of the blend's read of its own destination.
                let source = self.srvs[(index + 1) % count].clone();
                let view = self.views[index].clone();
                unsafe {
                    self.context.OMSetRenderTargets(Some(&[Some(view)]), None::<&ID3D11DepthStencilView>);
                    self.context.PSSetShaderResources(0, Some(&[Some(source)]));
                    self.context.Draw(3, 0);
                }
            }
            unsafe { self.context.PSSetShaderResources(0, Some(&[None])); }
            for pass in 0..work.clears {
                let view = &self.views[(pass + self.tick) % count];
                unsafe { self.context.ClearRenderTargetView(view, &self.color); }
            }
            // End marks the batch; Flush pushes it to the GPU now, and the next
            // submit polls this query, so the draw queue cannot drain behind a
            // later batch. That fence is what keeps the 3-D node occupied.
            unsafe {
                self.context.End(&self.query);
                self.context.Flush();
            }
            self.query_pending = true;
            self.tick += 1;
            self.issued_draws += work.draws as u64;
            self.issued_copies += work.copies as u64;
            // A TDR can also complete during this batch: the next submit would
            // catch it, but reporting it now shortens the run's exposure by one
            // period and keeps the health counter close to the event.
            if let Some(code) = self.device_removed_code() {
                self.health.record_tdr();
                return Submit::DeviceRemoved(code);
            }
            Submit::Submitted
        }
    }

    pub(super) fn compile(source: &str, entry: &str, entry_pc: PCSTR, target: PCSTR) -> Result<Vec<u8>, String> {
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        let result = unsafe {
            D3DCompile(source.as_ptr().cast(), source.len(),
                windows::core::s!("arc-power-stability.hlsl"), None, None::<&ID3DInclude>,
                entry_pc, target, 0, 0, &mut code, Some(&mut errors))
        };
        if let Err(error) = result {
            let mut message = format!("HLSL {entry} compilation failed (0x{:08x})", error.code().0 as u32);
            if let Some(blob) = errors {
                let pointer = unsafe { blob.GetBufferPointer() } as *const u8;
                let size = unsafe { blob.GetBufferSize() };
                if !pointer.is_null() && size > 0 {
                    let bytes = unsafe { std::slice::from_raw_parts(pointer, size) };
                    let text = String::from_utf8_lossy(bytes);
                    message.push_str(": ");
                    message.push_str(text.trim());
                }
            }
            return Err(message);
        }
        let blob = code.ok_or_else(|| format!("HLSL {entry} compiler returned no bytecode"))?;
        let pointer = unsafe { blob.GetBufferPointer() } as *const u8;
        let size = unsafe { blob.GetBufferSize() };
        if pointer.is_null() || size == 0 { return Err(format!("HLSL {entry} compiler returned no bytecode")); }
        Ok(unsafe { std::slice::from_raw_parts(pointer, size) }.to_vec())
    }

    fn enumerate() -> Result<Vec<(AdapterRow, IDXGIAdapter1)>, String> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }
            .map_err(|error| format!("DXGI factory creation failed (0x{:08x})", error.code().0 as u32))?;
        let mut adapters = Vec::new();
        for index in 0..32u32 {
            match unsafe { factory.EnumAdapters1(index) } {
                Ok(adapter) => match unsafe { adapter.GetDesc1() } {
                    Ok(description) => adapters.push((AdapterRow {
                        luid: Some(format!("{}:{}", description.AdapterLuid.HighPart as u32, description.AdapterLuid.LowPart)),
                        vendor_id: description.VendorId as u16,
                        device_id: description.DeviceId as u16,
                    }, adapter)),
                    Err(_) => { /* skip an adapter without a description */ }
                },
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(_) => continue,
            }
        }
        if adapters.is_empty() { return Err("DXGI did not enumerate a graphics adapter".into()); }
        Ok(adapters)
    }

    pub fn build_and_spawn(target: &Value, health: Arc<WorkloadHealth>) -> Result<(Resources, String, Option<String>), BuildError> {
        let adapters = enumerate()?;
        let rows: Vec<AdapterRow> = adapters.iter().map(|(row, _)| row.clone()).collect();
        let selected = choose_adapter(&rows, target)?;
        let adapter = &adapters[selected].1;
        let adapter_description = unsafe { adapter.GetDesc1() }
            .map_err(|error| format!("DXGI adapter description failed (0x{:08x})", error.code().0 as u32))?;
        let plan = allocation_plan(adapter_description.DedicatedVideoMemory as u64);
        if plan.target_bytes == 0 || plan.texture_count == 0 {
            return Err(BuildError {
                reason: "selected adapter reports no dedicated VRAM capacity".into(),
                allocation: Some(allocation_summary(&plan, 0)),
            });
        }
        let adapter_luid = rows[selected].luid.clone().unwrap_or_default();
        let device_key = target.get("deviceKey").and_then(Value::as_str).map(str::to_owned);

        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        unsafe {
            D3D11CreateDevice(adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0), None, D3D11_SDK_VERSION,
                Some(&mut device), None, Some(&mut context))
        }.map_err(|error| format!("D3D11 device creation failed (0x{:08x})", error.code().0 as u32))?;
        let device = device.ok_or("D3D11 device creation returned no device")?;
        let context = context.ok_or("D3D11 device creation returned no context")?;

        let mut query = None;
        let query_desc = D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 };
        unsafe { device.CreateQuery(&query_desc, Some(&mut query)) }
            .map_err(|error| format!("D3D11 event query creation failed (0x{:08x})", error.code().0 as u32))?;
        let query = query.ok_or("D3D11 event query creation returned no query")?;

        let vertex_code = compile(VERTEX_SHADER, "main", windows::core::s!("main"), windows::core::s!("vs_5_0"))?;
        let pixel_source = pixel_shader_source();
        let pixel_code = compile(&pixel_source, "main", windows::core::s!("main"), windows::core::s!("ps_5_0"))?;
        let mut vertex = None;
        let mut pixel = None;
        unsafe {
            device.CreateVertexShader(&vertex_code, None::<&ID3D11ClassLinkage>, Some(&mut vertex))
                .map_err(|error| format!("D3D11 stability shader creation failed (0x{:08x})", error.code().0 as u32))?;
            device.CreatePixelShader(&pixel_code, None::<&ID3D11ClassLinkage>, Some(&mut pixel))
                .map_err(|error| format!("D3D11 stability shader creation failed (0x{:08x})", error.code().0 as u32))?;
        }
        let vertex = vertex.ok_or("D3D11 vertex shader creation returned no shader")?;
        let pixel = pixel.ok_or("D3D11 pixel shader creation returned no shader")?;

        // Alpha blend, not a plain overwrite: the destination read is what makes
        // the pass cost DRAM instead of being a compressible write-only fill.
        let mut blend_desc: D3D11_BLEND_DESC = unsafe { std::mem::zeroed() };
        blend_desc.RenderTarget[0].BlendEnable = true.into();
        blend_desc.RenderTarget[0].SrcBlend = D3D11_BLEND_SRC_ALPHA;
        blend_desc.RenderTarget[0].DestBlend = D3D11_BLEND_INV_SRC_ALPHA;
        blend_desc.RenderTarget[0].BlendOp = D3D11_BLEND_OP_ADD;
        blend_desc.RenderTarget[0].SrcBlendAlpha = D3D11_BLEND_ONE;
        blend_desc.RenderTarget[0].DestBlendAlpha = D3D11_BLEND_ZERO;
        blend_desc.RenderTarget[0].BlendOpAlpha = D3D11_BLEND_OP_ADD;
        blend_desc.RenderTarget[0].RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8;
        let mut blend = None;
        unsafe { device.CreateBlendState(&blend_desc, Some(&mut blend)) }
            .map_err(|error| format!("D3D11 stability blend state creation failed (0x{:08x})", error.code().0 as u32))?;
        let blend = blend.ok_or("D3D11 stability blend state creation returned no state")?;

        let description = D3D11_TEXTURE2D_DESC {
            Width: TEXTURE_WIDTH,
            Height: TEXTURE_HEIGHT,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32 | D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut textures = Vec::with_capacity(plan.texture_count);
        let mut views = Vec::with_capacity(plan.texture_count);
        let mut srvs = Vec::with_capacity(plan.texture_count);
        let mut allocation_error = None;
        for _ in 0..plan.texture_count {
            let mut texture = None;
            if let Err(error) = unsafe { device.CreateTexture2D(&description, None, Some(&mut texture)) } {
                allocation_error = Some(format!("D3D11 render target creation failed (0x{:08x})", error.code().0 as u32));
                break;
            }
            let Some(texture) = texture else {
                allocation_error = Some("D3D11 render target creation returned no texture".into());
                break;
            };
            let mut view = None;
            if let Err(error) = unsafe { device.CreateRenderTargetView(&texture, None, Some(&mut view)) } {
                allocation_error = Some(format!("D3D11 render view creation failed (0x{:08x})", error.code().0 as u32));
                break;
            }
            let Some(view) = view else {
                allocation_error = Some("D3D11 render view creation returned no view".into());
                break;
            };
            let mut srv = None;
            if let Err(error) = unsafe { device.CreateShaderResourceView(&texture, None, Some(&mut srv)) } {
                allocation_error = Some(format!("D3D11 stability view creation failed (0x{:08x})", error.code().0 as u32));
                break;
            }
            let Some(srv) = srv else {
                allocation_error = Some("D3D11 stability view creation returned no view".into());
                break;
            };
            textures.push(texture);
            views.push(view);
            srvs.push(srv);
        }
        if textures.is_empty() {
            return Err(BuildError {
                reason: allocation_error.unwrap_or_else(|| "D3D11 could not allocate any stability render targets".into()),
                allocation: Some(allocation_summary(&plan, 0)),
            });
        }
        let mut allocation = allocation_summary(&plan, textures.len());
        if !allocation.complete {
            if let Some(reason) = allocation_error { allocation.reason = Some(reason); }
        }

        // Render-integrity probe: a STAGING copy of one rotating 64-row band of
        // the real 3072 x 3072 stress targets, plus the constant buffer that
        // tells the pass shader where to write the exact pattern. Required, not
        // optional: a run that cannot read its own output must not claim render
        // integrity, so a failure here fails the workload start.
        let band_description = D3D11_TEXTURE2D_DESC {
            Width: TEXTURE_WIDTH,
            Height: ARTIFACT_BAND_HEIGHT,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut band_staging = None;
        unsafe { device.CreateTexture2D(&band_description, None, Some(&mut band_staging)) }
            .map_err(|error| format!("D3D11 artifact staging texture creation failed (0x{:08x})", error.code().0 as u32))?;
        let band_staging = band_staging.ok_or("D3D11 artifact staging texture creation returned no texture")?;
        let buffer_description = D3D11_BUFFER_DESC {
            ByteWidth: 16,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut band_buffer = None;
        unsafe { device.CreateBuffer(&buffer_description, None, Some(&mut band_buffer)) }
            .map_err(|error| format!("D3D11 band constant buffer creation failed (0x{:08x})", error.code().0 as u32))?;
        let band_buffer = band_buffer.ok_or("D3D11 band constant buffer creation returned no buffer")?;
        let band_expected = artifact_band_expected();

        let work = TickWork::plan(textures.len());

        let resources = Resources {
            device,
            context,
            query,
            vertex,
            pixel,
            blend,
            band_staging,
            band_buffer,
            band_expected,
            band: 0,
            probe_countdown: 0,
            probe_interval: probe_interval_from(target),
            health,
            textures,
            views,
            srvs,
            viewport: D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: TEXTURE_WIDTH as f32,
                Height: TEXTURE_HEIGHT as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            },
            color: [0.2, 0.36, 0.62, 1.0],
            tick: 0,
            query_pending: false,
            work,
            issued_draws: 0,
            issued_copies: 0,
            allocation,
        };
        Ok((resources, adapter_luid, device_key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<AdapterRow> {
        vec![
            AdapterRow { luid: Some("10:20".into()), vendor_id: 0x8086, device_id: 0x56a0 },
            AdapterRow { luid: Some("30:40".into()), vendor_id: 0x10de, device_id: 0x2684 },
            AdapterRow { luid: Some("50:60".into()), vendor_id: 0x10de, device_id: 0x2684 },
        ]
    }

    #[test]
    fn the_probe_interval_is_per_run_and_clamped() {
        assert_eq!(super::probe_interval_from(&json!({})), 8, "default stays cheap");
        assert_eq!(super::probe_interval_from(&json!({"probeInterval":2})), 2, "VRAM cadence");
        assert_eq!(super::probe_interval_from(&json!({"probeInterval":2.0})), 2);
        assert_eq!(super::probe_interval_from(&json!({"probeInterval":1})), 1);
        assert_eq!(super::probe_interval_from(&json!({"probeInterval":0})), 1, "clamped up");
        assert_eq!(super::probe_interval_from(&json!({"probeInterval":999})), 64, "clamped down");
        assert_eq!(super::probe_interval_from(&json!({"probeInterval":"2"})), 8, "non-numeric ignored");
        assert_eq!(super::probe_interval_from(&json!({"probeInterval":-3})), 8);
    }

    #[test]
    fn a_finished_thread_is_joined_normally() {
        let handle = thread::spawn(|| thread::sleep(Duration::from_millis(20)));
        assert_eq!(join_with_deadline(handle, Duration::from_secs(2)), JoinOutcome::Finished);
    }

    #[test]
    fn a_wedged_thread_is_detached_at_the_deadline_instead_of_hanging() {
        let handle = thread::spawn(|| thread::sleep(Duration::from_secs(30)));
        let started = Instant::now();
        assert_eq!(join_with_deadline(handle, Duration::from_millis(80)), JoinOutcome::Detached);
        assert!(started.elapsed() < Duration::from_secs(2),
            "the bounded join must return at the deadline, not when the thread ends");
    }

    #[test]
    fn a_panicking_thread_is_reported_as_panicked() {
        let handle = thread::spawn(|| panic!("workload boom"));
        assert_eq!(join_with_deadline(handle, Duration::from_secs(2)), JoinOutcome::Panicked);
    }

    #[test]
    fn luid_parsing_accepts_renderer_decimal_hex_array_and_object_forms() {
        assert_eq!(normalize_luid(&json!("10:20")), Some((10, 20)));
        assert_eq!(normalize_luid(&json!("0x0000000a:0x00000014")), Some((10, 20)));
        assert_eq!(normalize_luid(&json!([20, 10])), Some((10, 20)));
        assert_eq!(normalize_luid(&json!({"low":20,"high":10})), Some((10, 20)));
        assert_eq!(normalize_luid(&json!({"LowPart":20,"HighPart":10})), Some((10, 20)));
        assert_eq!(normalize_luid(&json!("not-a-luid")), None);
        assert_eq!(normalize_luid(&json!([1])), None);
    }

    #[test]
    fn adapter_selection_prefers_luid_then_unique_pci_and_fails_closed() {
        let rows = rows();
        assert_eq!(choose_adapter(&rows, &json!({"luid":"30:40"})).unwrap(), 1);
        assert_eq!(choose_adapter(&rows, &json!({"physicalTarget":{"osLuid":"0x0000000a:0x00000014"}})).unwrap(), 0);
        assert_eq!(choose_adapter(&rows, &json!({"pciVendorId":"0x8086","pciDeviceId":"0x56a0"})).unwrap(), 0);
        assert_eq!(choose_adapter(&rows, &json!({"pciVendorId":0x8086,"pciDeviceId":0x56a0})).unwrap(), 0);
        assert_eq!(choose_adapter(&rows, &json!({"pciVendorId":"0x10de","pciDeviceId":"0x2684"})).unwrap_err(),
            "DXGI could not match the selected GPU");
        assert_eq!(choose_adapter(&rows, &json!({"pciVendorId":"0x1234","pciDeviceId":"0x5678"})).unwrap_err(),
            "DXGI could not match the selected GPU");
        assert_eq!(choose_adapter(&rows, &json!({})).unwrap_err(),
            "the selected GPU has no stable DXGI identity");
    }

    #[test]
    fn duplicate_luid_is_ambiguous_even_when_pci_would_be_unique() {
        let rows = vec![
            AdapterRow { luid: Some("1:2".into()), vendor_id: 0x8086, device_id: 0x56a0 },
            AdapterRow { luid: Some("1:2".into()), vendor_id: 0x8086, device_id: 0x56a0 },
        ];
        assert_eq!(choose_adapter(&rows, &json!({"luid":"1:2","pciVendorId":0x8086,"pciDeviceId":0x56a0})).unwrap_err(),
            "the selected GPU identity is ambiguous");
    }

    #[test]
    fn workload_status_is_clear_when_no_workload_is_active() {
        let workload = D3d11Workload::new();
        assert_eq!(workload.status(), json!({
            "active":false,"tick":0,"workloadSubmits":0,"workloadErrors":0,
            "workloadDraws":0,"workloadCopies":0,
            "tdrCount":0,"artifactErrorCount":0,"artifactChecks":0,
            "workloadError":null,"workloadThreadFinished":false
        }));
        assert!(workload.stop().is_ok());
    }

    #[test]
    fn injected_health_counters_are_published_on_the_workload_status() {
        let health = Arc::new(WorkloadHealth::new());
        assert_eq!(health.record_tdr(), 1);
        assert_eq!(health.record_artifact_mismatch(), 1);
        assert_eq!(health.record_artifact_check(), 1);
        let active = ActiveWorkload {
            stop: Arc::new(AtomicBool::new(false)), handle: None, adapter_luid: "0:1".into(),
            tick: Arc::new(AtomicU64::new(3)), errors: Arc::new(AtomicU64::new(0)),
            draws: Arc::new(AtomicU64::new(6)), copies: Arc::new(AtomicU64::new(2)),
            health: health.clone(), last_error: Arc::new(Mutex::new(None)), allocation: json!({}),
        };
        let status = active_workload_status(&active);
        // The fake seam is the same counter path the GPU submit thread uses, so
        // injecting here proves status/report plumbing without a device.
        assert_eq!(status["tdrCount"], json!(1));
        assert_eq!(status["artifactErrorCount"], json!(1));
        assert_eq!(status["artifactChecks"], json!(1));
        assert_eq!(status["workloadSubmits"], json!(3));
        assert_eq!(health.tdr_count(), 1);
        assert_eq!(health.artifact_error_count(), 1);
    }

    #[test]
    fn the_artifact_pattern_and_readback_compare_are_deterministic() {
        let expected = artifact_expected_pattern();
        let row_bytes = ARTIFACT_SIZE as usize * 4;
        assert_eq!(expected.len(), row_bytes * ARTIFACT_SIZE as usize);
        // Pixel (0,0) is (0,0,0,255): x, y, (7x+13y) mod 256, opaque.
        assert_eq!(&expected[0..4], &[0, 0, 0, 255]);
        assert_eq!(artifact_mismatched_bytes(&expected, ARTIFACT_SIZE, row_bytes as u32, &expected), 0);

        let mut corrupted = expected.clone();
        corrupted[5] ^= 0xff;
        assert_eq!(artifact_mismatched_bytes(&expected, ARTIFACT_SIZE, row_bytes as u32, &corrupted), 1);

        // A padded row pitch is normal for a staging readback; padding must not
        // read as a mismatch.
        let pitch = row_bytes + 12;
        let mut padded = vec![0u8; pitch * ARTIFACT_SIZE as usize];
        for y in 0..ARTIFACT_SIZE as usize {
            padded[y * pitch..y * pitch + row_bytes]
                .copy_from_slice(&expected[y * row_bytes..(y + 1) * row_bytes]);
        }
        assert_eq!(artifact_mismatched_bytes(&expected, ARTIFACT_SIZE, pitch as u32, &padded), 0);

        // A short readback is a failed check, never a clean one.
        assert!(artifact_mismatched_bytes(&expected, ARTIFACT_SIZE, pitch as u32, &padded[..16]) > 0);
    }

    #[test]
    fn device_loss_hresults_are_classified_and_described() {
        for code in [0x887a_0005, 0x887a_0006, 0x887a_0007, 0x887a_0020] {
            assert!(is_device_removed_code(code), "0x{code:08x} is a device-loss code");
        }
        assert!(!is_device_removed_code(0), "S_OK is not a removal");
        assert!(!is_device_removed_code(0x8000_4005), "access denied is not a removal");
        assert_eq!(device_removed_description(0x887a_0005), "device removed");
        assert_eq!(device_removed_description(0x887a_0006), "device hung (TDR)");
    }

    #[test]
    fn every_submission_plans_draw_work_for_the_3d_node_and_copy_work_for_bandwidth() {
        let work = TickWork::plan(283);
        assert_eq!(work.draws, DRAW_PASSES_PER_TICK);
        assert_eq!(work.copies, COPIES_PER_TICK);
        assert!(work.draws > 0, "a copy-only submission leaves the 3-D node idle");
        assert!(work.copies > 0, "the workload still touches the copy path");
        // The draw path, not CopyResource, now carries the memory load: the
        // copies are demonstrably fast-pathed on this driver (see the constants).
        assert!(work.blend_dram_bytes() > work.copy_dram_bytes() * 8,
            "the blended passes must dominate the DRAM traffic");
        assert!(work.clears > 0);
        assert_eq!(TickWork::plan(1).copies, 0, "one texture cannot copy onto itself");
        assert!(MIN_SUBMIT_INTERVAL_MS < 600, "the rate floor is inside one sample");
    }

    #[test]
    fn the_draw_plan_sizes_a_blended_fill_run_for_half_of_peak_bandwidth() {
        let work = TickWork::plan(283);
        let dram = work.blend_dram_bytes();
        assert_eq!(dram, 384 * TEXTURE_BYTES * 3, "the plan arithmetic is the contract");
        // Two independent limits: the memory path and the ALU. The slower one
        // sets the period, so the memory path must be the slower one.
        let dram_ms = dram as f64 / BLEND_DRAM_BYTES_PER_SEC * 1000.0;
        let alu_ms_slowest = work.shader_flops() as f64 / SHADER_FLOPS_PER_SEC_FLOOR * 1000.0;
        let alu_ms_fastest = work.shader_flops() as f64 / SHADER_FLOPS_PER_SEC_CEILING * 1000.0;
        let period_ms = dram_ms.max(alu_ms_slowest);
        let gbps = dram as f64 / (period_ms / 1000.0) / 1e9;
        // 40-50 % of the B580's 456 GB/s: the band a stress test has to reach.
        assert!((182.0..=228.0).contains(&gbps),
            "expected 40-50 % of 456 GB/s, got {gbps:.1} GB/s");
        assert!((gbps / (DRAM_PEAK_BYTES_PER_SEC / 1e9) * 100.0) >= 40.0);
        // The shader must stay under the memory time at both ALU rates, or the
        // run trades the memory load away for ALU work again.
        assert!(alu_ms_fastest < dram_ms && alu_ms_slowest < dram_ms,
            "ALU ({alu_ms_fastest:.0}-{alu_ms_slowest:.0} ms) must fit inside the memory time ({dram_ms:.0} ms)");
        // Enough submissions per run to be statistical, and the floor stays a
        // floor: real work is dozens of times above it.
        assert!(30_000.0 / period_ms >= 100.0, "too few submissions per run");
        assert!(MIN_SUBMIT_INTERVAL_MS as f64 * 4.0 <= period_ms, "the floor must not dominate the period");
    }

    #[test]
    #[cfg(windows)]
    fn the_pixel_shader_iteration_count_comes_from_the_sizing_constant() {
        let source = d3d::pixel_shader_source();
        assert!(source.contains(&format!("i < {SHADER_ITERATIONS};")),
            "the HLSL loop count must come from SHADER_ITERATIONS, not a literal");
        assert!(source.contains("g_input.Load"), "the pass must read a source target");
        assert!(source.contains("float2(3072.0, 3072.0)"), "the Load must use the real target size");
        // Four independent accumulators, or the ALU time is a latency guess.
        for name in ["float3 a", "float3 b", "float3 c", "float3 d"] {
            assert!(source.contains(name), "missing independent chain {name}");
        }
    }

    #[test]
    #[cfg(windows)]
    fn the_artifact_band_rotates_and_probes_every_target() {
        for tick in 0..100u64 {
            let band = artifact_band_start(tick);
            assert_eq!(band % ARTIFACT_BAND_HEIGHT, 0, "band must stay aligned");
            assert!(band + ARTIFACT_BAND_HEIGHT <= TEXTURE_HEIGHT);
        }
        // The rotating probe covers every target over a run.
        let count = 3;
        let mut seen = [false; 3];
        for tick in 1..=9u64 { seen[artifact_probe_target(tick, count)] = true; }
        assert!(seen.iter().all(|seen| *seen), "every stress target must be probed: {seen:?}");
    }

    #[test]
    fn the_band_expectation_matches_the_shader_formula_and_catches_corruption() {
        let expected = artifact_band_expected();
        let width = TEXTURE_WIDTH as usize;
        for x in [0usize, 1, 63, 64, 3071] {
            let i = x * 4;
            assert_eq!(expected[i], (x % 64) as u8);
            assert_eq!(expected[i + 1], 0);
            assert_eq!(expected[i + 2], ((x * 7) % 256) as u8);
            assert_eq!(expected[i + 3], 255);
        }
        let pitch = (width * 4) as u32;
        assert_eq!(band_mismatched_bytes(&expected, TEXTURE_WIDTH, ARTIFACT_BAND_HEIGHT, pitch, &expected, false), 0);
        let mut corrupted = expected.clone();
        corrupted[4 * 10 + 2] ^= 0x01;
        assert_eq!(band_mismatched_bytes(&expected, TEXTURE_WIDTH, ARTIFACT_BAND_HEIGHT, pitch, &corrupted, false), 1);
        // The debug-only injector flips one expected byte and is caught too.
        assert!(band_mismatched_bytes(&expected, TEXTURE_WIDTH, ARTIFACT_BAND_HEIGHT, pitch, &expected, true) >= 1);
    }

    #[test]
    fn the_artifact_probe_shader_matches_the_cpu_pattern_formula() {
        let source = d3d::artifact_shader_source();
        assert!(source.contains("uint2 pixel = uint2(input.position.xy);"),
            "the pixel index must come from SV_Position, not uv");
        assert!(source.contains("pixel.x % 64u"), "x channel must be the pixel x");
        assert!(source.contains("pixel.y % 64u"), "y channel must be the pixel y");
        assert!(source.contains("pixel.x * 7u + pixel.y * 13u"),
            "the blue channel must use the same 7x+13y formula as artifact_expected_pattern");
        // The CPU pattern is the oracle; keep the two literals in one place.
        assert_eq!(ARTIFACT_SIZE, 64);
    }

    #[test]
    #[cfg(windows)]
    fn the_artifact_probe_shader_compiles_offline() {
        // D3DCompile is CPU-side, so this proves the probe HLSL is valid without
        // creating a device or touching the GPU.
        let source = d3d::artifact_shader_source();
        let code = d3d::compile(&source, "main", windows::core::s!("main"), windows::core::s!("ps_5_0"))
            .expect("artifact probe shader must compile");
        assert!(!code.is_empty(), "the probe shader must produce bytecode");
    }

    #[test]
    fn allocation_plan_targets_eighty_percent_of_nominal_vram() {
        let plan = allocation_plan(12_000_000_000);
        assert_eq!(plan.target_bytes, 9_600_000_000);
        assert!((plan.texture_count as u64 * TEXTURE_BYTES - plan.target_bytes) < TEXTURE_BYTES);
        let actual = plan.texture_count as u64 * TEXTURE_BYTES;
        assert!((actual as f64 / 12_000_000_000.0 - 0.8).abs() < 0.01);
    }

    #[test]
    fn allocation_summary_marks_partial_and_zero_allocations_as_failures() {
        let plan = allocation_plan(12_000_000_000);
        let partial = allocation_summary(&plan, 100);
        assert_eq!(partial.allocated_bytes, 100 * TEXTURE_BYTES);
        assert!(!partial.complete);
        assert!(partial.reason.is_some());

        let none = allocation_summary(&plan, 0);
        assert_eq!(none.allocated_bytes, 0);
        assert!(!none.complete);
        assert!(none.reason.is_some());

        let no_capacity = allocation_summary(&allocation_plan(0), 0);
        assert!(!no_capacity.complete);
        assert!(no_capacity.reason.is_some());
    }

    #[test]
    fn allocation_plan_never_exceeds_the_texture_cap() {
        let plan = allocation_plan(u64::MAX);
        assert_eq!(plan.texture_count, MAX_TEXTURE_COUNT);
        assert!(!allocation_summary(&plan, plan.texture_count).complete);
    }
}
