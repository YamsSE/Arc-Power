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
/// # Why the previous plan was not a soak
///
/// A 60 s live run on the B580 read **41.7 % mean utilisation** (76 % of
/// samples under 50 %), a 3.1 GHz core clock, **147 W mean / 162 W max** and
/// only 8 C of VRAM rise. Nothing was throttling, because nothing was loaded:
/// the GPU was being *paced*, not stressed.
///
/// Two defects caused the idle, and neither was the size of a batch.
///
/// 1. **One frame in flight.** `submit()` issued a batch and then polled a
///    single `D3D11_QUERY_EVENT` (with `D3D11_ASYNC_GETDATA_DONOTFLUSH`) until
///    that batch had *fully retired* before it would issue the next one. A
///    fence between submissions is a drain: with nothing else queued the engine
///    emptied while the CPU waited, and every submission paid the wake-up
///    latency again.
/// 2. **Sleep pacing.** The busy path slept `BUSY_RETRY_MS` per poll and the
///    loop slept `MIN_SUBMIT_INTERVAL_MS` after each submission. `Sleep` on
///    Windows rounds to the ~15.6 ms system timer, so a "1 ms" poll woke up to
///    15 ms late with an empty queue in front of it.
///
/// `FRAMES_IN_FLIGHT` event queries fix both: a submission is gated only when
/// the ring is full, and a batch retires as soon as its own query completes.
/// Three in-flight submissions are hundreds of milliseconds of queued work at
/// the period below, which absorbs the timer granularity and the submit
/// thread's own scheduling without ever emptying the 3-D engine. The one
/// blocking readback left is the render-integrity probe: it maps a staging band
/// behind already-queued work on purpose (a periodic/window-end drain) and
/// resets the ring, because it retires every frame.
///
/// # Why the memory load is a streaming sweep
///
/// The blend pass is read-modify-write through the ROPs: three surfaces of DRAM
/// per pass, but only ~8 bytes per rasterised pixel, so fill/ROP rate caps it
/// long before the memory controller saturates - that is the ~46 % band the old
/// plan was tuned to. A pass only saturates DRAM if it moves more bytes per
/// pixel than the rasteriser needs clocks for, so the sweep samples
/// `SWEEP_READS_PER_PIXEL` far-apart source targets per pixel and writes one
/// destination: 36 bytes/pixel, ~3x the crossover where DRAM, not the
/// rasteriser, sets the rate. Every sweep pass also holds a different target
/// and reads sources spread across the allocation, so the memory controller
/// sees the whole resident set instead of a two-texture window.
///
/// Sizing (3072x3072 RGBA = 36 MiB per target):
/// - blend: 96 passes x 108 MiB = 10.1 GiB (10.9 GB) per submission;
/// - sweep: 128 passes x 324 MiB (8 reads + 1 write) = 40.5 GiB (43.5 GB);
/// - ~156 ms per submission at 230 GB/s blended / 400 GB/s streaming, i.e.
///   ~76 % of the B580's 456 GB/s peak instead of ~46 %;
/// - ~385 submissions per 60 s window, each with 3 frames in flight.
///
/// # What the two bandwidth counters mean
///
/// `workloadBandwidthBytesPerSec` accumulates **issued** traffic: every blend
/// and sweep pass counts, including L2 hits and re-reads, so a live run can
/// report a figure above the card's DRAM peak. That is expected, and the status
/// says so with `workloadBandwidthBasis:"issued"`. In a report "bandwidth"
/// reads as measured DRAM throughput, which that number is not.
///
/// `workloadUniqueBytesPerSec` counts each distinct target once per submission
/// (see `TickWork::unique_dram_bytes`). That is the figure comparable to DRAM;
/// if it ever exceeds the published peak, the plan's byte accounting is wrong
/// and `workloadUniqueBytesExceedsPeak` says so instead of shipping a number
/// nobody can trust.
const CLEARS_PER_TICK: usize = 2;
/// Token copies, kept only so the workload still issues copy work. They are
/// demonstrably fast-pathed on this driver (see above), so they are spread
/// across the allocation but deliberately excluded from the bandwidth estimate.
const COPIES_PER_TICK: usize = 64;
/// Blended, sampled passes per submission. A minority of the traffic on
/// purpose: this phase is ROP-bound, and it exists to keep the blend path
/// loaded and to write the rotating probe band.
const BLEND_PASSES_PER_TICK: usize = 96;
/// Streaming sweep passes per submission. Each pass touches nine targets, so
/// 128 passes cover the 512-target cap twice over and every possible
/// allocation is swept once per submission.
const SWEEP_PASSES_PER_TICK: usize = 128;
/// Source targets a sweep pixel reads. Eight far-apart 36 MiB reads plus one
/// write is 36 B/pixel: the DRAM path, not the rasteriser, sets the rate.
const SWEEP_READS_PER_PIXEL: usize = 8;
/// Submissions the submit thread keeps in flight. Two would already hide one
/// wake-up; three give ~450 ms of queued work at the planned period, so a
/// scheduling hiccup or a 15.6 ms timer tick cannot empty the engine.
///
/// The same depth bounds the stop tail, which is why it is three and not more:
/// `stop()` sets the flag, the loop leaves within one retry sleep, and the
/// window-end probe waits behind at most three queued submissions (~0.5 s)
/// before the thread joins inside `WORKLOAD_STOP_DEADLINE`. A deeper ring buys
/// scheduling margin and pays for it there.
const FRAMES_IN_FLIGHT: usize = 3;
/// Row band the sweep permutes its reads on: `SWEEP_BAND_HEIGHT` rows are read
/// as one contiguous run from a band offset by the per-submission rotation, so
/// consecutive runs land megabytes apart across DRAM rows and banks instead of
/// walking one linear window.
const SWEEP_BAND_HEIGHT: u32 = 128;
const SWEEP_BAND_SHIFT: u32 = 7;
const SWEEP_BANDS: u32 = TEXTURE_HEIGHT / SWEEP_BAND_HEIGHT;
/// Per-submission rotation of the sweep's band and column window. Both strides
/// are coprime with their modulus (24 bands, 3072 columns), so a run visits
/// every band and every column offset instead of repeating a short cycle.
const SWEEP_BAND_STRIDE: u64 = 5;
const SWEEP_COLUMN_STRIDE: u64 = 257;
/// Band permutation inside one pass: destination band `b` reads band
/// `b * 5 % 24`, so consecutive 128-row runs land 7.5 MiB apart across the
/// surface. Each run is still a contiguous 1536 KiB read (the DRAM-friendly
/// shape); only the sequence strides, which is what walks rows and banks. The
/// multiplier is coprime with `SWEEP_BANDS`, so the map is a bijection and a
/// pass still reads every source texel exactly once.
const SWEEP_BAND_PERMUTATION: u32 = 5;
/// Loop count of the blend pixel shader. The shader source is generated from it
/// so the plan and the HLSL cannot drift apart. Deliberately light: the blend
/// phase is ROP-bound, and a heavier shader would trade the memory load away.
const SHADER_ITERATIONS: usize = 8;
/// Four independent `float3` chains, one multiply-add each per iteration:
/// 4 x 3 x 2 FLOP.
const SHADER_FLOPS_PER_ITERATION: u64 = 24;
/// DRAM a single blend pass touches, in whole render targets: the sampled
/// source, the blend destination read, and the write.
const PASS_DRAM_MULTIPLIER: u64 = 3;
/// DRAM a single sweep pass touches, in whole render targets: one read per
/// sampled source target plus the destination write. The write is not blended,
/// so the destination is not read back.
const SWEEP_DRAM_MULTIPLIER: u64 = SWEEP_READS_PER_PIXEL as u64 + 1;
const PIXELS_PER_PASS: u64 = TEXTURE_WIDTH as u64 * TEXTURE_HEIGHT as u64;
/// Theoretical DRAM peak of the reference B580, published next to the
/// bandwidth counters so a reader can tell an issued-traffic figure (which may
/// legitimately exceed it) from the unique-bytes figure (which must not).
pub const WORKLOAD_DRAM_PEAK_BYTES_PER_SEC: u64 = 456_000_000_000;
/// Per-phase planning rates for the bandwidth estimate. The blend is ROP-bound
/// and was measured in the ~209 GB/s band; the sweep moves 36 B/pixel, so DRAM
/// sets its rate and 400 GB/s (88 % of peak) is the defensible planning number.
/// Test-only basis, not a hardware guarantee.
#[cfg(test)]
const BLEND_DRAM_BYTES_PER_SEC: f64 = 230.0e9;
#[cfg(test)]
const SWEEP_DRAM_BYTES_PER_SEC: f64 = 400.0e9;
#[cfg(test)]
const DRAM_PEAK_BYTES_PER_SEC: f64 = 456.0e9;
/// Measured practical ALU throughput of the blend shader (~64 % of peak) and
/// the theoretical peak. Test-only: they bracket the shader's contribution.
#[cfg(test)]
const SHADER_FLOPS_PER_SEC_FLOOR: f64 = 8.7e12;
#[cfg(test)]
const SHADER_FLOPS_PER_SEC_CEILING: f64 = 13.7e12;
/// Longest the submit thread sleeps while the ring is full. This is real
/// backpressure (every query slot is occupied), not pacing: the sleep is only
/// reached when the GPU already has `FRAMES_IN_FLIGHT` submissions queued.
const BUSY_RETRY_MS: u64 = 1;
/// Windows rounds `Sleep` to the system timer (~15.6 ms). The ring has to hold
/// more queued GPU work than this, or a late wake-up would still starve the
/// engine; the plan test pins that margin.
#[cfg(test)]
const WINDOWS_TIMER_TICK_MS: f64 = 15.625;
/// Render-integrity probe. A 64x64 RGBA target is 16 KiB: drawing it, copying it
/// to a staging texture and mapping it back costs a fraction of one 3072x3072
/// submission while still being large enough that corrupted output changes
/// hundreds of pixels.
const ARTIFACT_SIZE: u32 = 64;
/// Submissions between probe readbacks. A submission carries over a hundred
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

/// The work one submission issues: a streaming sweep for the DRAM load,
/// blended sampled passes for the ROP path and the probe band, copies for a
/// token memory touch and clears for the target rotation. Pure, so the
/// bandwidth plan is testable without a GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TickWork {
    pub copies: usize,
    pub blend_draws: usize,
    pub sweep_draws: usize,
    pub clears: usize,
}

impl TickWork {
    pub fn plan(texture_count: usize) -> Self {
        // Two targets are the floor for every phase: a pass cannot sample the
        // target it renders into, and the sweep has to keep its eight sources
        // distinct from the destination as well.
        let sweepable = texture_count > SWEEP_READS_PER_PIXEL;
        Self {
            copies: if texture_count > 1 { COPIES_PER_TICK } else { 0 },
            blend_draws: if texture_count > 1 { BLEND_PASSES_PER_TICK } else { 0 },
            sweep_draws: if sweepable { SWEEP_PASSES_PER_TICK } else { 0 },
            clears: CLEARS_PER_TICK,
        }
    }

    /// Draw calls the submission issues. The submit thread's CPU cost tracks
    /// this, not the byte count: the sweep moves 9 targets per call.
    pub fn draw_calls(&self) -> usize { self.blend_draws + self.sweep_draws }

    /// True for a degenerate allocation that has nothing to submit.
    pub fn is_empty(&self) -> bool { self.draw_calls() == 0 && self.copies == 0 }

    /// Traffic the copies would move at full size: each copy reads one texture
    /// and writes another, so twice the copied volume. Reporting only, and
    /// excluded from both bandwidth counters (the driver fast-paths copies).
    pub fn copy_dram_bytes(&self) -> u64 { self.copies as u64 * TEXTURE_BYTES * 2 }

    /// Traffic the blended, sampled passes issue: a pass reads one target
    /// (`Load`), blends into a second (ROP read + write) and writes it back.
    /// Counted per pass, so this is issued traffic, not unique DRAM bytes.
    pub fn blend_dram_bytes(&self) -> u64 {
        self.blend_draws as u64 * TEXTURE_BYTES * PASS_DRAM_MULTIPLIER
    }

    /// Traffic the sweep issues: every sampled source is read and the
    /// destination written, per pass. The same texel can be counted by several
    /// passes within one submission, so this is issued traffic; see
    /// `unique_dram_bytes` for the deduplicated DRAM-comparable figure.
    pub fn sweep_dram_bytes(&self) -> u64 {
        self.sweep_draws as u64 * TEXTURE_BYTES * SWEEP_DRAM_MULTIPLIER
    }

    /// The **issued** traffic the achieved-bandwidth stat reports: every pass
    /// counts, so this is not DRAM throughput and can exceed the card's peak.
    /// The copies are left out because this driver fast-paths them: counting
    /// their nominal 36 MiB per copy would invent bandwidth the memory
    /// controller never saw.
    pub fn dram_bytes(&self) -> u64 { self.blend_dram_bytes() + self.sweep_dram_bytes() }

    /// Distinct bytes this submission reads from and writes to, deduplicated by
    /// construction: each resident target read at least once counts one 36 MiB
    /// read, each target written at least once counts one 36 MiB write. Repeated
    /// passes over the same location are not counted twice, which is what makes
    /// this figure comparable to DRAM throughput instead of to issued traffic.
    ///
    /// Clears and copies are excluded for the same reason they are excluded from
    /// `dram_bytes`: they are not part of the blend/sweep traffic model.
    pub fn unique_dram_bytes(&self, texture_count: usize, tick: u64) -> u64 {
        // The resident set never exceeds the texture cap (allocation_plan
        // clamps it), so a caller beyond it is a bug, not something to guess at.
        if texture_count == 0 || texture_count > MAX_TEXTURE_COUNT { return 0; }
        let mut reads = vec![false; texture_count];
        let mut writes = vec![false; texture_count];
        for pass in 0..self.blend_draws {
            let index = blend_target_index(pass, tick, texture_count);
            // The blend samples a neighbour and read-modify-writes its own
            // destination: both are reads of distinct locations.
            reads[index] = true;
            reads[(index + 1) % texture_count] = true;
            writes[index] = true;
        }
        for pass in 0..self.sweep_draws {
            let target = sweep_target_index(pass, tick, texture_count, self);
            writes[target] = true;
            for read in 0..SWEEP_READS_PER_PIXEL {
                reads[sweep_source_index(target, read, texture_count)] = true;
            }
        }
        let distinct_reads = reads.iter().filter(|read| **read).count();
        let distinct_writes = writes.iter().filter(|write| **write).count();
        (distinct_reads + distinct_writes) as u64 * TEXTURE_BYTES
    }

    /// Shader FLOPs the blend passes issue. Used to prove the memory path, not
    /// the ALU, sets the submission period.
    pub fn shader_flops(&self) -> u64 {
        self.blend_draws as u64 * PIXELS_PER_PASS * SHADER_ITERATIONS as u64 * SHADER_FLOPS_PER_ITERATION
    }
}

/// The blend target of one pass. The rotation advances one target per pass and
/// one per submission, so a run covers every resident target.
fn blend_target_index(pass: usize, tick: u64, count: usize) -> usize {
    if count == 0 { 0 } else { (tick as usize).wrapping_add(pass) % count }
}

/// The target the probe reads back: the one the blend phase wrote last. It is
/// also the reason the blend phase runs after the sweep and the clears, so the
/// band it wrote is still there when the next submission probes it.
fn last_blend_target(tick: u64, work: &TickWork, count: usize) -> Option<usize> {
    if work.blend_draws == 0 || count == 0 { None }
    else { Some(blend_target_index(work.blend_draws - 1, tick, count)) }
}

/// Distance between the sweep's source targets. `count / (reads + 1)` keeps
/// `(read + 1) * step < count`, so no source can alias the destination, and
/// the eight reads of one pass land across the whole allocation.
fn sweep_source_step(count: usize) -> usize {
    (count / (SWEEP_READS_PER_PIXEL + 1)).max(1)
}

/// The target one sweep pass writes. Consecutive passes walk consecutive
/// targets, so a sweep sweeps: with eight sources per pass, 128 passes touch
/// every target of any allocation up to the 512-target cap.
fn sweep_target_index(pass: usize, tick: u64, count: usize, work: &TickWork) -> usize {
    if count == 0 { return 0; }
    let start = (tick.wrapping_mul(work.sweep_draws as u64)) % count as u64;
    (start as usize).wrapping_add(pass) % count
}

/// The `read`-th source target of a sweep pass, strided across the resident
/// set from the destination.
fn sweep_source_index(target: usize, read: usize, count: usize) -> usize {
    if count == 0 { return 0; }
    target.wrapping_add((read + 1).wrapping_mul(sweep_source_step(count))) % count
}

/// The source of one token copy: the copies walk the allocation instead of
/// copying the same two targets, without costing more copy calls.
fn copy_source_index(pass: usize, tick: u64, count: usize) -> usize {
    if count == 0 { return 0; }
    let step = (count / COPIES_PER_TICK.max(1)).max(1);
    (tick as usize).wrapping_add(pass.wrapping_mul(step)) % count
}

/// The destination of one token copy: the far half of the allocation, so the
/// copy traffic spans the resident set.
fn copy_dest_index(source: usize, count: usize) -> usize {
    if count == 0 { return 0; }
    source.wrapping_add((count / 2).max(1)) % count
}

/// The traffic rate a run has actually sustained: cumulative bytes over the
/// measured interval. Which bytes are passed in decides the basis - issued
/// traffic or unique bytes - so callers publish the basis alongside the rate.
/// A zero (or absurd) interval reports 0 rather than infinity, because a status
/// read must never divide by zero.
pub fn achieved_bandwidth_bytes_per_sec(bytes: u64, elapsed: Duration) -> u64 {
    let seconds = elapsed.as_secs_f64();
    if bytes == 0 || !(seconds > 0.0) { return 0; }
    (bytes as f64 / seconds).round() as u64
}

/// The submission ring: `capacity` event queries, oldest retires first.
///
/// A submission is refused (`Submit::Busy`) only when the ring is full, which
/// is what keeps the engine loaded: while the ring has room the submit thread
/// issues immediately instead of polling a fence, and the GPU always has the
/// other submissions queued. When the ring is full the oldest slot sits at
/// `head` - the slot the next claim reuses - so that is the one query to poll.
#[derive(Debug)]
struct FrameRing {
    capacity: usize,
    head: usize,
    pending: usize,
}

impl FrameRing {
    fn new(capacity: usize) -> Self {
        Self { capacity: capacity.max(1), head: 0, pending: 0 }
    }

    fn depth(&self) -> usize { self.pending }

    fn is_full(&self) -> bool { self.pending >= self.capacity }

    /// The in-flight submission that must retire before another one fits.
    fn oldest(&self) -> usize {
        (self.head + self.capacity - self.pending.min(self.capacity)) % self.capacity
    }

    /// Recycles the oldest slot after its query completed. Only meaningful when
    /// the ring is full; `retire` is what makes room for one claim.
    fn retire(&mut self) {
        self.pending = self.pending.saturating_sub(1);
    }

    /// Claims the next slot for the submission about to be issued.
    fn claim(&mut self) -> usize {
        let slot = self.head;
        self.head = (self.head + 1) % self.capacity;
        self.pending += 1;
        slot
    }

    /// Every in-flight query has completed (a blocking readback drained them).
    fn drain(&mut self) { self.pending = 0; }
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
    /// Submissions currently queued in the event-query ring. Additive
    /// diagnostic: 0 means the submit thread let the engine drain.
    frames: Arc<AtomicU64>,
    /// Cumulative sweep passes issued (additive).
    sweeps: Arc<AtomicU64>,
    /// Cumulative *issued* traffic the GPU retired from the blend and sweep
    /// phases (additive): every pass counts, so this is not a DRAM-throughput
    /// measurement. Issued-but-queued bytes are excluded so the rate is at
    /// least honest about what has retired.
    bytes: Arc<AtomicU64>,
    /// Rate of the issued-traffic counter above, measured by the submit thread
    /// over the run's own elapsed time (additive). Can exceed the DRAM peak.
    bandwidth: Arc<AtomicU64>,
    /// Cumulative unique bytes retired: each distinct target counted once per
    /// submission (additive). This is the DRAM-comparable figure.
    unique: Arc<AtomicU64>,
    /// Rate of the unique-bytes counter above (additive).
    unique_bandwidth: Arc<AtomicU64>,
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
    let mut status = json!({"active":false,"tick":0,"workloadSubmits":0,"workloadErrors":0,
        "workloadDraws":0,"workloadCopies":0,
        "tdrCount":0,"artifactErrorCount":0,"artifactChecks":0,
        "workloadError":null,"workloadThreadFinished":false});
    // Additive diagnostics, appended rather than repurposed: every pre-existing
    // key keeps its meaning. Outside the literal to stay inside the crate's
    // `json!` macro recursion budget.
    status["workloadFramesInFlight"] = json!(0);
    status["workloadMaxFramesInFlight"] = json!(FRAMES_IN_FLIGHT);
    status["workloadSweepPasses"] = json!(0);
    status["workloadDramBytes"] = json!(0);
    status["workloadBandwidthBytesPerSec"] = json!(0);
    emit_bandwidth_basis(&mut status, 0, 0);
    status
}

/// Bandwidth provenance, appended rather than baked into the pre-existing
/// literals. `workloadBandwidthBytesPerSec` accumulates *issued* traffic -
/// every blend and sweep pass counts, including L2 hits and re-reads - so it is
/// not a DRAM-throughput measurement and can exceed the card's peak by design.
/// `workloadUniqueBytesPerSec` counts each distinct target once per submission
/// (see `TickWork::unique_dram_bytes`) and is the DRAM-comparable figure.
///
/// The flag is the guard rail: a unique figure above the published peak means
/// the plan's byte accounting is wrong, so the number travels with a warning
/// instead of being read as a measurement.
fn emit_bandwidth_basis(status: &mut Value, unique_bytes: u64, unique_bytes_per_sec: u64) {
    status["workloadBandwidthBasis"] = json!("issued");
    status["workloadUniqueBytes"] = json!(unique_bytes);
    status["workloadUniqueBytesPerSec"] = json!(unique_bytes_per_sec);
    status["workloadUniqueBytesBasis"] = json!("unique");
    status["workloadUniqueBytesExceedsPeak"] =
        json!(unique_bytes_per_sec > WORKLOAD_DRAM_PEAK_BYTES_PER_SEC);
    status["workloadPeakBytesPerSec"] = json!(WORKLOAD_DRAM_PEAK_BYTES_PER_SEC);
}

fn active_workload_status(active: &ActiveWorkload) -> Value {
    let error = active.last_error.lock().ok().and_then(|error| error.clone());
    let mut status = json!({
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
    });
    // Additive submission diagnostics: how deep the query ring is (the thing
    // that replaced the per-submission fence), and the plan traffic of the
    // submissions the GPU actually retired rather than what is still queued.
    // `workloadDramBytes` keeps its name for compatibility, but it counts
    // issued traffic; `workloadUniqueBytes` is the DRAM-comparable figure.
    status["workloadFramesInFlight"] = json!(active.frames.load(Ordering::SeqCst));
    status["workloadMaxFramesInFlight"] = json!(FRAMES_IN_FLIGHT);
    status["workloadSweepPasses"] = json!(active.sweeps.load(Ordering::SeqCst));
    status["workloadDramBytes"] = json!(active.bytes.load(Ordering::SeqCst));
    status["workloadBandwidthBytesPerSec"] = json!(active.bandwidth.load(Ordering::SeqCst));
    emit_bandwidth_basis(
        &mut status,
        active.unique.load(Ordering::SeqCst),
        active.unique_bandwidth.load(Ordering::SeqCst),
    );
    status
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
            let frames = Arc::new(AtomicU64::new(0));
            let sweeps = Arc::new(AtomicU64::new(0));
            let bytes = Arc::new(AtomicU64::new(0));
            let bandwidth = Arc::new(AtomicU64::new(0));
            let unique = Arc::new(AtomicU64::new(0));
            let unique_bandwidth = Arc::new(AtomicU64::new(0));
            let last_error = Arc::new(Mutex::new(None));
            let thread_stop = stop.clone();
            let thread_tick = tick.clone();
            let thread_errors = errors.clone();
            let thread_draws = draws.clone();
            let thread_copies = copies.clone();
            let thread_frames = frames.clone();
            let thread_sweeps = sweeps.clone();
            let thread_bytes = bytes.clone();
            let thread_bandwidth = bandwidth.clone();
            let thread_unique = unique.clone();
            let thread_unique_bandwidth = unique_bandwidth.clone();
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
                    let started = std::time::Instant::now();
                    // Set when the loop leaves on an error; the window-end probe
                    // only runs on a clean stop so it cannot double-count.
                    let mut failed = false;
                    while !thread_stop.load(Ordering::Acquire) {
                        // Counts before this submission: with several frames in
                        // flight these are issued totals (retired plus queued),
                        // which is what proves the 3-D path executes rather than
                        // only being enqueued.
                        let (issued_draws, issued_copies) = resources.issued();
                        match resources.submit() {
                            d3d::Submit::Submitted => {
                                // No fence was awaited: the ring had room, so
                                // the engine still holds the other submissions.
                                busy_since = None;
                                thread_tick.fetch_add(1, Ordering::SeqCst);
                                thread_draws.store(issued_draws, Ordering::SeqCst);
                                thread_copies.store(issued_copies, Ordering::SeqCst);
                                thread_frames.store(resources.frames_in_flight() as u64, Ordering::SeqCst);
                                thread_sweeps.store(resources.issued_sweep_draws(), Ordering::SeqCst);
                                let dram_bytes = resources.retired_dram_bytes();
                                thread_bytes.store(dram_bytes, Ordering::SeqCst);
                                thread_bandwidth.store(
                                    achieved_bandwidth_bytes_per_sec(dram_bytes, started.elapsed()),
                                    Ordering::SeqCst);
                                // Same interval, different numerator: the unique
                                // figure is the one comparable to DRAM.
                                let unique_bytes = resources.retired_unique_bytes();
                                thread_unique.store(unique_bytes, Ordering::SeqCst);
                                thread_unique_bandwidth.store(
                                    achieved_bandwidth_bytes_per_sec(unique_bytes, started.elapsed()),
                                    Ordering::SeqCst);
                            }
                            // The ring is full: every query slot is occupied, so
                            // this is delivery backpressure, not pacing. The
                            // queued submissions keep the engine busy while the
                            // thread sleeps the retry and feeds the hang clock.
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
                        if resources.work_is_empty() {
                            // Degenerate allocation (fewer than two targets):
                            // there is nothing to keep the ring advancing, so
                            // idle instead of spinning the submit thread.
                            thread::sleep(Duration::from_millis(BUSY_RETRY_MS));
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
                tick, errors, draws, copies, frames, sweeps, bytes, bandwidth,
                unique, unique_bandwidth,
                health, last_error, allocation: allocation.clone(),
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

    /// The sweep shader: a streaming copy with amplified reads. Every pixel
    /// samples `SWEEP_READS_PER_PIXEL` source targets - the caller binds them
    /// strided across the resident set - and writes one destination, so the pass
    /// moves ~36 bytes/pixel and the memory controller, not the rasteriser, sets
    /// its rate. The read address permutes 128-row bands and rotates the column
    /// start, so one pass walks DRAM rows and banks instead of a linear window.
    ///
    /// Generated from the sizing constants so the plan and the HLSL cannot drift
    /// apart, and kept to `Texture2D.Load` + integer arithmetic so it compiles
    /// and runs the same on Alchemist as on Battlemage.
    pub(super) fn sweep_shader_source() -> String {
        let mut source = String::new();
        for read in 0..SWEEP_READS_PER_PIXEL {
            source.push_str(&format!("Texture2D<float4> g_input{read} : register(t{read});\n"));
        }
        source.push_str(&format!(r#"
cbuffer Sweep : register(b0) {{ uint g_row_band; uint g_column; }};
struct VSOut {{ float4 position : SV_Position; float2 uv : TEXCOORD0; }};
float4 main(VSOut input) : SV_Target {{
  uint2 px = uint2(input.position.xy);
  // Destination band b reads band (b * {perm} + g_row_band) % {bands}, so
  // consecutive {band}-row runs land {stride_bytes} KiB apart in DRAM.
  uint src_band = ((px.y >> {shift}u) * {perm}u + g_row_band) % {bands}u;
  uint src_y = (src_band << {shift}u) | (px.y & {mask}u);
  uint src_x = (px.x + g_column) % {width}u;
  int3 at = int3(int2(src_x, src_y), 0);
"#, bands = SWEEP_BANDS, band = SWEEP_BAND_HEIGHT, shift = SWEEP_BAND_SHIFT,
            mask = SWEEP_BAND_HEIGHT - 1, width = TEXTURE_WIDTH, perm = SWEEP_BAND_PERMUTATION,
            stride_bytes = (SWEEP_BAND_HEIGHT as u64 * TEXTURE_WIDTH as u64 * 4 / 1024)
                * SWEEP_BAND_PERMUTATION as u64));
        let mut tail = String::from("  return (");
        for read in 0..SWEEP_READS_PER_PIXEL {
            source.push_str(&format!("  float4 s{read} = g_input{read}.Load(at);\n"));
            if read > 0 { tail.push_str(" + "); }
            tail.push_str(&format!("s{read}"));
        }
        tail.push_str(&format!(") * {:.6};\n}}\n", 1.0 / SWEEP_READS_PER_PIXEL as f64));
        source.push_str(&tail);
        source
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
        /// The submission ring: `FRAMES_IN_FLIGHT` event queries, oldest first.
        /// A bounded queue instead of a per-submission fence, so the engine
        /// always has work queued behind the one being submitted.
        queries: Vec<ID3D11Query>,
        ring: FrameRing,
        vertex: ID3D11VertexShader,
        pixel: ID3D11PixelShader,
        sweep_pixel: ID3D11PixelShader,
        blend: ID3D11BlendState,
        /// STAGING copy of one 3072 x 64 band of a stressed target.
        band_staging: ID3D11Texture2D,
        /// 16-byte constant buffer carrying the rotating band start.
        band_buffer: ID3D11Buffer,
        /// 16-byte constant buffer carrying the sweep's band/column rotation.
        sweep_buffer: ID3D11Buffer,
        band_expected: Vec<u8>,
        band: u32,
        sweep_band: u32,
        sweep_column: u32,
        /// The target the blend phase wrote last; what the probe reads back.
        last_blended: Option<usize>,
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
        work: TickWork,
        /// Issued-plan traffic of each in-flight submission, indexed like
        /// `queries`, so a retire can move exactly that submission's traffic to
        /// `retired`. Every pass counts, so this is deliberately not DRAM.
        frame_bytes: [u64; FRAMES_IN_FLIGHT],
        /// Unique bytes of each in-flight submission, same indexing.
        frame_unique_bytes: [u64; FRAMES_IN_FLIGHT],
        issued_draws: u64,
        issued_copies: u64,
        issued_sweep_draws: u64,
        issued_dram_bytes: u64,
        issued_unique_bytes: u64,
        /// Issued-plan traffic of submissions the GPU has actually retired. This
        /// is what the legacy bandwidth stat divides by time: issued bytes would
        /// make the first sample read several TB/s while the queue is still
        /// filling.
        retired_dram_bytes: u64,
        /// Unique bytes of submissions the GPU has actually retired. Same
        /// retire accounting, DRAM-comparable numerator.
        retired_unique_bytes: u64,
        pub(super) allocation: AllocationSummary,
    }

    impl Resources {
        /// Cumulative draws and copies the renderer has issued. The caller
        /// publishes both so a run can prove the 3-D path executes rather than
        /// being queued behind copies forever.
        pub fn issued(&self) -> (u64, u64) { (self.issued_draws, self.issued_copies) }

        /// Cumulative sweep passes issued; part of the additive diagnostics.
        pub fn issued_sweep_draws(&self) -> u64 { self.issued_sweep_draws }

        /// Issued-plan bytes of work the GPU has retired. The submit thread
        /// turns this into the legacy bandwidth stat (basis: `issued`), so the
        /// first sample cannot read several TB/s from bytes that are still
        /// queued. It is not a DRAM measurement.
        pub fn retired_dram_bytes(&self) -> u64 { self.retired_dram_bytes }

        /// Distinct bytes of work the GPU has retired, counted once per target
        /// per submission. This is the DRAM-comparable numerator.
        pub fn retired_unique_bytes(&self) -> u64 { self.retired_unique_bytes }

        /// Submissions currently queued in the ring. Zero means the thread let
        /// the engine drain, which is exactly what must not happen mid-run.
        pub fn frames_in_flight(&self) -> usize { self.ring.depth() }

        /// A degenerate (sub-two-target) allocation issues no work at all.
        pub fn work_is_empty(&self) -> bool { self.work.is_empty() }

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

        /// Rotates the sweep's read window. One update per submission is enough:
        /// the eight source targets already change every pass, so the address
        /// pattern only has to move between submissions to walk the whole set.
        fn update_sweep_offsets(&mut self, tick: u64) {
            let band = (tick.wrapping_mul(SWEEP_BAND_STRIDE) % SWEEP_BANDS as u64) as u32;
            let column = (tick.wrapping_mul(SWEEP_COLUMN_STRIDE) % TEXTURE_WIDTH as u64) as u32;
            // The buffers are zero-initialised by D3D11, so the first submission
            // (band 0, column 0) needs no update.
            if band == self.sweep_band && column == self.sweep_column { return; }
            self.sweep_band = band;
            self.sweep_column = column;
            let values = [band, column, 0u32, 0u32];
            unsafe {
                self.context.UpdateSubresource(
                    &self.sweep_buffer, 0, None, values.as_ptr() as *const c_void, 0, 0);
            }
        }

        /// One probe of the most recently blended target/band. Runs when a
        /// window ends, so the final state of the window is checked even if the
        /// periodic probe never landed on that band.
        pub(super) fn probe_now(&mut self) -> ArtifactCheck {
            self.check_band()
        }

        /// Reads back the rotating 64-row band of the target the blend phase
        /// wrote last: that shader writes the band with an exact pattern
        /// (alpha 1), so the copy proves the surface the stress passes render
        /// into, not a private canary texture. The sweep and the copy phases run
        /// before the blend phase in a submission, so they can never leave the
        /// probed band holding copied or cleared data.
        fn check_band(&mut self) -> ArtifactCheck {
            // Submission 0 has not blended a band yet.
            let Some(index) = self.last_blended else { return ArtifactCheck::Clean };
            let count = self.textures.len();
            if count == 0 { return ArtifactCheck::Failed("D3D11 workload has no render targets".into()); }
            if index >= count { return ArtifactCheck::Failed("D3D11 workload probe target is out of range".into()); }
            let band = self.band;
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
            // Before the ring gate: a hung device may never signal a query, so a
            // `Busy` return here could otherwise spin forever without ever
            // observing the removal.
            if let Some(code) = self.device_removed_code() {
                self.health.record_tdr();
                return Submit::DeviceRemoved(code);
            }
            // Backpressure only when the ring is full, i.e. the queue is
            // actually occupied. Polling a fence before a submission is what
            // drained the engine between batches; below the ring depth the
            // other submissions are still queued, so issuing now keeps the GPU
            // loaded.
            if self.ring.is_full() {
                let oldest = self.ring.oldest();
                let mut complete = 0u32;
                let result = unsafe {
                    self.context.GetData(&self.queries[oldest], Some(&mut complete as *mut u32 as *mut c_void),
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
                self.ring.retire();
                self.retired_dram_bytes = self.retired_dram_bytes
                    .saturating_add(self.frame_bytes[oldest]);
                self.retired_unique_bytes = self.retired_unique_bytes
                    .saturating_add(self.frame_unique_bytes[oldest]);
            }
            if self.probe_countdown == 0 {
                self.probe_countdown = self.probe_interval;
                match self.check_band() {
                    // The Map waited for the whole queue, so every in-flight
                    // query has retired: the ring is empty and everything
                    // issued is now completed work.
                    ArtifactCheck::Clean => {
                        self.ring.drain();
                        self.retired_dram_bytes = self.issued_dram_bytes;
                        self.retired_unique_bytes = self.issued_unique_bytes;
                    }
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
            let tick = self.tick as u64;

            // 1. Token copies, strided across the allocation. Issued first so
            // their full-surface writes can never overwrite the probed band.
            for pass in 0..work.copies {
                let source_index = copy_source_index(pass, tick, count);
                let destination_index = copy_dest_index(source_index, count);
                if destination_index == source_index { continue; }
                unsafe {
                    self.context.CopyResource(
                        &self.textures[destination_index], &self.textures[source_index]);
                }
            }
            // 2. Clears before the draws, for the same reason: every target the
            // blend phase touches is re-patterned afterwards.
            for pass in 0..work.clears {
                let view = &self.views[(tick as usize + pass) % count];
                unsafe { self.context.ClearRenderTargetView(view, &self.color); }
            }
            unsafe {
                self.context.VSSetShader(&self.vertex, None);
                self.context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                self.context.RSSetViewports(Some(&[self.viewport]));
            }
            // 3. Streaming sweep: the DRAM load. Each pass reads eight
            // far-apart targets and writes one, so DRAM - not the rasteriser -
            // sets the rate, and the target rotation sweeps the whole resident
            // set inside one submission.
            if work.sweep_draws > 0 {
                self.update_sweep_offsets(tick);
                unsafe {
                    self.context.PSSetShader(&self.sweep_pixel, None);
                    self.context.PSSetConstantBuffers(0, Some(&[Some(self.sweep_buffer.clone())]));
                    // The sweep writes its destination outright: a blend would
                    // add the destination read back and turn the streaming
                    // shape into another ROP-bound pass.
                    self.context.OMSetBlendState(None, None, u32::MAX);
                }
                for pass in 0..work.sweep_draws {
                    let target = sweep_target_index(pass, tick, count, &work);
                    let mut sources: [Option<ID3D11ShaderResourceView>; SWEEP_READS_PER_PIXEL] =
                        Default::default();
                    for read in 0..SWEEP_READS_PER_PIXEL {
                        let index = sweep_source_index(target, read, count);
                        sources[read] = Some(self.srvs[index].clone());
                    }
                    let view = self.views[target].clone();
                    unsafe {
                        self.context.OMSetRenderTargets(Some(&[Some(view)]), None::<&ID3D11DepthStencilView>);
                        self.context.PSSetShaderResources(0, Some(&sources));
                        self.context.Draw(3, 0);
                    }
                }
                // Release the eight sweep slots: a later pass renders into
                // textures this loop sampled, and leaving them bound would make
                // the runtime unbind them on every render-target change.
                let released: [Option<ID3D11ShaderResourceView>; SWEEP_READS_PER_PIXEL] =
                    Default::default();
                unsafe { self.context.PSSetShaderResources(0, Some(&released)); }
            }
            // 4. Blended, sampled passes: the ROP load and the probe band. Last
            // in the submission so the target they write keeps its band until
            // the next submission probes it.
            unsafe {
                self.context.PSSetShader(&self.pixel, None);
                self.context.PSSetConstantBuffers(0, Some(&[Some(self.band_buffer.clone())]));
                // The blend is what makes each pass a read-modify-write of the
                // whole target: a write-only pass would be compressible and the
                // memory load would vanish again, exactly like the copies did.
                self.context.OMSetBlendState(Some(&self.blend), None, u32::MAX);
            }
            // The rotating exact-pattern band the probe reads back next time.
            let band = artifact_band_start(tick);
            if band != self.band {
                self.band = band;
                unsafe {
                    self.context.UpdateSubresource(
                        &self.band_buffer, 0, None,
                        &band as *const u32 as *const c_void, 0, 0,
                    );
                }
            }
            for pass in 0..work.blend_draws {
                let index = blend_target_index(pass, tick, count);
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
            self.last_blended = last_blend_target(tick, &work, count);
            // End marks this submission. Claim the ring slot first so the query
            // that gets marked is this submission's own, and so a full ring can
            // never overwrite a query that is still in flight. Flush pushes the
            // batch to the GPU now: the ring depth, not a per-submission poll,
            // is what keeps the engine occupied.
            let slot = self.ring.claim();
            let unique_bytes = work.unique_dram_bytes(count, tick);
            self.frame_bytes[slot] = work.dram_bytes();
            self.frame_unique_bytes[slot] = unique_bytes;
            unsafe {
                self.context.End(&self.queries[slot]);
                self.context.Flush();
            }
            self.tick += 1;
            self.issued_draws += work.draw_calls() as u64;
            self.issued_copies += work.copies as u64;
            self.issued_sweep_draws += work.sweep_draws as u64;
            self.issued_dram_bytes = self.issued_dram_bytes.saturating_add(work.dram_bytes());
            self.issued_unique_bytes = self.issued_unique_bytes.saturating_add(unique_bytes);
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

        // One event query per in-flight submission. This ring is the
        // backpressure: a submission only waits when every slot is occupied,
        // instead of waiting for its own batch to retire.
        let query_desc = D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 };
        let mut queries = Vec::with_capacity(FRAMES_IN_FLIGHT);
        for _ in 0..FRAMES_IN_FLIGHT {
            let mut query = None;
            unsafe { device.CreateQuery(&query_desc, Some(&mut query)) }
                .map_err(|error| format!("D3D11 event query creation failed (0x{:08x})", error.code().0 as u32))?;
            queries.push(query.ok_or("D3D11 event query creation returned no query")?);
        }

        let vertex_code = compile(VERTEX_SHADER, "main", windows::core::s!("main"), windows::core::s!("vs_5_0"))?;
        let pixel_source = pixel_shader_source();
        let pixel_code = compile(&pixel_source, "main", windows::core::s!("main"), windows::core::s!("ps_5_0"))?;
        let sweep_source = sweep_shader_source();
        let sweep_code = compile(&sweep_source, "main", windows::core::s!("main"), windows::core::s!("ps_5_0"))?;
        let mut vertex = None;
        let mut pixel = None;
        let mut sweep_pixel = None;
        unsafe {
            device.CreateVertexShader(&vertex_code, None::<&ID3D11ClassLinkage>, Some(&mut vertex))
                .map_err(|error| format!("D3D11 stability shader creation failed (0x{:08x})", error.code().0 as u32))?;
            device.CreatePixelShader(&pixel_code, None::<&ID3D11ClassLinkage>, Some(&mut pixel))
                .map_err(|error| format!("D3D11 stability shader creation failed (0x{:08x})", error.code().0 as u32))?;
            device.CreatePixelShader(&sweep_code, None::<&ID3D11ClassLinkage>, Some(&mut sweep_pixel))
                .map_err(|error| format!("D3D11 sweep shader creation failed (0x{:08x})", error.code().0 as u32))?;
        }
        let vertex = vertex.ok_or("D3D11 vertex shader creation returned no shader")?;
        let pixel = pixel.ok_or("D3D11 pixel shader creation returned no shader")?;
        let sweep_pixel = sweep_pixel.ok_or("D3D11 sweep shader creation returned no shader")?;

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
        // Every phase needs a target to sample that is not the one it renders
        // into, and the probe needs a band that was actually blended. One
        // target cannot provide either, so refuse the run instead of starting a
        // workload whose probe would never produce evidence.
        if textures.len() < 2 {
            return Err(BuildError {
                reason: "the selected adapter has too little VRAM for the stability workload: two 3072x3072 render targets are required".into(),
                allocation: Some(allocation_summary(&plan, textures.len())),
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
        let mut sweep_buffer = None;
        unsafe { device.CreateBuffer(&buffer_description, None, Some(&mut sweep_buffer)) }
            .map_err(|error| format!("D3D11 sweep constant buffer creation failed (0x{:08x})", error.code().0 as u32))?;
        let sweep_buffer = sweep_buffer.ok_or("D3D11 sweep constant buffer creation returned no buffer")?;
        let band_expected = artifact_band_expected();

        let work = TickWork::plan(textures.len());

        let resources = Resources {
            device,
            context,
            queries,
            ring: FrameRing::new(FRAMES_IN_FLIGHT),
            vertex,
            pixel,
            sweep_pixel,
            blend,
            band_staging,
            band_buffer,
            sweep_buffer,
            band_expected,
            band: 0,
            // D3D11 zero-initialises a new buffer, so these match its contents.
            sweep_band: 0,
            sweep_column: 0,
            last_blended: None,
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
            work,
            frame_bytes: [0; FRAMES_IN_FLIGHT],
            frame_unique_bytes: [0; FRAMES_IN_FLIGHT],
            issued_draws: 0,
            issued_copies: 0,
            issued_sweep_draws: 0,
            issued_dram_bytes: 0,
            issued_unique_bytes: 0,
            retired_dram_bytes: 0,
            retired_unique_bytes: 0,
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
            "workloadError":null,"workloadThreadFinished":false,
            // Additive submission diagnostics: an idle ring, no swept passes and
            // no measured bandwidth, with the configured ring depth published so
            // a report can tell "shallow queue" from "full queue".
            "workloadFramesInFlight":0,"workloadMaxFramesInFlight":FRAMES_IN_FLIGHT,
            "workloadSweepPasses":0,"workloadDramBytes":0,
            "workloadBandwidthBytesPerSec":0,
            // The legacy counter keeps its name and behaviour; the basis and the
            // DRAM-comparable unique figure travel next to it.
            "workloadBandwidthBasis":"issued",
            "workloadUniqueBytes":0,"workloadUniqueBytesPerSec":0,
            "workloadUniqueBytesBasis":"unique",
            "workloadUniqueBytesExceedsPeak":false,
            "workloadPeakBytesPerSec":WORKLOAD_DRAM_PEAK_BYTES_PER_SEC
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
            frames: Arc::new(AtomicU64::new(2)), sweeps: Arc::new(AtomicU64::new(256)),
            bytes: Arc::new(AtomicU64::new(108_000_000_000)),
            bandwidth: Arc::new(AtomicU64::new(349_000_000_000)),
            unique: Arc::new(AtomicU64::new(54_000_000_000)),
            unique_bandwidth: Arc::new(AtomicU64::new(262_000_000_000)),
            health: health.clone(), last_error: Arc::new(Mutex::new(None)), allocation: json!({}),
        };
        let status = active_workload_status(&active);
        // The fake seam is the same counter path the GPU submit thread uses, so
        // injecting here proves status/report plumbing without a device.
        assert_eq!(status["tdrCount"], json!(1));
        assert_eq!(status["artifactErrorCount"], json!(1));
        assert_eq!(status["artifactChecks"], json!(1));
        assert_eq!(status["workloadSubmits"], json!(3));
        // The submission diagnostics are additive: they report what the ring and
        // the memory path did, next to the pre-existing counters.
        assert_eq!(status["workloadFramesInFlight"], json!(2));
        assert_eq!(status["workloadMaxFramesInFlight"], json!(FRAMES_IN_FLIGHT));
        assert_eq!(status["workloadSweepPasses"], json!(256));
        assert_eq!(status["workloadDramBytes"], json!(108_000_000_000u64));
        assert_eq!(status["workloadBandwidthBytesPerSec"], json!(349_000_000_000u64));
        // The issued counter stays exactly as it was; only the provenance and a
        // DRAM-comparable figure were added.
        assert_eq!(status["workloadBandwidthBasis"], json!("issued"));
        assert_eq!(status["workloadUniqueBytes"], json!(54_000_000_000u64));
        assert_eq!(status["workloadUniqueBytesPerSec"], json!(262_000_000_000u64));
        assert_eq!(status["workloadUniqueBytesBasis"], json!("unique"));
        assert_eq!(status["workloadUniqueBytesExceedsPeak"], json!(false));
        assert_eq!(status["workloadPeakBytesPerSec"], json!(WORKLOAD_DRAM_PEAK_BYTES_PER_SEC));
        assert_eq!(status["workloadDraws"], json!(6), "the existing counters keep their meaning");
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
        assert_eq!(work.blend_draws, BLEND_PASSES_PER_TICK);
        assert_eq!(work.sweep_draws, SWEEP_PASSES_PER_TICK);
        assert_eq!(work.copies, COPIES_PER_TICK);
        assert!(work.blend_draws > 0, "a copy-only submission leaves the 3-D node idle");
        assert!(work.sweep_draws > 0, "the sweep is the memory load");
        assert!(work.copies > 0, "the workload still touches the copy path");
        assert!(work.clears > 0);
        assert_eq!(work.draw_calls(), BLEND_PASSES_PER_TICK + SWEEP_PASSES_PER_TICK);
        // The streaming sweep, not the ROP-bound blend and not CopyResource,
        // carries the DRAM traffic: the copies are demonstrably fast-pathed on
        // this driver (see the constants).
        assert!(work.sweep_dram_bytes() > work.blend_dram_bytes() * 3,
            "the streaming sweep must dominate the DRAM traffic");
        assert!(work.sweep_dram_bytes() > work.copy_dram_bytes() * 8);
        assert!(work.dram_bytes() > work.sweep_dram_bytes(), "the blend adds to the sweep");
        // Degenerate allocations plan nothing that would sample its own target.
        let single = TickWork::plan(1);
        assert_eq!(single.copies, 0, "one texture cannot copy onto itself");
        assert_eq!(single.blend_draws, 0, "a pass cannot sample its own target");
        assert_eq!(single.draw_calls(), 0);
        assert!(single.is_empty(), "a one-target allocation has no work to submit");
        assert_eq!(TickWork::plan(SWEEP_READS_PER_PIXEL).sweep_draws, 0,
            "a sweep needs its eight sources distinct from the destination");
        assert_eq!(TickWork::plan(SWEEP_READS_PER_PIXEL + 1).sweep_draws, SWEEP_PASSES_PER_TICK);
    }

    /// Replaces `the_draw_plan_sizes_a_blended_fill_run_for_half_of_peak_bandwidth`,
    /// which pinned 40-50 % of the B580's 456 GB/s as the target. The live run
    /// then measured 41.7 % mean utilisation at exactly that band: the assertion
    /// described the defect, not a budget. The mix is now ~80 % streaming sweep,
    /// so the same arithmetic has to land far above half of peak.
    #[test]
    fn the_tick_plan_targets_practical_peak_bandwidth_instead_of_the_old_half_peak_band() {
        let work = TickWork::plan(283);
        assert_eq!(work.blend_dram_bytes(), 96 * TEXTURE_BYTES * 3, "the plan arithmetic is the contract");
        assert_eq!(work.sweep_dram_bytes(), 128 * TEXTURE_BYTES * 9);

        let blend_ms = work.blend_dram_bytes() as f64 / BLEND_DRAM_BYTES_PER_SEC * 1000.0;
        let sweep_ms = work.sweep_dram_bytes() as f64 / SWEEP_DRAM_BYTES_PER_SEC * 1000.0;
        // The phases run in sequence inside one submission, so the period is
        // their sum and the aggregate rate is the mix of both.
        let period_ms = blend_ms + sweep_ms;
        let gbps = work.dram_bytes() as f64 / (period_ms / 1000.0) / 1e9;
        let peak = DRAM_PEAK_BYTES_PER_SEC / 1e9;
        assert!((0.70 * peak..=0.92 * peak).contains(&gbps),
            "expected 70-92 % of {peak:.0} GB/s, got {gbps:.1} GB/s");
        assert!(work.sweep_dram_bytes() * 100 / work.dram_bytes() >= 75,
            "the streaming sweep must carry the bandwidth, not the ROP-bound blend");

        // The ring, not the period, is what keeps the engine loaded: three
        // submissions have to outlast a Windows timer tick by a wide margin.
        assert!(period_ms >= 100.0, "a submission has to be long enough to bridge a wake-up");
        assert!((FRAMES_IN_FLIGHT as f64) * period_ms >= 10.0 * WINDOWS_TIMER_TICK_MS,
            "the in-flight queue must hold far more than one timer tick of work");
        assert!(60_000.0 / period_ms >= 200.0, "too few submissions for a 60 s soak");

        // The blend stays ALU-light at both measured rates, so the memory path
        // still sets its period.
        let alu_ms_slowest = work.shader_flops() as f64 / SHADER_FLOPS_PER_SEC_FLOOR * 1000.0;
        let alu_ms_fastest = work.shader_flops() as f64 / SHADER_FLOPS_PER_SEC_CEILING * 1000.0;
        assert!(alu_ms_fastest < alu_ms_slowest);
        assert!(alu_ms_slowest < blend_ms,
            "ALU ({alu_ms_slowest:.0} ms) must fit inside the blend memory time ({blend_ms:.0} ms)");
    }

    #[test]
    fn unique_bytes_count_each_target_once_while_issued_bytes_count_every_pass() {
        // A 9-target allocation is the analytic fixture: both phases rotate
        // through every target, so after dedup each of the nine targets is read
        // once and written once per submission.
        let small = TickWork::plan(SWEEP_READS_PER_PIXEL + 1);
        let issued = small.dram_bytes();
        let unique = small.unique_dram_bytes(SWEEP_READS_PER_PIXEL + 1, 0);
        assert_eq!(unique, 18 * TEXTURE_BYTES, "9 targets read + 9 targets written");
        // Issued traffic counts per pass: blend 96 x 3 + sweep 128 x 9 targets.
        assert_eq!(issued, (BLEND_PASSES_PER_TICK as u64 * 3
            + SWEEP_PASSES_PER_TICK as u64 * 9) * TEXTURE_BYTES);
        assert_eq!(issued / unique, 80,
            "the issued counter is eighty times the unique figure on this plan");

        // A full allocation: the sweep reads every resident target exactly once,
        // so unique stays bounded by the resident set and well below issued
        // traffic. This is the arithmetic the live report needs to be able to
        // compare against DRAM peak.
        let full = TickWork::plan(MAX_TEXTURE_COUNT);
        let issued_full = full.dram_bytes();
        let unique_full = full.unique_dram_bytes(MAX_TEXTURE_COUNT, 0);
        // At tick 0 the sweep reads all 512 targets and writes targets 0..127;
        // the blend's 96 targets and their neighbours fall inside that set.
        assert_eq!(unique_full,
            (MAX_TEXTURE_COUNT as u64 + SWEEP_PASSES_PER_TICK as u64) * TEXTURE_BYTES);
        assert!(unique_full < issued_full);
        assert!(issued_full / unique_full >= 2, "issued traffic exceeds unique by at least 2x");
        // Clears and copies are excluded from both figures, as before.
        assert_eq!(full.unique_dram_bytes(0, 0), 0);
    }

    #[test]
    fn the_issued_rate_can_exceed_dram_peak_while_the_unique_rate_cannot() {
        // The live run behind this fix reported 590,193,801,465 B/s of issued
        // traffic, above the B580's ~456 GB/s DRAM peak. Re-reading the same
        // allocation at this plan's unique:issued ratio puts the DRAM-comparable
        // figure where it belongs.
        let work = TickWork::plan(MAX_TEXTURE_COUNT);
        let issued_plan = work.dram_bytes();
        let unique_plan = work.unique_dram_bytes(MAX_TEXTURE_COUNT, 0);
        let observed_issued: u64 = 590_193_801_465;
        let unique_equivalent =
            (observed_issued as u128 * unique_plan as u128 / issued_plan as u128) as u64;
        assert!(observed_issued > WORKLOAD_DRAM_PEAK_BYTES_PER_SEC,
            "the issued figure is above peak, which is why it needs a basis");
        assert!(unique_equivalent < WORKLOAD_DRAM_PEAK_BYTES_PER_SEC,
            "unique {unique_equivalent} B/s must be DRAM-plausible");
    }

    #[test]
    fn the_bandwidth_basis_is_explicit_and_a_unique_rate_above_peak_is_flagged() {
        let status = empty_workload_status();
        assert_eq!(status["workloadBandwidthBasis"], json!("issued"));
        assert_eq!(status["workloadUniqueBytesBasis"], json!("unique"));
        assert_eq!(status["workloadPeakBytesPerSec"], json!(WORKLOAD_DRAM_PEAK_BYTES_PER_SEC));
        assert_eq!(status["workloadUniqueBytesExceedsPeak"], json!(false));
        // Compatibility: the pre-existing field keeps its name and value.
        assert_eq!(status["workloadBandwidthBytesPerSec"], json!(0));

        let mut plausible = json!({});
        emit_bandwidth_basis(&mut plausible, 10, WORKLOAD_DRAM_PEAK_BYTES_PER_SEC - 1);
        assert_eq!(plausible["workloadUniqueBytesExceedsPeak"], json!(false));
        // A unique figure above peak means the plan's byte accounting is wrong:
        // the number is flagged, not silently shipped as a measurement.
        let mut impossible = json!({});
        emit_bandwidth_basis(&mut impossible, 10, WORKLOAD_DRAM_PEAK_BYTES_PER_SEC + 1);
        assert_eq!(impossible["workloadUniqueBytesExceedsPeak"], json!(true));
    }

    #[test]
    fn the_sweep_phase_touches_every_resident_target_in_one_tick() {
        // Every allocation the 80 % plan can produce, up to the 512-target cap.
        for count in [SWEEP_READS_PER_PIXEL + 1, 16, 89, 283, 376, MAX_TEXTURE_COUNT] {
            let work = TickWork::plan(count);
            assert_eq!(work.sweep_draws, SWEEP_PASSES_PER_TICK);
            let mut touched = vec![false; count];
            for pass in 0..work.sweep_draws {
                let target = sweep_target_index(pass, 11, count, &work);
                touched[target] = true;
                let mut sources: Vec<usize> = Vec::with_capacity(SWEEP_READS_PER_PIXEL);
                for read in 0..SWEEP_READS_PER_PIXEL {
                    let source = sweep_source_index(target, read, count);
                    assert_ne!(source, target, "a sweep may not sample its own destination");
                    assert!(!sources.contains(&source), "one pass, eight distinct sources");
                    sources.push(source);
                    touched[source] = true;
                }
            }
            assert!(touched.iter().all(|touched| *touched),
                "count={count} left a resident target untouched by the sweep");
        }
        // The pass count is sized for the allocation cap, not for the B580.
        assert!(SWEEP_PASSES_PER_TICK * (SWEEP_READS_PER_PIXEL + 1) >= MAX_TEXTURE_COUNT);
    }

    #[test]
    fn the_token_copies_span_the_allocation_without_copying_onto_themselves() {
        for count in [2usize, 3, 89, 283, MAX_TEXTURE_COUNT] {
            let work = TickWork::plan(count);
            let mut sources = Vec::new();
            for pass in 0..work.copies {
                let source = copy_source_index(pass, 5, count);
                let destination = copy_dest_index(source, count);
                assert_ne!(source, destination, "count={count} pass={pass}");
                sources.push(source);
            }
            // The copies spread across the allocation instead of repeating one
            // pair: as many distinct sources as the tick has copies, capped by
            // the resident set.
            let mut distinct: Vec<usize> = Vec::new();
            for source in &sources {
                if !distinct.contains(source) { distinct.push(*source); }
            }
            assert!(distinct.len() > 1, "count={count} repeated one copy pair");
            assert_eq!(distinct.len(), sources.len().min(count));
        }
    }

    #[test]
    fn frames_in_flight_never_exceed_the_ring_and_only_gate_when_full() {
        let mut ring = FrameRing::new(FRAMES_IN_FLIGHT);
        assert_eq!(ring.depth(), 0);
        assert!(!ring.is_full(), "an empty ring never gates a submission");
        for expected in 1..=FRAMES_IN_FLIGHT {
            let slot = ring.claim();
            assert_eq!(slot, expected - 1, "the ring hands out slots in submission order");
            assert_eq!(ring.depth(), expected);
            assert_eq!(ring.is_full(), expected == FRAMES_IN_FLIGHT);
            assert_eq!(ring.oldest(), 0, "the first submission stays the oldest");
        }
        // Full: the oldest sits at the slot the next claim would reuse, which is
        // the query the submit thread polls.
        ring.retire();
        assert_eq!(ring.depth(), FRAMES_IN_FLIGHT - 1);
        assert!(!ring.is_full(), "one retire frees exactly one submission");
        assert_eq!(ring.oldest(), 1, "the next-oldest submission is now the gate");
        assert_eq!(ring.claim(), 0, "the freed slot is reused");
        assert!(ring.is_full());
        assert_eq!(ring.oldest(), 1);
        // A blocking probe retires everything, so the ring restarts empty.
        ring.drain();
        assert_eq!(ring.depth(), 0);
        assert!(!ring.is_full());
    }

    #[test]
    fn the_achieved_bandwidth_stat_is_bounded_and_matches_the_plan() {
        assert_eq!(achieved_bandwidth_bytes_per_sec(0, Duration::from_secs(1)), 0);
        assert_eq!(achieved_bandwidth_bytes_per_sec(4_000_000_000, Duration::ZERO), 0,
            "a zero interval reports 0, never infinity");
        assert_eq!(achieved_bandwidth_bytes_per_sec(4_000_000_000, Duration::from_secs(1)), 4_000_000_000);
        assert_eq!(achieved_bandwidth_bytes_per_sec(1_000, Duration::from_secs(2)), 500);
        assert!(achieved_bandwidth_bytes_per_sec(2_000, Duration::from_secs(1))
            < achieved_bandwidth_bytes_per_sec(4_000, Duration::from_secs(1)));

        // One submission at the planned period has to land between half of peak
        // and peak, or the stat the owner reads is not measuring a soak.
        let work = TickWork::plan(283);
        let rate = achieved_bandwidth_bytes_per_sec(work.dram_bytes(), Duration::from_millis(156));
        assert!(rate > DRAM_PEAK_BYTES_PER_SEC as u64 / 2, "achieved {rate} B/s is below half of peak");
        assert!(rate < DRAM_PEAK_BYTES_PER_SEC as u64, "achieved {rate} B/s exceeds peak");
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
    fn the_artifact_band_rotates_and_the_probe_follows_the_last_blended_target() {
        for tick in 0..100u64 {
            let band = artifact_band_start(tick);
            assert_eq!(band % ARTIFACT_BAND_HEIGHT, 0, "band must stay aligned");
            assert!(band + ARTIFACT_BAND_HEIGHT <= TEXTURE_HEIGHT);
        }
        // The probe reads the target the blend phase wrote last, and the
        // rotation visits every resident target over a run.
        let count = 283;
        let work = TickWork::plan(count);
        let mut probed = vec![false; count];
        for tick in 0..count as u64 {
            let last = last_blend_target(tick, &work, count).expect("the blend phase draws");
            assert_eq!(last, blend_target_index(work.blend_draws - 1, tick, count));
            // The rotation clears targets at the START of a submission and the
            // blend phase re-patterns every target it touches afterwards, so the
            // probed target can never be one the clears wiped.
            for pass in 0..work.clears {
                assert_ne!(last, (tick as usize + pass) % count,
                    "the probe must not read a target the rotation cleared");
            }
            probed[last] = true;
        }
        assert!(probed.iter().all(|probed| *probed), "every stress target must be probed");
        assert_eq!(last_blend_target(0, &TickWork { blend_draws: 0, ..work }, count), None,
            "a submission with no blend passes has no band to probe");
    }

    #[test]
    fn the_sweep_band_geometry_tiles_the_target_and_its_strides_are_coprime() {
        assert_eq!(1u32 << SWEEP_BAND_SHIFT, SWEEP_BAND_HEIGHT);
        assert_eq!(SWEEP_BAND_HEIGHT * SWEEP_BANDS, TEXTURE_HEIGHT);
        // Both rotation strides are coprime with their modulus, so a run visits
        // every band and every column window instead of a short cycle.
        fn gcd(mut a: u64, mut b: u64) -> u64 {
            while b != 0 { let next = a % b; a = b; b = next; }
            a
        }
        assert_eq!(gcd(SWEEP_BAND_STRIDE, SWEEP_BANDS as u64), 1);
        assert_eq!(gcd(SWEEP_COLUMN_STRIDE, TEXTURE_WIDTH as u64), 1);
        // The in-pass band permutation is a bijection, so a sweep pass still
        // reads every texel of each source exactly once while the 128-row runs
        // stride across the surface instead of walking it linearly.
        assert_eq!(gcd(SWEEP_BAND_PERMUTATION as u64, SWEEP_BANDS as u64), 1);
        for offset in 0..SWEEP_BANDS {
            let mut bands: Vec<u32> = (0..SWEEP_BANDS)
                .map(|band| (band * SWEEP_BAND_PERMUTATION + offset) % SWEEP_BANDS)
                .collect();
            bands.sort_unstable();
            assert_eq!(bands, (0..SWEEP_BANDS).collect::<Vec<u32>>(),
                "offset {offset} must still visit every band");
        }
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
    #[cfg(windows)]
    fn the_sweep_shader_samples_eight_targets_at_a_strided_address_and_compiles_offline() {
        let source = d3d::sweep_shader_source();
        for read in 0..SWEEP_READS_PER_PIXEL {
            assert!(source.contains(&format!("g_input{read} : register(t{read})")),
                "the sweep must declare source target {read}");
            assert!(source.contains(&format!("float4 s{read} = g_input{read}.Load(at);")),
                "the sweep must read source target {read}");
        }
        assert!(source.contains(&format!("% {SWEEP_BANDS}u")), "rows are read in permuted bands");
        assert!(source.contains(&format!(
            "((px.y >> {SWEEP_BAND_SHIFT}u) * {SWEEP_BAND_PERMUTATION}u + g_row_band) % {SWEEP_BANDS}u")),
            "the band read address must stride, not walk the surface linearly");
        assert!(source.contains(&format!(">> {SWEEP_BAND_SHIFT}u")),
            "the band index is a shift, not a divide");
        assert!(source.contains("g_column"), "the column window rotates per submission");
        assert!(!source.contains(".Sample("),
            "Load keeps the pass a plain streaming copy with no filtering work");
        // Buffer b0 carries exactly the two integers the CPU writes.
        assert!(source.contains("uint g_row_band; uint g_column;"));
        // D3DCompile is CPU-side: this proves the sweep HLSL is valid without a
        // device, and it is the only path that exercises the strided address
        // math the plan relies on.
        let code = d3d::compile(&source, "main", windows::core::s!("main"), windows::core::s!("ps_5_0"))
            .expect("sweep shader must compile");
        assert!(!code.is_empty(), "the sweep shader must produce bytecode");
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
