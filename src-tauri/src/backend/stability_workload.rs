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
///
/// The tail it must cover is the window-end probe: the readback's copies land
/// behind the submissions already queued, so a ring of `FRAMES_IN_FLIGHT`
/// submissions at the planned period (~0.94 s for six) plus the probe's own
/// copy has to fit. Three seconds keeps that bounded while leaving the drain
/// (1.2 s) and the join ~1.8 s of margin.
const WORKLOAD_STOP_DEADLINE: Duration = Duration::from_secs(3);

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
/// thread's own scheduling without ever emptying the 3-D engine.
///
/// # Why the readback is asynchronous too
///
/// The render-integrity probe used to be the one blocking readback left: it
/// copied its bands, then mapped the staging texture, and that `Map` waited for
/// the whole queue to drain. With `probeInterval: 1` (a VRAM step asks for a
/// check on every submission) plus the wall-clock re-trigger, that turned the
/// soak into a stall loop: `workloadProbeWaitMs` 2 008-2 106 ms per check,
/// 8.8 checks/s becoming ~1, ~4 % duty, ~52 W and a card that had nothing to
/// stress - while the run still classified as "passed".
///
/// The probe now does what the submission ring already does: it ORDERS its
/// copies and a dedicated `End()` query, then polls that query with
/// `D3D11_ASYNC_GETDATA_DONOTFLUSH` on later submissions and maps a staging
/// texture only after the query signals. `PROBE_READBACK_SLOTS` double-buffered
/// slots (per-slot band and oracle staging) are the cap on outstanding
/// readbacks, so a slow queue skips a probe instead of queueing more; the
/// detection semantics are unchanged, because the bands were already read
/// `PROBE_LAG_SUBMISSIONS` submissions late.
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
/// # Why the integrity probe reads lagged verification bands
///
/// A probe is only evidence if it exercises the path the corruption happens on.
/// The first version read the band the blend had written *last submission*, at
/// the start of the next one, with no work in between: the band was served from
/// L2, the blend shader returned the exact pattern *before* its `Load`/ALU
/// chain, and the probe therefore proved the cache and a single store, not the
/// memory path. A misclocked memory write can corrupt a compositor surface or
/// miscompute without ever touching that window.
///
/// `PROBE_VERIFICATION_TARGETS` targets are now excluded from the sweep, the
/// copies, the clears and the blend rotation, a band-height pass writes the band
/// onto the rotating verification target, and the readback happens
/// `PROBE_LAG_SUBMISSIONS` submissions later — after at least one full sweep
/// (~40 GiB) of DRAM traffic, which evicts the band from L2 by four orders of
/// magnitude. `PROBE_BANDS_PER_CHECK` of those bands are copied into one
/// staging slot (3 MiB per check) and read back together, and the expectation
/// is unchanged because the pattern is band-relative.
///
/// The lagged band still only proves *memory* integrity: its bytes are a
/// position-derived pattern, and the blended passes only write to destinations
/// that are never read. That is why every check also draws the exact-ALU oracle
/// (256x64 `R8G8B8A8_UINT`, pure `uint` chain, per-check seed), reads it back
/// through its own 64 KiB UINT staging texture and compares it byte-exactly: an
/// undervolt/compute miscompute now flips a byte instead of passing silently.
/// See the oracle constants below and `issue_readback`.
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
/// Submissions the submit thread keeps in flight.
///
/// Three was chosen for scheduling margin and turned out to be the load cap:
/// a live supervised window delivered ~112 GB/s of unique traffic - a quarter
/// of the plan - because the submit thread could not keep more than three
/// submissions queued across a wake-up, so the engine drained between them.
/// The validation gate then certified a card at ~25 % of its plan.
///
/// Six is the smallest depth that doubles the queued work (~6 x 156 ms at the
/// planned period). The ring, not the plan, is what keeps the 3-D engine busy,
/// so the depth is now the load lever rather than only a hiccup absorber.
///
/// The same depth bounds the stop tail: `stop()` sets the flag, the loop leaves
/// within one retry sleep, and the window-end probe waits behind at most six
/// queued submissions (~0.94 s at the planned period) before the thread joins
/// inside `WORKLOAD_STOP_DEADLINE` (3 s). `PROBE_STOP_DRAIN_MS` is sized to that
/// queue, and the plan test pins the arithmetic.
const FRAMES_IN_FLIGHT: usize = 6;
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
/// Autonomous ALU-compute pass: same pass count as the blend phase, but a
/// bounded heavy iteration count in a dedicated full-screen shader. The
/// iteration count is a compile-time sizing constant (generated into the
/// HLSL), never a runtime input, so a segment cannot request unbounded work.
pub const ALU_PASSES_PER_TICK: usize = BLEND_PASSES_PER_TICK;
pub const ALU_SHADER_ITERATIONS: usize = 32;
/// Four independent float3 chains, one multiply-add each per iteration.
pub const ALU_FLOPS_PER_ITERATION: u64 = 24;
/// One sampled source read plus one destination write per ALU pass.
pub const ALU_DRAM_MULTIPLIER: u64 = 2;
/// Planning ALU rate for the ALU segment's submission period: the measured
/// practical floor of the blend shader chain (see the test brackets below).
pub const ALU_PLAN_FLOPS_PER_SEC: f64 = 8.7e12;
/// Shortest segment an autonomous schedule will plan. A window too short to
/// give every kept segment this dwell drops trailing segments instead of
/// planning a segment too brief to measure.
pub const MIN_SEGMENT_DWELL_MS: u64 = 2000;
/// Deterministic schedule seed when the target does not supply one.
pub const AUTONOMOUS_DEFAULT_SEED: u64 = 1;
/// Burst-gaming idle gaps: seeded, at least 50 ms (quantized up to a 16 ms
/// grid), and far below PROBE_MAX_GAP_MS so a gap never looks like a probe.
pub const BURST_MIN_GAP_MS: u64 = 50;
pub const BURST_MAX_GAP_MS: u64 = 250;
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
/// Not a hardware guarantee: this is the plan the load gate measures a window
/// against, and the same numbers the plan tests use.
pub const BLEND_PLAN_BYTES_PER_SEC: f64 = 230.0e9;
pub const SWEEP_PLAN_BYTES_PER_SEC: f64 = 400.0e9;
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
/// How long a full submit ring may go without retiring work before the device
/// is treated as hung rather than backpressured. A healthy queue retires a
/// submission well inside this window; a wedged one never does, and the run
/// must abort instead of waiting out its whole duration. Five seconds keeps a
/// healthy-but-slow soak (0.7-0.9 s per submission on a loaded machine) inside
/// the window while still failing a genuinely wedged queue inside the run.
pub const HANG_DEADLINE_MS: u64 = 5000;

/// The hang predicate, separated from the D3D loop so the deadline is provable
/// without a GPU. `ms_since_retire` is the age of the current full-ring spell.
pub(crate) fn hang_deadline_exceeded(ms_since_retire: f64) -> bool {
    ms_since_retire.is_finite() && ms_since_retire >= HANG_DEADLINE_MS as f64
}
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

/// How long an issued probe readback may stay outstanding before the workload
/// treats it as wedged. The probe no longer drains the queue: the copies are
/// ordered on the stream, a dedicated query signals when they land, and only
/// then is a staging texture mapped (see `issue_readback`/`poll_readbacks`).
/// The budget is therefore the AGE of that in-flight readback, not the duration
/// of a `Map` call, and it keeps its value and its meaning as a stall deadline:
/// past it the submit thread stops issuing work, the run controller sees a
/// frozen progress counter and the run aborts as `workload-stalled`.
pub const PROBE_BUDGET_MS: u64 = 5000;

/// Readback slots the probe keeps in flight. Two is the whole point of the
/// non-blocking readback: one slot can be waiting on the GPU while the previous
/// one is mapped and compared on the CPU, so a probe costs the submit thread a
/// copy plus a `GetData` poll instead of a queue drain. The slot count is also
/// the cap on outstanding readbacks: a due probe with every slot still
/// unsignalled is skipped, never queued a third time, so a slow queue can never
/// turn the probe into a submission-rate map loop. The staging cost is
/// `PROBE_READBACK_SLOTS` x (3 MiB bands + 64 KiB ALU) = 6.1 MiB, which is
/// noise next to the tens of gigabytes the stress passes stream.
pub const PROBE_READBACK_SLOTS: usize = 2;

/// How long the window-end probe waits for a readback the GPU has already been
/// given. The stop path must not wait on the card: a healthy queue lands the
/// final readback inside one submission (~150 ms), and `WORKLOAD_STOP_DEADLINE`
/// is 3 s, so this bound leaves the join well over a second of room.
///
/// It is sized to the RING, not to one submission: the readback's copies are
/// ordered behind every queued submission, which is `FRAMES_IN_FLIGHT` x the
/// planned period (~0.94 s for six). A bound below that abandoned the
/// window-end check on exactly the loaded windows this gate exists to accept.
/// A readback still in flight when it expires is abandoned - never mapped,
/// never counted - and the window ends with the evidence it actually gathered.
const PROBE_STOP_DRAIN_MS: u64 = 1_200;

/// Wall-clock bound between probe readbacks. The submission countdown above
/// keys on submission volume, so a window whose submissions are slow can end
/// with no check at all; this bound is an additional trigger that keeps a
/// check inside every gap, at any submission rate.
pub const PROBE_MAX_GAP_MS: u64 = 1500;

/// Abort reason for a validation window that never stressed the card (see
/// `validation_load_gate`). The VALUE is the renderer's existing reason
/// vocabulary (`STABILITY_ABORT_REASON_COPY` already has `not-stressing`), so
/// the UI can name the cause without a contract change; the NAME says what it
/// means: the workload did not stress the GPU, so the window validates nothing.
pub const WORKLOAD_NOT_STRESSING: &str = "not-stressing";

/// The per-run probe cadence: submissions between render-integrity checks.
/// A VRAM step asks for 1 (every submission); a long validation keeps the
/// default 8. The probe itself is a rotating 64-row band of a verification
/// target, never a full 3072-row readback: a full 36 MiB map/compare every
/// submission would perturb the memory-bound load it is meant to measure.
///
/// # Why the probe reads a *lagged* band from a *verification* target
///
/// The original probe read the band the blend phase had written last, at the
/// start of the next submission, with no work in between. That band had just
/// been written by a submission whose sweep and blend had already streamed
/// 40 GiB, and it was then re-read microseconds later - so it was almost
/// certainly still resident in L2, and the probe exercised the cache, not DRAM.
/// The blend shader also `return`ed the exact pattern *before* the `Load` and
/// the ALU chain, so the probe never touched the compute path either.
///
/// The fix is structural, not a bigger band:
/// - `PROBE_VERIFICATION_TARGETS` targets are reserved out of every traffic
///   phase (sweep destination/sources, copies, clears and the blend rotation),
///   so nothing rewrites their bytes between the band write and the readback;
/// - the band is written by a dedicated band-height pass and read back
///   `PROBE_LAG_SUBMISSIONS` submissions later, so at least one full ~40 GiB
///   sweep of DRAM traffic intervenes and evicts it from L2;
/// - `PROBE_BANDS_PER_CHECK` such bands (one per verification target) are
///   copied into ONE readback slot and compared together, so a check costs
///   K x 768 KiB = 3 MiB instead of 768 KiB and still issues one query.
///
/// Expected bytes are unchanged: the pattern is band-relative (x, band row,
/// 7x+13row), so the same `band_expected` buffer is the oracle for every band.
pub const PROBE_MODE: &str = "lagged-dram";
/// Verification targets reserved out of the traffic phases (K). Four keeps the
/// readback at 3 MiB per check and gives every check four distinct lagged bands.
pub const PROBE_VERIFICATION_TARGETS: usize = 4;
/// Submissions between a band write and the probe that reads it. Two is the
/// floor: one full submission (~40 GiB of sweep traffic) intervenes, which is
/// thousands of times the L2 capacity.
pub const PROBE_LAG_SUBMISSIONS: u64 = 2;
/// Lagged bands one check reads back, one per verification target.
pub const PROBE_BANDS_PER_CHECK: usize = 4;

/// # The exact-ALU compute oracle
///
/// The lagged band proves *memory* integrity: a byte the stress passes wrote is
/// read back from DRAM and compared. It cannot prove the shader *computed* the
/// byte, because the band branch returns a position-derived integer pattern and
/// the blended passes only write to destinations that are never read.
///
/// This oracle closes that gap. A 256x64 `R8G8B8A8_UINT` target (64 KiB) is drawn
/// on every probe readback by a pixel shader that runs a pure integer chain over
/// `SV_Position.xy` and a per-check seed. Integer ALU wraps mod 2^32 and is exact
/// at every optimisation level (reassociation and distribution preserve the
/// result), so there is no fast-math or transcendental tolerance to choose: the
/// CPU recomputes the same 32 bits per pixel and the comparison is byte-exact.
/// One wrong byte is one artifact error, on the existing abort path.
///
/// The oracle is copied into its OWN `R8G8B8A8_UINT` staging texture and read
/// by a second, 64 KiB `Map` next to the lagged-band map. UINT -> UNORM is not
/// a legal D3D11 copy, so the oracle can never share the band staging texture;
/// the two maps keep their existing sizes (3 MiB of bands, 64 KiB of ALU).
const ALU_ORACLE_WIDTH: u32 = 256;
const ALU_ORACLE_HEIGHT: u32 = 64;

/// `probeCoverage.computeOracle` values. `exact-alu` means the readback
/// included the integer oracle and found it byte-exact; `not-measured` means
/// the workload built no oracle, so a pass is memory evidence only and must
/// never be read as ALU evidence.
pub const COMPUTE_ORACLE_MODE: &str = "exact-alu";
pub const COMPUTE_ORACLE_NOT_MEASURED: &str = "not-measured";

/// Multipliers and shift amounts of the oracle's integer hash. The HLSL is
/// generated from these literals, so the shader and the CPU expectation cannot
/// drift apart - not only in the multipliers but in every constant of the chain.
const ALU_MUL_X: u32 = 0x9E37_79B1;
const ALU_MUL_Y: u32 = 0x85EB_CA6B;
const ALU_MUL_C: u32 = 0x7FEB_352D;
const ALU_MUL_D: u32 = 0x846C_A68B;
const ALU_MUL_E: u32 = 0x9E37_79B9;
/// Per-pixel addend terms: `a = x + ALU_Y_TERM*y + seed`,
/// `b = x*y + ALU_SEED_TERM*seed + ALU_BIAS`,
/// `c = (x+1)*ALU_MUL_E + (y+1)*ALU_Y_STRIDE`.
const ALU_Y_TERM: u32 = 7;
const ALU_SEED_TERM: u32 = 13;
const ALU_BIAS: u32 = 101;
const ALU_Y_STRIDE: u32 = 40_503;
/// Shifts of the hash and the final mix. Named so the HLSL template and the CPU
/// function are generated from the same numbers.
const ALU_SHIFT_HI: u32 = 16;
const ALU_SHIFT_MID: u32 = 15;
const ALU_SHIFT_B: u32 = 7;
const ALU_SHIFT_C: u32 = 13;
fn probe_interval_from(target: &Value) -> u64 {
    let raw = target.get("probeInterval");
    raw.and_then(Value::as_u64)
        .or_else(|| raw.and_then(Value::as_f64)
            .filter(|value| value.is_finite() && *value >= 1.0)
            .map(|value| value.round() as u64))
        .unwrap_or(ARTIFACT_CHECK_INTERVAL)
        .clamp(1, 64)
}

/// Whether the next submission should probe. `countdown` is the existing
/// submission-countdown trigger (preserved exactly); `ms_since_last_check` is
/// `None` until a readback has been recorded, so a fresh workload probes until
/// its first check lands instead of waiting out a whole interval. Pure, so the
/// wall-clock bound is provable on a synthetic clock without a GPU.
fn probe_due(countdown: u64, ms_since_last_check: Option<u64>) -> bool {
    countdown == 0 || ms_since_last_check.is_none_or(|elapsed| elapsed >= PROBE_MAX_GAP_MS)
}

/// Whether the oldest outstanding probe readback has outstayed its budget.
/// Pure, so the deadline is provable on a synthetic clock without a GPU. A
/// readback that never signals is not a mismatch (unread bytes prove nothing
/// about the GPU's output) and not a pass: it is a stall, and the run must
/// abort as `workload-stalled` exactly like a frozen submitter.
pub(crate) fn probe_overdue(age_ms: u64) -> bool { age_ms >= PROBE_BUDGET_MS }

/// How long a window-end readback may be drained on the stop path.
pub(crate) fn probe_stop_drain() -> Duration { Duration::from_millis(PROBE_STOP_DRAIN_MS) }

/// # The host load gate (why a "passed" window can still prove nothing)
///
/// The renderer already refuses to promote a supervised window that recorded
/// neither enough checks nor enough throughput (`TUNING_SOAK_MIN_ARTIFACT_CHECKS`
/// / `TUNING_SOAK_MIN_CHECKS_PER_SEC` / `AUTO_OC_STRESS_MIN_UNIQUE_BYTES_PER_SEC`),
/// but it is not sufficient: the host is what records the last-known-good tuple
/// and completes the manual-apply lease, so a hole here is a hole in the tuning
/// journal even when every UI surface is correct. A renderer that is older than
/// the rule, a run finished through another caller, or a report read offline all
/// skip that gate.
///
/// A window that never stressed the card cannot validate a tuning. The floors
/// are all measured over the run's own elapsed time:
/// - `checksPerSec`: require at least 150 checks or 4 checks per second,
///   matching the renderer and allowing long, heavily queued windows;
/// - `workloadUniqueBytesPerSec`: the unique (DRAM-comparable) rate must reach
///   `VALIDATION_MIN_UNIQUE_PLAN_RATIO` of the rate the workload was PLANNED
///   for, never a fixed absolute number. A 50 GB/s absolute floor was passed by
///   a queue that delivered ~112 GB/s - a quarter of the plan - so the gate
///   certified a card nobody had loaded;
/// - `workloadFramesInFlight`: fewer than two queued submissions is the ring
///   having drained, which is exactly the "paced, not stressed" defect;
/// - `meanPowerW`: the board's own mean power over the window, as a fraction of
///   the applied sustained limit (`thresholdLimits.powerW`). The padded
///   window drew ~52 W against a ~217 W limit.
///   Only judged when a watts limit was actually applied - a percent-shaped
///   limit has no watts to compare against, and the utilization floor carries
///   the evidence there;
/// - `gpuUtilPct`: the mean measured utilization, so a window that draws power
///   in bursts but idles between them still fails.
///
/// The predicate is fail-closed: a missing or non-finite measurement fails its
/// floor instead of passing it, because absent evidence is not evidence of load.
/// Returns the name of the floor that failed, so the abort detail names *why*
/// the window was not stressing.
pub fn validation_load_gate(window: &ValidationLoad) -> Option<&'static str> {
    if !(window.artifact_checks >= VALIDATION_MIN_ARTIFACT_CHECKS || window.checks_per_sec >= VALIDATION_MIN_CHECKS_PER_SEC) { return Some("checksPerSec"); }
    let ratio = if window.plan_bytes_per_sec.is_finite() && window.plan_bytes_per_sec > 0.0 {
        window.unique_bytes_per_sec / window.plan_bytes_per_sec
    } else {
        f64::NAN
    };
    if !(ratio >= VALIDATION_MIN_UNIQUE_PLAN_RATIO) { return Some("workloadUniqueBytesPerSec"); }
    if !(window.frames_in_flight >= VALIDATION_MIN_FRAMES_IN_FLIGHT) {
        return Some("workloadFramesInFlight");
    }
    if let Some(limit) = window.power_limit_w.filter(|limit| limit.is_finite() && *limit > 0.0) {
        let fraction = window.mean_power_w
            .filter(|power| power.is_finite())
            .map_or(f64::NAN, |power| power / limit);
        let intensity = if window.plan_intensity_fraction.is_nan() { 1.0 } else { window.plan_intensity_fraction.clamp(0.25, 1.0) };
        if !(fraction >= VALIDATION_MIN_POWER_FRACTION * intensity) { return Some("meanPowerW"); }
    }
    if !(window.mean_util_pct.is_some_and(|util| util.is_finite()
        && util >= VALIDATION_MIN_UTIL_PCT)) {
        return Some("gpuUtilPct");
    }
    None
}

/// The measured window one validation-load verdict is made from.
#[derive(Clone, Copy, Debug)]
pub struct ValidationLoad {
    pub plan_intensity_fraction: f64,
    pub artifact_checks: u64,
    /// Completed probe readbacks per second over the run's own elapsed time.
    pub checks_per_sec: f64,
    /// Unique (DRAM-comparable) bytes per second the window retired.
    pub unique_bytes_per_sec: f64,
    /// The unique-bytes rate the workload plan sized this window for. The floor
    /// is a RATIO of this, never a fixed absolute number.
    pub plan_bytes_per_sec: f64,
    /// Submissions queued when the window ended.
    pub frames_in_flight: f64,
    /// Mean measured board power, against the APPLIED sustained limit.
    pub mean_power_w: Option<f64>,
    pub power_limit_w: Option<f64>,
    /// Mean measured utilization for the window.
    pub mean_util_pct: Option<f64>,
}

/// A window may meet either the absolute check floor or the rate floor.
pub const VALIDATION_MIN_ARTIFACT_CHECKS: u64 = 150;
pub const VALIDATION_MIN_CHECKS_PER_SEC: f64 = 4.0;
/// Fraction of the PLANNED unique-bytes rate a validation window must reach.
///
/// The plan is ~380-430 GB/s of issued traffic (88-92 % of the published
/// 456 GB/s peak); the unique counter is the DRAM-comparable subset of it, so
/// the plan's own unique rate is the reference, not the peak and not an
/// absolute number another allocation could also pass. 60 % of the plan is a
/// real load with room for a hotter or slightly throttled sample, and it
/// rejects a ring that delivers a fraction of what it planned.
pub const VALIDATION_MIN_UNIQUE_PLAN_RATIO: f64 = 0.60;
/// Submissions that must be queued for the load to be a load.
pub const VALIDATION_MIN_FRAMES_IN_FLIGHT: f64 = 2.0;
/// Fraction of the applied sustained power limit a validation window must draw.
///
/// This DRAM-peak-bound workload never approaches the power limit on this card
/// class. 0.35 still rejects an idle ring; the historical padded 52 W / ~25%
/// of plan window is already rejected by the unchanged unique/plan 0.60 and
/// utilization 60% floors; the frames-in-flight 2 floor also guards a drained
/// ring (the historical fixture itself had 3 frames in flight).
pub const VALIDATION_MIN_POWER_FRACTION: f64 = 0.35;
/// Mean utilization a validation window must measure.
pub const VALIDATION_MIN_UTIL_PCT: f64 = 60.0;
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
    /// Full-screen ALU-compute passes (autonomous alu-compute only; zero for
    /// every pre-autonomous profile, so their accounting is unchanged).
    pub alu_draws: usize,
    pub clears: usize,
    /// Band-height pass that writes the lagged probe band onto the rotating
    /// verification target. The only work that touches the verification set.
    pub verify_draws: usize,
}


#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkloadProfile { Soak, CurveSweep, Autonomous }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SweepLevel { H, M, L }
impl SweepLevel {
    pub fn index(self) -> usize { match self { Self::H => 0, Self::M => 1, Self::L => 2 } }
    pub fn as_str(self) -> &'static str { match self { Self::H => "h", Self::M => "m", Self::L => "l" } }
}

#[derive(Clone, Debug)]
pub struct CurveSweepSchedule {
    front_ticks: u64,
    ticks: [u64; 4],
    periods_ms: [f64; 4],
}
impl CurveSweepSchedule {
    pub fn for_window(duration_sec: u64, texture_count: usize) -> Self {
        let levels = [SweepLevel::H, SweepLevel::M, SweepLevel::L, SweepLevel::M];
        let targets = [1000.0, 500.0, 225.0, 500.0];
        let periods_ms = levels.map(|level| TickWork::for_level(level, texture_count).planned_submission_period().as_secs_f64() * 1000.0);
        let mut ticks = [1; 4];
        for i in 0..4 {
            if periods_ms[i] > 0.0 { ticks[i] = (targets[i] / periods_ms[i]).round().max(1.0) as u64; }
        }
        let cycle: f64 = (0..4).map(|i| ticks[i] as f64 * periods_ms[i]).sum();
        let wanted = if duration_sec < 40 { 3000.0_f64 } else { 20000.0_f64 };
        let available = (duration_sec as f64 * 1000.0 - 1000.0 - cycle).max(0.0);
        let front_ticks = if periods_ms[0] > 0.0 { (wanted.min(available) / periods_ms[0]).floor() as u64 } else { 0 };
        Self { front_ticks, ticks, periods_ms }
    }
    pub fn level_for(&self, tick: u64) -> SweepLevel {
        if tick < self.front_ticks { return SweepLevel::H; }
        let mut pos = (tick - self.front_ticks) % self.ticks.iter().sum::<u64>();
        for (i, level) in [SweepLevel::H, SweepLevel::M, SweepLevel::L, SweepLevel::M].iter().enumerate() {
            if pos < self.ticks[i] { return *level; }
            pos -= self.ticks[i];
        }
        SweepLevel::H
    }
    pub fn phase_ms(&self) -> [f64; 4] { std::array::from_fn(|i| self.ticks[i] as f64 * self.periods_ms[i]) }
    pub fn cycle_ms(&self) -> f64 { self.phase_ms().iter().sum() }
    pub fn level_ticks(&self) -> [u64; 4] { self.ticks }
    fn weighted(&self, duration_sec: u64, values: [f64; 3]) -> f64 {
        let total = duration_sec as f64 * 1000.0;
        if total <= 0.0 { return 0.0; }
        let front = (self.front_ticks as f64 * self.periods_ms[0]).min(total);
        let mut sum = front * values[0];
        let mut remaining = total - front;
        let phases = self.phase_ms();
        let cycle = self.cycle_ms();
        if cycle <= 0.0 { return values[0]; }
        let per_cycle = phases[0]*values[0] + (phases[1]+phases[3])*values[1] + phases[2]*values[2];
        let cycles = (remaining / cycle).floor();
        sum += cycles * per_cycle;
        remaining -= cycles * cycle;
        for (i, level) in [0, 1, 2, 1].iter().enumerate() {
            let time = remaining.min(phases[i]);
            sum += time * values[*level];
            remaining -= time;
        }
        sum / total
    }
    pub fn intensity(&self, duration_sec: u64) -> f64 { self.weighted(duration_sec, [1.0, 0.5, 0.125]) }
    pub fn plan_unique_bytes_per_sec(&self, duration_sec: u64, count: usize) -> f64 {
        let values = [SweepLevel::H, SweepLevel::M, SweepLevel::L].map(|level| TickWork::for_level(level, count).plan_unique_bytes_per_sec(count));
        self.weighted(duration_sec, values)
    }
}

#[derive(Default, Debug)]
pub struct CurveCoverage { samples: [u64; 3], min_clock: Option<f64>, max_clock: Option<f64> }
const CURVE_COVERAGE_MIN_SAMPLES: u64 = 8;
#[derive(Debug, PartialEq, Eq)]
pub struct CurveCoverageVerdict { pub covered: bool, pub reason: &'static str }
impl CurveCoverage {
    pub fn observe(&mut self, level: SweepLevel, clock_mhz: f64) {
        if !clock_mhz.is_finite() || clock_mhz <= 0.0 { return; }
        self.samples[level.index()] = self.samples[level.index()].saturating_add(1);
        self.min_clock = Some(self.min_clock.map_or(clock_mhz, |x| x.min(clock_mhz)));
        self.max_clock = Some(self.max_clock.map_or(clock_mhz, |x| x.max(clock_mhz)));
    }
    pub fn verdict_for(&self, applicable: bool) -> CurveCoverageVerdict {
        // Match the renderer's window gate: native promotion precedes its verdict and must not be weaker.
        let reason = if !applicable { "not-swept" }
            else if self.min_clock.is_none() { "no-samples" }
            else if self.samples.iter().copied().fold(0_u64, u64::saturating_add) < CURVE_COVERAGE_MIN_SAMPLES { "too-few-samples" }
            else if self.samples.iter().filter(|v| **v > 0).count() < 3 { "levels-too-few" }
            else if self.max_clock.unwrap() - self.min_clock.unwrap() < 500.0 { "spread-too-small" }
            else { "covered" };
        CurveCoverageVerdict { covered: reason == "covered", reason }
    }
    pub fn to_json(&self, applicable: bool, cycle_ms: f64, intensity: f64) -> Value {
        let verdict = self.verdict_for(applicable);
        let sample_count: u64 = self.samples.iter().copied().sum();
        let spread = if sample_count >= 2 {
            self.min_clock.zip(self.max_clock).map(|(min, max)| max - min)
        } else { None };
        let cycle = (applicable && cycle_ms.is_finite() && cycle_ms > 0.0).then_some(cycle_ms);
        let intensity = if intensity.is_finite() { intensity } else { 1.0 };
        json!({
            "profile": if applicable { "curve-sweep" } else { "soak" },
            "applicable": applicable, "covered": verdict.covered,
            "reason": if verdict.covered { None } else { Some(verdict.reason) },
            "clockLevels": self.samples.iter().filter(|v| **v > 0).count(),
            "clockSpreadMhz": spread,
            "samples": {"h": self.samples[0], "m": self.samples[1], "l": self.samples[2]},
            "cycleMs": cycle, "intensity": intensity
        })
    }
}

/// One primitive mode of the native autonomous workload. The string form is
/// the frozen status vocabulary; the weight is its share of a full schedule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AutonomousMode {
    RampSteps,
    DramSweep,
    AluCompute,
    BurstGaming,
    CopyEngine,
    ThermalSoak,
}

impl AutonomousMode {
    pub const ALL: [Self; 6] = [Self::RampSteps, Self::DramSweep, Self::AluCompute,
        Self::BurstGaming, Self::CopyEngine, Self::ThermalSoak];
    /// Auto Tuning subset: ramp-steps -> alu-compute -> dram-sweep, prorated
    /// by their full weights (15/20/20) normalized over the subset.
    pub const AUTO_TUNING_SUBSET: [Self; 3] = [Self::RampSteps, Self::AluCompute, Self::DramSweep];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::RampSteps => "ramp-steps",
            Self::DramSweep => "dram-sweep",
            Self::AluCompute => "alu-compute",
            Self::BurstGaming => "burst-gaming",
            Self::CopyEngine => "copy-engine",
            Self::ThermalSoak => "thermal-soak",
        }
    }

    /// Share of a full autonomous schedule, in percent.
    pub fn weight_pct(self) -> u32 {
        match self {
            Self::RampSteps => 15,
            Self::DramSweep => 20,
            Self::AluCompute => 20,
            Self::BurstGaming => 20,
            Self::CopyEngine => 10,
            Self::ThermalSoak => 15,
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|mode| mode.as_str() == name)
    }
}

/// Ramp-steps intensity staircase in permille, symmetric up then down. The
/// divisors it generalizes are the curve-sweep 1/2/8 levels (100/50/12.5%),
/// plus the intermediate 25% at divisor 4.
pub const RAMP_STEPS_PERMILLE: [u32; 6] = [125, 250, 500, 1000, 500, 250];

/// The ramp step covering elapsed_ms inside a dwell_ms segment: six equal
/// sub-steps. Returns (step index, intensity permille, TickWork divisor).
/// An elapsed past the segment end clamps to the last step.
pub fn ramp_step_for_elapsed(elapsed_ms: u64, dwell_ms: u64) -> (usize, u32, u32) {
    if dwell_ms == 0 { return (0, RAMP_STEPS_PERMILLE[0], 8); }
    let step = if elapsed_ms >= dwell_ms { 5 } else { (elapsed_ms * 6 / dwell_ms) as usize };
    let permille = RAMP_STEPS_PERMILLE[step];
    (step, permille, (1000 / permille).max(1))
}

fn autonomous_mix(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^= x >> 33;
    x
}

/// Xorshift64* seeded RNG for schedule/burst decisions. Pure and
/// deterministic: no clock, no thread-local state, no external crate.
#[derive(Clone, Copy, Debug)]
struct SeededRng(u64);

impl SeededRng {
    fn new(seed: u64) -> Self { Self(autonomous_mix(seed ^ 0x9e37_79b9_7f4a_7c15) | 1) }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, bound: u64) -> u64 {
        if bound == 0 { 0 } else { self.next_u64() % bound }
    }
}

/// Per-segment parameters derived deterministically from the schedule seed
/// and the segment index: ramp staircase, ALU iteration bound, and the
/// burst submit/gap cadence. Pure data; the device paths only read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SegmentParams {
    pub ramp_steps_permille: [u32; 6],
    pub divisor: u32,
    pub alu_iterations: usize,
    pub burst_ticks: u32,
    pub burst_gap_min_ms: u64,
    pub burst_gap_max_ms: u64,
    pub seed: u64,
}

impl SegmentParams {
    fn for_mode(mode: AutonomousMode, seed: u64, index: usize) -> Self {
        let segment_seed = autonomous_mix(
            seed.wrapping_add((index as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15))
                ^ mode.weight_pct() as u64);
        let mut rng = SeededRng::new(segment_seed);
        Self {
            ramp_steps_permille: RAMP_STEPS_PERMILLE,
            divisor: if mode == AutonomousMode::RampSteps { 8 } else { 1 },
            alu_iterations: ALU_SHADER_ITERATIONS,
            burst_ticks: 8 + rng.below(17) as u32,
            burst_gap_min_ms: BURST_MIN_GAP_MS,
            burst_gap_max_ms: BURST_MAX_GAP_MS,
            seed: segment_seed,
        }
    }
}

/// One planned autonomous segment: a mode, its prorated dwell, and the
/// parameters the submit path reads for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SegmentPlan {
    pub mode: AutonomousMode,
    pub dwell_ms: u64,
    pub params: SegmentParams,
}

/// The plan-relative evidence one segment is expected to produce at the
/// planned submission period. This is the pure helper the runtime load gate
/// generalizes from: expected unique bytes and checks per segment, with
/// probes_measured=false where a segment's checks must not be read as
/// measured (copy-engine: its evidence is the runtime copy-engine util).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SegmentExpectation {
    pub mode: AutonomousMode,
    pub dwell_ms: u64,
    pub expected_ticks: u64,
    pub expected_unique_bytes: u64,
    pub expected_issued_bytes: u64,
    pub expected_checks: u64,
    pub probes_measured: bool,
}

/// Schedule-wide sums of SegmentExpectation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AutonomousExpectationTotals {
    pub expected_ticks: u64,
    pub expected_unique_bytes: u64,
    pub expected_issued_bytes: u64,
    pub expected_checks: u64,
}

/// Expected evidence for one segment at texture_count, from the same
/// TickWork plan the device path issues. Ramp integrates its six sub-steps;
/// burst adds the mean seeded gap over its burst cadence to the period.
pub fn autonomous_segment_expectation(
    mode: AutonomousMode, dwell_ms: u64, texture_count: usize,
) -> SegmentExpectation {
    let probes_measured = mode != AutonomousMode::CopyEngine;
    let zero = SegmentExpectation { mode, dwell_ms, expected_ticks: 0,
        expected_unique_bytes: 0, expected_issued_bytes: 0,
        expected_checks: 0, probes_measured };
    if dwell_ms == 0 || texture_count == 0 { return zero; }
    let (ticks, unique, issued) = match mode {
        AutonomousMode::RampSteps => {
            let mut ticks = 0.0f64;
            let mut unique = 0.0f64;
            let mut issued = 0.0f64;
            for step in 0..6u64 {
                let start = dwell_ms * step / 6;
                let sub_dwell = dwell_ms * (step + 1) / 6 - start;
                let work = TickWork::for_mode_at(mode, texture_count, start, dwell_ms);
                let period_ms = work.planned_submission_period().as_secs_f64() * 1000.0;
                if period_ms > 0.0 {
                    let step_ticks = sub_dwell as f64 / period_ms;
                    ticks += step_ticks;
                    unique += step_ticks * work.unique_dram_bytes(texture_count, 0) as f64;
                    issued += step_ticks * work.total_issued_bytes() as f64;
                }
            }
            (ticks, unique, issued)
        }
        AutonomousMode::BurstGaming => {
            let work = TickWork::for_mode(mode, texture_count);
            let period_ms = work.planned_submission_period().as_secs_f64() * 1000.0;
            let mean_gap_ms = (BURST_MIN_GAP_MS + BURST_MAX_GAP_MS) as f64 / 2.0;
            let effective_ms = period_ms + mean_gap_ms / 16.0;
            if effective_ms > 0.0 {
                let ticks = dwell_ms as f64 / effective_ms;
                (ticks, ticks * work.unique_dram_bytes(texture_count, 0) as f64,
                    ticks * work.total_issued_bytes() as f64)
            } else { (0.0, 0.0, 0.0) }
        }
        _ => {
            let work = TickWork::for_mode(mode, texture_count);
            let period_ms = work.planned_submission_period().as_secs_f64() * 1000.0;
            if period_ms > 0.0 {
                let ticks = dwell_ms as f64 / period_ms;
                (ticks, ticks * work.unique_dram_bytes(texture_count, 0) as f64,
                    ticks * work.total_issued_bytes() as f64)
            } else { (0.0, 0.0, 0.0) }
        }
    };
    let expected_ticks = ticks.floor() as u64;
    SegmentExpectation {
        mode,
        dwell_ms,
        expected_ticks,
        expected_unique_bytes: unique.floor() as u64,
        expected_issued_bytes: issued.floor() as u64,
        expected_checks: if probes_measured {
            (dwell_ms / PROBE_MAX_GAP_MS).min(expected_ticks)
        } else { 0 },
        probes_measured,
    }
}

/// Burst submit gating: submit burst_ticks ticks, then idle one seeded gap.
/// Pure, so the cadence and its bounds are provable without a GPU. Gaps are
/// quantized up to a 16 ms grid (the Windows timer tick is 15.625 ms) so the
/// slept gap is at least BURST_MIN_GAP_MS on that grid.
#[derive(Debug, Clone)]
pub struct BurstGate {
    rng: SeededRng,
    ticks_left: u32,
    ticks_per_burst: u32,
    min_gap_ms: u64,
    max_gap_ms: u64,
}

impl BurstGate {
    pub fn new(seed: u64, ticks_per_burst: u32, min_gap_ms: u64, max_gap_ms: u64) -> Self {
        // Quantize the bounds themselves to the 16 ms grid (up for the
        // floor, down for the cap) so a drawn gap can never exceed the cap.
        let min_gap_ms = ((min_gap_ms.max(BURST_MIN_GAP_MS) + 15) / 16 * 16).max(64);
        let max_gap_ms = (max_gap_ms / 16 * 16).max(min_gap_ms);
        let ticks_per_burst = ticks_per_burst.max(1);
        Self { rng: SeededRng::new(seed), ticks_left: ticks_per_burst,
            ticks_per_burst, min_gap_ms, max_gap_ms }
    }

    pub fn ticks_left(&self) -> u32 { self.ticks_left }
    pub fn should_gap(&self) -> bool { self.ticks_left == 0 }
    pub fn record_submitted(&mut self) { self.ticks_left = self.ticks_left.saturating_sub(1); }

    /// The next idle gap in ms; also rearms the burst counter. Callers sleep
    /// for this long and issue nothing, so no probe check is fabricated.
    pub fn next_gap_ms(&mut self) -> u64 {
        let units = (self.max_gap_ms - self.min_gap_ms) / 16 + 1;
        let gap = self.min_gap_ms + self.rng.below(units) * 16;
        self.ticks_left = self.ticks_per_burst;
        gap
    }
}

/// Deterministic prorating of total_ms across modes by weight: floor each
/// share, then hand the leftover milliseconds to the largest fractional
/// remainders (ties by segment order). The result always sums to total_ms.
fn prorated_dwells(total_ms: u64, modes: &[AutonomousMode]) -> Vec<u64> {
    if modes.is_empty() { return Vec::new(); }
    let total_weight: u64 = modes.iter().map(|m| m.weight_pct() as u64).sum();
    let mut dwells: Vec<u64> = Vec::with_capacity(modes.len());
    let mut remainders: Vec<u64> = Vec::with_capacity(modes.len());
    for mode in modes {
        let numerator = total_ms as u128 * mode.weight_pct() as u128;
        dwells.push((numerator / total_weight as u128) as u64);
        remainders.push((numerator % total_weight as u128) as u64);
    }
    let leftover = (total_ms - dwells.iter().sum::<u64>()) as usize;
    let mut order: Vec<usize> = (0..modes.len()).collect();
    order.sort_by(|&a, &b| remainders[b].cmp(&remainders[a]).then(a.cmp(&b)));
    for &index in order.iter().take(leftover.min(order.len())) { dwells[index] += 1; }
    dwells
}

/// The native autonomous schedule: modes prorated over the window by weight,
/// with trailing segments dropped deterministically when the minimum dwell
/// cannot fit. Mirrors CurveSweepSchedule: pure plan, no GPU.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutonomousSchedule {
    seed: u64,
    duration_sec: u64,
    texture_count: usize,
    segments: Vec<SegmentPlan>,
}

impl AutonomousSchedule {
    /// Full six-mode schedule. Seed 0 selects AUTONOMOUS_DEFAULT_SEED.
    pub fn build(duration_sec: u64, seed: u64, texture_count: usize) -> Self {
        Self::build_with_modes(duration_sec, seed, texture_count, &AutonomousMode::ALL)
    }

    /// Auto Tuning subset (ramp-steps -> alu-compute -> dram-sweep).
    pub fn build_subset(duration_sec: u64, seed: u64, texture_count: usize) -> Self {
        Self::build_with_modes(duration_sec, seed, texture_count, &AutonomousMode::AUTO_TUNING_SUBSET)
    }

    /// Schedule over an explicit mode list (order preserved). Trailing-drop
    /// rule: while any kept segment would dwell less than
    /// MIN_SEGMENT_DWELL_MS, the last segment is dropped and the remainder
    /// re-prorated; a window shorter than one minimum dwell plans nothing.
    pub fn build_with_modes(
        duration_sec: u64, seed: u64, texture_count: usize, modes: &[AutonomousMode],
    ) -> Self {
        let seed = if seed == 0 { AUTONOMOUS_DEFAULT_SEED } else { seed };
        let total_ms = duration_sec.saturating_mul(1000);
        let mut kept: Vec<AutonomousMode> = modes.to_vec();
        let mut segments: Vec<SegmentPlan> = Vec::new();
        if total_ms >= MIN_SEGMENT_DWELL_MS && !kept.is_empty() {
            loop {
                let dwells = prorated_dwells(total_ms, &kept);
                if kept.len() <= 1 || dwells.iter().all(|d| *d >= MIN_SEGMENT_DWELL_MS) { break; }
                kept.pop();
            }
            let dwells = prorated_dwells(total_ms, &kept);
            if dwells.iter().all(|d| *d >= MIN_SEGMENT_DWELL_MS) {
                segments = kept.iter().zip(&dwells).enumerate()
                    .map(|(index, (mode, dwell_ms))| SegmentPlan {
                        mode: *mode,
                        dwell_ms: *dwell_ms,
                        params: SegmentParams::for_mode(*mode, seed, index),
                    })
                    .collect();
            }
        }
        Self { seed, duration_sec, texture_count, segments }
    }

    pub fn segments(&self) -> &[SegmentPlan] { &self.segments }
    pub fn seed(&self) -> u64 { self.seed }
    pub fn duration_sec(&self) -> u64 { self.duration_sec }
    pub fn texture_count(&self) -> usize { self.texture_count }
    /// Sum of kept dwells: the full window, or less only when the plan is
    /// empty (a window shorter than one minimum dwell).
    pub fn total_planned_ms(&self) -> u64 { self.segments.iter().map(|s| s.dwell_ms).sum() }

    /// The segment covering elapsed_ms, with the elapsed time inside it.
    pub fn segment_at(&self, elapsed_ms: u64) -> Option<(usize, &SegmentPlan, u64)> {
        let mut start = 0u64;
        for (index, segment) in self.segments.iter().enumerate() {
            if elapsed_ms < start + segment.dwell_ms {
                return Some((index, segment, elapsed_ms - start));
            }
            start += segment.dwell_ms;
        }
        None
    }

    pub fn mode_at(&self, elapsed_ms: u64) -> Option<AutonomousMode> {
        self.segment_at(elapsed_ms).map(|(_, segment, _)| segment.mode)
    }

    /// Plan-relative expectation for one planned mode (zero when absent).
    pub fn expectation_for(&self, mode: AutonomousMode) -> SegmentExpectation {
        match self.segments.iter().find(|s| s.mode == mode) {
            Some(segment) => autonomous_segment_expectation(mode, segment.dwell_ms, self.texture_count),
            None => SegmentExpectation { mode, dwell_ms: 0, expected_ticks: 0,
                expected_unique_bytes: 0, expected_issued_bytes: 0,
                expected_checks: 0, probes_measured: mode != AutonomousMode::CopyEngine },
        }
    }

    pub fn expected_totals(&self) -> AutonomousExpectationTotals {
        let mut totals = AutonomousExpectationTotals::default();
        for segment in &self.segments {
            let expectation = self.expectation_for(segment.mode);
            totals.expected_ticks += expectation.expected_ticks;
            totals.expected_unique_bytes += expectation.expected_unique_bytes;
            totals.expected_issued_bytes += expectation.expected_issued_bytes;
            totals.expected_checks += expectation.expected_checks;
        }
        totals
    }

    /// The unique-bytes rate this schedule sizes for, for the runtime gate.
    pub fn plan_unique_bytes_per_sec(&self) -> f64 {
        let seconds = self.total_planned_ms() as f64 / 1000.0;
        if !(seconds.is_finite() && seconds > 0.0) { return 0.0; }
        self.expected_totals().expected_unique_bytes as f64 / seconds
    }

    /// The actual plan as published in workload status, cheapest segments
    /// (trailing drops already applied) first-class: mode, dwell, params and
    /// the per-segment expectation the gate generalizes from.
    pub fn to_json(&self) -> Value {
        let segments: Vec<Value> = self.segments.iter().map(|segment| {
            let expectation = autonomous_segment_expectation(
                segment.mode, segment.dwell_ms, self.texture_count);
            json!({
                "mode": segment.mode.as_str(),
                "dwellMs": segment.dwell_ms,
                "params": {
                    "rampStepsPermille": segment.params.ramp_steps_permille,
                    "divisor": segment.params.divisor,
                    "aluIterations": segment.params.alu_iterations,
                    "burstTicks": segment.params.burst_ticks,
                    "burstGapMinMs": segment.params.burst_gap_min_ms,
                    "burstGapMaxMs": segment.params.burst_gap_max_ms,
                    "seed": segment.params.seed,
                },
                "expectedTicks": expectation.expected_ticks,
                "expectedUniqueBytes": expectation.expected_unique_bytes,
                "expectedIssuedBytes": expectation.expected_issued_bytes,
                "expectedChecks": expectation.expected_checks,
                "probesMeasured": expectation.probes_measured,
            })
        }).collect();
        json!({
            "scheduleSeed": self.seed,
            "durationSec": self.duration_sec,
            "textureCount": self.texture_count,
            "segments": segments,
        })
    }
}

impl TickWork {
    pub fn for_level(level: SweepLevel, texture_count: usize) -> Self {
        let mut work = Self::plan(texture_count);
        let divisor = match level { SweepLevel::H => 1, SweepLevel::M => 2, SweepLevel::L => 8 };
        work.copies /= divisor;
        work.blend_draws /= divisor;
        work.sweep_draws /= divisor;
        work.alu_draws /= divisor;
        work
    }

    /// Base work for an autonomous mode. Ramp-steps starts at its first
    /// (12.5%) step; use for_mode_at for the staircase position.
    pub fn for_mode(mode: AutonomousMode, texture_count: usize) -> Self {
        Self::for_mode_at(mode, texture_count, 0, MIN_SEGMENT_DWELL_MS)
    }

    /// Work for a mode at a position inside its segment. dram-sweep,
    /// thermal-soak and burst-gaming issue today's soak plan (thermal abort
    /// stays with the runtime temperature path, not the segment); copy-engine
    /// issues only its copy batch (the D3D12 copy queue runs it; the D3D11
    /// clears are gone); alu-compute swaps the blend/sweep draws for
    /// full-screen ALU passes; ramp-steps divides the soak plan by the
    /// staircase divisor for its current step.
    pub fn for_mode_at(
        mode: AutonomousMode, texture_count: usize,
        segment_elapsed_ms: u64, segment_dwell_ms: u64,
    ) -> Self {
        match mode {
            AutonomousMode::RampSteps => {
                let (_, _, divisor) = ramp_step_for_elapsed(segment_elapsed_ms, segment_dwell_ms);
                let divisor = divisor as usize;
                let mut work = Self::plan(texture_count);
                work.copies /= divisor;
                work.blend_draws /= divisor;
                work.sweep_draws /= divisor;
                work.alu_draws /= divisor;
                work
            }
            AutonomousMode::DramSweep | AutonomousMode::ThermalSoak | AutonomousMode::BurstGaming => {
                Self::plan(texture_count)
            }
            AutonomousMode::CopyEngine => Self {
                copies: if traffic_target_count(texture_count) > 1 { COPIES_PER_TICK } else { 0 },
                blend_draws: 0,
                sweep_draws: 0,
                alu_draws: 0,
                clears: 0,
                verify_draws: 0,
            },
            AutonomousMode::AluCompute => {
                let base = Self::plan(texture_count);
                Self {
                    copies: 0,
                    blend_draws: 0,
                    sweep_draws: 0,
                    alu_draws: if traffic_target_count(texture_count) > 1 { ALU_PASSES_PER_TICK } else { 0 },
                    clears: base.clears,
                    verify_draws: base.verify_draws,
                }
            }
        }
    }

    /// Work for a planned segment at a position inside it.
    pub fn for_segment(segment: &SegmentPlan, texture_count: usize, segment_elapsed_ms: u64) -> Self {
        Self::for_mode_at(segment.mode, texture_count, segment_elapsed_ms, segment.dwell_ms)
    }

    pub fn plan(texture_count: usize) -> Self {
        // Two targets are the floor for every phase: a pass cannot sample the
        // target it renders into, and the sweep has to keep its eight sources
        // distinct from the destination as well.
        let traffic = traffic_target_count(texture_count);
        let sweepable = traffic > SWEEP_READS_PER_PIXEL;
        Self {
            copies: if traffic > 1 { COPIES_PER_TICK } else { 0 },
            blend_draws: if traffic > 1 { BLEND_PASSES_PER_TICK } else { 0 },
            sweep_draws: if sweepable { SWEEP_PASSES_PER_TICK } else { 0 },
            alu_draws: 0,
            clears: CLEARS_PER_TICK,
            verify_draws: usize::from(verification_target_count(texture_count) > 0),
        }
    }

    /// Draw calls the submission issues. The submit thread's CPU cost tracks
    /// this, not the byte count: the sweep moves 9 targets per call.
    pub fn draw_calls(&self) -> usize { self.blend_draws + self.sweep_draws + self.alu_draws + self.verify_draws }

    /// True for a degenerate allocation that has nothing to submit.
    pub fn is_empty(&self) -> bool { self.draw_calls() == 0 && self.copies == 0 }

    /// Traffic the copies would move at full size: each copy reads one texture
    /// and writes another, so twice the copied volume. Reporting only, and
    /// excluded from both bandwidth counters (the driver fast-paths copies).
    pub fn copy_dram_bytes(&self) -> u64 { self.copies as u64 * TEXTURE_BYTES * 2 }

    /// Traffic the blended, sampled passes issue: a pass reads one target
    /// (`Load`), blends into a second (ROP read + write) and writes it back.
    /// Counted per pass, so this is issued traffic, not unique DRAM bytes.
    ///
    /// The verification pass is deliberately excluded: it rasterises only
    /// `ARTIFACT_BAND_HEIGHT` rows (768 KiB of stores, no full-target read or
    /// write), so counting it as a blend pass would overstate the plan by
    /// ~108 MiB per submission instead of understating it by 0.75 MiB.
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
    pub fn dram_bytes(&self) -> u64 { self.blend_dram_bytes() + self.sweep_dram_bytes() + self.alu_dram_bytes() }

    /// Traffic one ALU-compute pass issues: one sampled source read and one
    /// destination write (no blend read-back, the pass is not ROP-bound).
    pub fn alu_dram_bytes(&self) -> u64 {
        self.alu_draws as u64 * TEXTURE_BYTES * ALU_DRAM_MULTIPLIER
    }

    /// Issued-plan traffic including the copy-engine segment, whose copies
    /// ARE its work. For every draw-bearing profile this is exactly
    /// dram_bytes(), because token copies stay excluded there (the driver
    /// fast-paths them and counting them would invent bandwidth).
    pub fn total_issued_bytes(&self) -> u64 {
        if self.draw_calls() == 0 { self.dram_bytes() + self.copy_dram_bytes() } else { self.dram_bytes() }
    }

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
        let traffic = traffic_target_count(texture_count);
        if traffic == 0 { return 0; }
        let mut reads = vec![false; texture_count];
        let mut writes = vec![false; texture_count];
        for pass in 0..self.blend_draws {
            let index = blend_target_index(pass, tick, texture_count);
            // The blend samples a neighbour and read-modify-writes its own
            // destination: both are reads of distinct locations. The neighbour
            // is the next *traffic* target, never a reserved verification one.
            reads[index] = true;
            reads[(index + 1) % traffic] = true;
            writes[index] = true;
        }
        for pass in 0..self.sweep_draws {
            let target = sweep_target_index(pass, tick, texture_count, self);
            writes[target] = true;
            for read in 0..SWEEP_READS_PER_PIXEL {
                reads[sweep_source_index(target, read, texture_count)] = true;
            }
        }
        for pass in 0..self.alu_draws {
            let index = blend_target_index(pass, tick, texture_count);
            // ALU passes sample a neighbour and write their own destination
            // outright (no blend, so no destination read): one distinct read
            // and one distinct write per pass at most, like the sweep.
            if traffic > 1 { reads[(index + 1) % traffic] = true; }
            writes[index] = true;
        }
        if self.draw_calls() == 0 && self.copies > 0 {
            // Copy-engine only: the batch always copies the fixed four-buffer
            // pool (two sources, two destinations) on the D3D12 copy queue, so
            // its distinct bytes are the whole pool regardless of texture
            // count or tick. Draw-bearing profiles never reach this, so their
            // unique figure (and the copy exclusion documented on dram_bytes)
            // is unchanged.
            return 4 * TEXTURE_BYTES;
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

    /// FLOPs the ALU-compute passes issue at the bounded generated-HLSL
    /// iteration count. Zero outside the alu-compute segment.
    pub fn alu_shader_flops(&self) -> u64 {
        self.alu_draws as u64 * PIXELS_PER_PASS * ALU_SHADER_ITERATIONS as u64 * ALU_FLOPS_PER_ITERATION
    }

    /// The submission period the plan sizes for: the blend and sweep memory
    /// time at the per-phase planning rates. The phases run in sequence inside
    /// one submission, so the period is their sum.
    pub fn planned_submission_period(&self) -> Duration {
        let mut seconds = self.blend_dram_bytes() as f64 / BLEND_PLAN_BYTES_PER_SEC
            + self.sweep_dram_bytes() as f64 / SWEEP_PLAN_BYTES_PER_SEC
            + self.alu_dram_bytes() as f64 / SWEEP_PLAN_BYTES_PER_SEC
            + self.alu_shader_flops() as f64 / ALU_PLAN_FLOPS_PER_SEC;
        if self.draw_calls() == 0 && self.copies > 0 {
            // Copy-engine has no draws to size a period from; its copies are
            // planned at the streaming rate. Draw-bearing profiles unchanged.
            seconds += self.copy_dram_bytes() as f64 / SWEEP_PLAN_BYTES_PER_SEC;
        }
        let seconds = seconds;
        if seconds.is_finite() && seconds > 0.0 {
            Duration::from_secs_f64(seconds)
        } else {
            Duration::ZERO
        }
    }

    /// The unique (DRAM-comparable) bytes per second this plan sizes for.
    ///
    /// The host load gate compares a MEASURED window to this rate, so the floor
    /// is a ratio of the plan rather than an absolute number that a different
    /// allocation - or a starved ring - could also pass.
    pub fn plan_unique_bytes_per_sec(&self, texture_count: usize) -> f64 {
        let seconds = self.planned_submission_period().as_secs_f64();
        if !(seconds.is_finite() && seconds > 0.0) { return 0.0; }
        self.unique_dram_bytes(texture_count, 0) as f64 / seconds
    }
}

/// How many targets are reserved for the lagged probe. `PROBE_VERIFICATION_TARGETS`
/// is the design value, but the sweep still needs its eight sources plus a
/// destination inside the traffic set, so a small allocation keeps only what it
/// can spare and a count below the analytic minimum keeps none.
fn verification_target_count(count: usize) -> usize {
    PROBE_VERIFICATION_TARGETS.min(count.saturating_sub(SWEEP_READS_PER_PIXEL + 1))
}

/// Targets every traffic phase may use: everything except the reserved tail.
///
/// The verification targets are the **last** `verification_target_count`
/// indices, so the traffic indices are exactly `0..traffic` and no index math
/// has to interleave around a hole. That is what makes the exclusion provable
/// for any allocation: the sweep, the copies, the clears and the blend rotation
/// all take their modulus from this value, so none of them can name a reserved
/// index.
fn traffic_target_count(count: usize) -> usize {
    count.saturating_sub(verification_target_count(count))
}

/// True when `index` is a reserved verification target at this allocation size.
fn is_verification_target_index(index: usize, count: usize) -> bool {
    index >= traffic_target_count(count)
}

/// The verification target the band pass writes this submission. Rotation is
/// one slot per submission over the reserved tail, so four consecutive
/// submissions fill all four and every check reads four distinct lags.
fn verification_target_index(tick: u64, count: usize) -> Option<usize> {
    let reserved = verification_target_count(count);
    if reserved == 0 { return None; }
    Some(traffic_target_count(count) + (tick % reserved as u64) as usize)
}

/// The blend target of one pass. The rotation advances one target per pass and
/// one per submission over the *traffic* set, so a run covers every stressed
/// target and never lands on a verification target (a later blend pass would
/// fold the pure-banded bytes away with its 0.25 alpha).
fn blend_target_index(pass: usize, tick: u64, count: usize) -> usize {
    let traffic = traffic_target_count(count);
    if traffic == 0 { 0 } else { (tick as usize).wrapping_add(pass) % traffic }
}

/// The target the clears wipe. Clears run on the traffic set for the same
/// reason as the blend: a clear between a verification band write and its
/// lagged readback would turn a healthy GPU into a false mismatch.
fn clear_target_index(pass: usize, tick: u64, count: usize) -> usize {
    let traffic = traffic_target_count(count);
    if traffic == 0 { 0 } else { (tick as usize).wrapping_add(pass) % traffic }
}

/// Distance between the sweep's source targets. `traffic / (reads + 1)` keeps
/// `(read + 1) * step < traffic`, so no source can alias the destination, and
/// the eight reads of one pass land across the whole traffic set.
fn sweep_source_step(count: usize) -> usize {
    (traffic_target_count(count) / (SWEEP_READS_PER_PIXEL + 1)).max(1)
}

/// The target one sweep pass writes. Consecutive passes walk consecutive
/// targets, so a sweep sweeps: with eight sources per pass, 128 passes touch
/// every traffic target of any allocation up to the 512-target cap.
fn sweep_target_index(pass: usize, tick: u64, count: usize, work: &TickWork) -> usize {
    let traffic = traffic_target_count(count);
    if traffic == 0 { return 0; }
    let start = (tick.wrapping_mul(work.sweep_draws as u64)) % traffic as u64;
    (start as usize).wrapping_add(pass) % traffic
}

/// The `read`-th source target of a sweep pass, strided across the traffic set
/// from the destination.
fn sweep_source_index(target: usize, read: usize, count: usize) -> usize {
    let traffic = traffic_target_count(count);
    if traffic == 0 { return 0; }
    target.wrapping_add((read + 1).wrapping_mul(sweep_source_step(count))) % traffic
}

/// The source of one token copy: the copies walk the traffic set instead of
/// copying the same two targets, without costing more copy calls.
fn copy_source_index(pass: usize, tick: u64, count: usize) -> usize {
    let traffic = traffic_target_count(count);
    if traffic == 0 { return 0; }
    let step = (traffic / COPIES_PER_TICK.max(1)).max(1);
    (tick as usize).wrapping_add(pass.wrapping_mul(step)) % traffic
}

/// The destination of one token copy: the far half of the traffic set, so the
/// copy traffic spans the resident allocation.
fn copy_dest_index(source: usize, count: usize) -> usize {
    let traffic = traffic_target_count(count);
    if traffic == 0 { return 0; }
    source.wrapping_add((traffic / 2).max(1)) % traffic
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

}

/// The probe readback ring's slot bookkeeping, split from the D3D11 objects so
/// the one rule that must never break - a slot is not reused while its query is
/// still unsignalled - is provable without a GPU.
///
/// The ring is a set, not a queue: any free slot can take the next readback, and
/// a slot only becomes free when the query for its copies has `S_OK`ed and its
/// staging textures have been mapped, compared and unmapped exactly once.
#[derive(Debug)]
struct ReadbackSlots {
    occupied: [bool; PROBE_READBACK_SLOTS],
}

impl ReadbackSlots {
    fn new() -> Self { Self { occupied: [false; PROBE_READBACK_SLOTS] } }

    /// Claims a free slot for the readback about to be issued. `None` means
    /// every slot is still waiting on the GPU: the caller skips this probe
    /// instead of blocking, and the cap on outstanding readbacks holds.
    fn claim(&mut self) -> Option<usize> {
        let slot = self.occupied.iter().position(|busy| !busy)?;
        self.occupied[slot] = true;
        Some(slot)
    }

    /// Frees a slot whose query signalled and whose maps are done.
    fn release(&mut self, slot: usize) {
        if let Some(flag) = self.occupied.get_mut(slot) { *flag = false; }
    }

    fn occupied(&self) -> usize { self.occupied.iter().filter(|busy| **busy).count() }

    fn is_empty(&self) -> bool { self.occupied() == 0 }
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

/// Bytes in a binary gigabyte, used only by the soak sizing constants.
const GIB: u64 = 1024 * 1024 * 1024;
/// Share of the adapter's reported VRAM the soak targets.
///
/// # Why not 80 %
///
/// The soak's job is to keep DRAM busy, not to own the card. At 80 % of a
/// 12 GB B580 (a reported 12.73e9 B) the resident set was **10.19 GB**, leaving
/// ~1.8 GB for the desktop, the compositor and WebView2. Residency then paged:
/// frames in flight collapsed to one, the run read ~20 GB/s, 56 W and 43 C, and
/// the "not stressing" guard failed the step even though the allocation was
/// full. A smaller resident set that fits beside the desktop keeps the 3-D
/// engine fed, which is what shows up as high W, high GB/s and frames in
/// flight >= 2. The set is still tens of times larger than L2, so DRAM (not the
/// cache) still sets the rate.
const SOAK_VRAM_PERCENT: u64 = 60;
/// VRAM the soak always leaves to the rest of the system: the desktop,
/// compositor, WebView2's surfaces and the driver's own residency. This is the
/// second half of `min(SOAK_VRAM_PERCENT of total, total - HEADROOM)`; on a
/// 12 GB card the percentage cap binds first (~7.6 GB, ~5 GB left), and this
/// floor keeps a future percentage raise from re-creating the paging defect.
const SOAK_VRAM_HEADROOM_BYTES: u64 = 4 * GIB;
/// Smallest resident set the soak will build, for adapters small enough that
/// the percentage/headroom rule lands below it. Nine 3072x3072 targets are the
/// analytic minimum (the sweep needs eight distinct sources plus its
/// destination) and this floor is far above that, so a small card still gets a
/// real streaming set instead of a two-target toy. Capped at half the card in
/// `soak_vram_target_bytes` so the floor can never fill a smaller card.
const SOAK_VRAM_FLOOR_BYTES: u64 = 2 * GIB;
/// Adapter VRAM the soak assumes when DXGI reports none. Fixed and conservative
/// rather than a guess at the card: 4 GiB is a real soak on any Arc and cannot
/// starve a desktop on a card that would have reported 4-8 GB.
const SOAK_VRAM_UNKNOWN_TOTAL_BYTES: u64 = 4 * GIB;

/// The VRAM the soak will try to allocate, from the adapter's reported total.
/// Pure, so the sizing is provable for fake adapters of any size without a GPU:
/// 60 % of a 12 GB B580 is ~7.6 GB (not the old ~10.19 GB), a small adapter
/// lands on the floor, and an unknown total lands on the fixed conservative
/// cap. Never zero, so an allocation request always exists to report on.
fn soak_vram_target_bytes(total_bytes: u64) -> u64 {
    if total_bytes == 0 { return SOAK_VRAM_UNKNOWN_TOTAL_BYTES; }
    let percent_of_total = ((total_bytes as u128 * SOAK_VRAM_PERCENT as u128) / 100) as u64;
    let headroom_capped = total_bytes.saturating_sub(SOAK_VRAM_HEADROOM_BYTES);
    let floor = SOAK_VRAM_FLOOR_BYTES.min(total_bytes / 2);
    percent_of_total.min(headroom_capped).max(floor)
}

fn allocation_plan(nominal_bytes: u64) -> AllocationPlan {
    let target_bytes = soak_vram_target_bytes(nominal_bytes);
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
    curve_schedule: Mutex<Option<(CurveSweepSchedule, u64)>>,
    level_counts: [AtomicU64; 3],
    current_level: AtomicU64,
    tdr_count: AtomicU64,
    artifact_error_count: AtomicU64,
    artifact_checks: AtomicU64,
    /// Structured attribution of the FIRST render-integrity failure: which
    /// half failed (lagged band probe / exact-ALU oracle), the mismatched byte
    /// counts, and for a band failure the target, band start and tick. Kept as
    /// the first failure so a later clean check never erases the evidence.
    artifact_failure: Mutex<Option<Value>>,
    /// Times the device stopped retiring work (event query never completed).
    hang_count: AtomicU64,
    /// True while the submit thread is inside a probe readback's `Map`. The
    /// copies are now ordered and polled, so the thread is inside this window
    /// only once the query has signalled; it is kept published because a driver
    /// whose `Map` blocks anyway is exactly the wedge the run controller must
    /// still be able to see.
    probe_in_flight: AtomicBool,
    probe_started: Mutex<Option<Instant>>,
    /// Longest probe observation this run has recorded, in ms: the age of an
    /// outstanding readback at the moment it completed, and the duration of any
    /// `Map` window. Persisted with the report so a stalled readback is
    /// diagnosable from the stored run alone instead of from a live status.
    probe_wait_ms_max: AtomicU64,
    /// When the last readback completed. `None` means no check has landed yet,
    /// which makes the next submission probe immediately.
    last_check: Mutex<Option<Instant>>,
    autonomous: Mutex<Option<AutonomousLive>>,
}

/// Live autonomous segment state shared between the submit thread (which
/// observes issued counters) and status(). Baselines are the cumulative
/// issued counters at the segment boundary, so segment counters are deltas.
#[derive(Debug)]
struct AutonomousLive {
    schedule: AutonomousSchedule,
    started: Instant,
    segment_index: usize,
    baseline_draws: u64,
    baseline_copies: u64,
    baseline_unique: u64,
    baseline_checks: u64,
    baseline_errors: u64,
    segment_draws: u64,
    segment_copies: u64,
    segment_unique: u64,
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

    /// Keeps the FIRST render-integrity failure's attribution. Later failures
    /// (or a clean check) never overwrite it: the first is the one the abort
    /// raced, and a report must not lose it.
    pub fn record_artifact_failure(&self, failure: Value) {
        if let Ok(mut slot) = self.artifact_failure.lock() {
            if slot.is_none() { *slot = Some(failure); }
        }
    }

    pub fn artifact_failure(&self) -> Option<Value> {
        self.artifact_failure.lock().ok().and_then(|slot| slot.clone())
    }

    /// Records one completed probe readback, whether it matched or not. The
    /// timestamp starts the wall-clock gap that bounds the next probe.
    pub fn record_artifact_check(&self) -> u64 {
        if let Ok(mut slot) = self.last_check.lock() { *slot = Some(Instant::now()); }
        self.artifact_checks.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Marks the start of a probe `Map` window. Called immediately before the
    /// map/compare so the run controller can attribute a blocking driver to the
    /// readback it is running.
    pub fn begin_probe(&self) {
        if let Ok(mut slot) = self.probe_started.lock() { *slot = Some(Instant::now()); }
        self.probe_in_flight.store(true, Ordering::SeqCst);
    }

    /// Clears the in-flight marker once the `Map`/compare returned, folding the
    /// window into the run's maximum so a pathologically slow map survives the
    /// run in the persisted report.
    pub fn end_probe(&self) {
        let waited = self.probe_started.lock().ok().and_then(|slot| *slot)
            .map(|started| started.elapsed().as_millis().min(u64::MAX as u128) as u64);
        if let Some(waited) = waited { self.record_probe_wait(waited); }
        self.probe_in_flight.store(false, Ordering::SeqCst);
        if let Ok(mut slot) = self.probe_started.lock() { *slot = None; }
    }

    /// Publishes a readback as overdue: the query for its copies has not
    /// signalled inside `PROBE_BUDGET_MS`. The marker names the readback's own
    /// issue time so `probe_wait_ms` reads past the budget - the run controller
    /// only exempts a probe that is still inside it.
    fn mark_probe_overdue(&self, issued: Instant) {
        if let Ok(mut slot) = self.probe_started.lock() { *slot = Some(issued); }
        self.probe_in_flight.store(true, Ordering::SeqCst);
    }

    /// Folds one probe observation (readback age or map wait, in ms) into the
    /// run's maximum. Additive telemetry: a healthy run's figure is bounded by
    /// the budget, and a stalled one shows how far past it it got.
    pub fn record_probe_wait(&self, ms: u64) {
        self.probe_wait_ms_max.fetch_max(ms, Ordering::SeqCst);
    }

    pub fn probe_wait_ms_max(&self) -> u64 { self.probe_wait_ms_max.load(Ordering::SeqCst) }

    pub fn probe_in_flight(&self) -> bool { self.probe_in_flight.load(Ordering::SeqCst) }

    /// How long the current probe has been inside its `Map` window - or, when
    /// the readback was marked overdue, how long that readback had been in
    /// flight. Zero when no probe is in flight, so a status reader never sees a
    /// stale wait.
    pub fn probe_wait_ms(&self) -> u64 {
        if !self.probe_in_flight.load(Ordering::SeqCst) { return 0; }
        self.probe_started.lock().ok().and_then(|slot| *slot)
            .map(|started| started.elapsed().as_millis().min(u64::MAX as u128) as u64)
            .unwrap_or(0)
    }

    /// Milliseconds since the last recorded readback, or `None` when none has
    /// landed yet.
    pub fn ms_since_last_check(&self) -> Option<u64> {
        self.last_check.lock().ok().and_then(|slot| *slot)
            .map(|last| last.elapsed().as_millis().min(u64::MAX as u128) as u64)
    }

    pub fn tdr_count(&self) -> u64 { self.tdr_count.load(Ordering::SeqCst) }
    pub fn artifact_error_count(&self) -> u64 { self.artifact_error_count.load(Ordering::SeqCst) }
    pub fn artifact_checks(&self) -> u64 { self.artifact_checks.load(Ordering::SeqCst) }

    /// Installs the autonomous schedule a run will follow. Called before the
    /// submit thread starts, so the first segment's baselines are the zero
    /// counters of a fresh health record.
    pub fn install_autonomous(&self, schedule: AutonomousSchedule, started: Instant) {
        if let Ok(mut slot) = self.autonomous.lock() {
            *slot = Some(AutonomousLive {
                schedule,
                started,
                segment_index: 0,
                baseline_draws: 0,
                baseline_copies: 0,
                baseline_unique: 0,
                baseline_checks: self.artifact_checks.load(Ordering::SeqCst),
                baseline_errors: self.artifact_error_count.load(Ordering::SeqCst),
                segment_draws: 0,
                segment_copies: 0,
                segment_unique: 0,
            });
        }
    }

    /// Records the submit thread's cumulative issued counters against the
    /// segment covering now. A segment change re-baselines to the counters
    /// as they stand, so the new segment counts only its own work. Called on
    /// entry to and exit from each submission; a boundary crossed between
    /// submissions is picked up at the next one, and status clamps a stale
    /// segment's counters to zero rather than reporting the previous segment.
    pub fn observe_autonomous_segment(
        &self, segment_index: usize, issued_draws: u64, issued_copies: u64, issued_unique: u64,
    ) {
        let checks = self.artifact_checks.load(Ordering::SeqCst);
        let errors = self.artifact_error_count.load(Ordering::SeqCst);
        if let Ok(mut slot) = self.autonomous.lock() {
            if let Some(live) = slot.as_mut() {
                if live.segment_index != segment_index {
                    live.segment_index = segment_index;
                    live.baseline_draws = issued_draws;
                    live.baseline_copies = issued_copies;
                    live.baseline_unique = issued_unique;
                    live.baseline_checks = checks;
                    live.baseline_errors = errors;
                    live.segment_draws = 0;
                    live.segment_copies = 0;
                    live.segment_unique = 0;
                } else {
                    live.segment_draws = issued_draws.saturating_sub(live.baseline_draws);
                    live.segment_copies = issued_copies.saturating_sub(live.baseline_copies);
                    live.segment_unique = issued_unique.saturating_sub(live.baseline_unique);
                }
            }
        }
    }

    /// The additive autonomous status fields: mode, segmentIndex,
    /// segmentElapsedMs, scheduleSeed and the per-segment counters (named
    /// after the existing workloadDraws/workloadCopies/workloadUniqueBytes/
    /// artifactChecks counters they delta). Idle defaults are published even
    /// with no schedule so a reader never has to guess at an absent key.
    pub fn autonomous_status_fields(&self) -> Value {
        let mut fields = json!({
            "mode": Value::Null,
            "segmentIndex": 0,
            "segmentElapsedMs": 0,
            "segmentDwellMs": 0,
            "scheduleSeed": AUTONOMOUS_DEFAULT_SEED,
            "segmentDraws": 0,
            "segmentCopies": Value::Null,
            "segmentUniqueBytes": 0,
            "segmentChecks": 0,
            "segmentErrors": 0,
            "autonomousSchedule": [],
        });
        let live = self.autonomous.lock().ok().and_then(|slot| slot.as_ref().map(|live| {
            (live.schedule.clone(), live.started, live.segment_index,
                live.segment_draws, live.segment_copies, live.segment_unique,
                live.baseline_checks, live.baseline_errors)
        }));
        if let Some((schedule, started, observed_index, draws, copies, unique, base_checks, base_errors)) = live {
            fields["scheduleSeed"] = json!(schedule.seed());
            fields["autonomousSchedule"] = schedule.to_json()["segments"].clone();
            if schedule.segments().first().is_some() {
                fields["workloadProfile"] = json!("autonomous");
                let elapsed_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
                let (index, plan, in_segment) = match schedule.segment_at(elapsed_ms) {
                    Some(found) => found,
                    // Past the planned end (the runtime is stopping the run):
                    // stay on the last segment with its full dwell elapsed.
                    None => (schedule.segments().len() - 1,
                        schedule.segments().last().unwrap(),
                        schedule.segments().last().unwrap().dwell_ms),
                };
                fields["mode"] = json!(plan.mode.as_str());
                fields["segmentIndex"] = json!(index);
                fields["segmentElapsedMs"] = json!(in_segment);
                fields["segmentDwellMs"] = json!(plan.dwell_ms);
                if index == observed_index {
                    fields["segmentDraws"] = json!(draws);
                    fields["segmentCopies"] = json!(copies);
                    fields["segmentUniqueBytes"] = json!(unique);
                    fields["segmentChecks"] = json!(self.artifact_checks()
                        .saturating_sub(base_checks));
                    fields["segmentErrors"] = json!(self.artifact_error_count()
                        .saturating_sub(base_errors));
                }
            }
        }
        fields
    }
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
/// Distinct band rows one verification target holds: the band start walks
/// `tick * bandHeight` modulo `TEXTURE_HEIGHT - bandHeight`, so the positions
/// repeat every `(TEXTURE_HEIGHT - bandHeight) / bandHeight` submissions.
/// Multiplied by the reserved target count this is one full (target, band)
/// cycle, the coverage unit a VRAM rung must read once.
const ARTIFACT_BAND_POSITIONS: usize = ((TEXTURE_HEIGHT - ARTIFACT_BAND_HEIGHT) / ARTIFACT_BAND_HEIGHT) as usize;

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

/// The oracle's per-check seed, derived from the submission tick. Every
/// readback therefore exercises different operand values while the expectation
/// stays a pure function of `(x, y, seed)` the CPU recomputes exactly. Mixed
/// with a Knuth constant so consecutive submissions are far apart.
fn alu_oracle_seed(tick: u64) -> u32 {
    (tick.wrapping_mul(ALU_MUL_E as u64) ^ (tick >> 32)) as u32
}

/// The exact-ALU oracle's 32-bit integer result for one pixel, split into the
/// four bytes an `R8G8B8A8_UINT` render target stores. Pure integer arithmetic
/// on purpose: HLSL `uint` add/multiply/shift/xor are mod-2^32 and exact under
/// any optimisation, so this function and the generated HLSL are the same
/// function, not two approximations of one.
fn alu_oracle_pixel(x: u32, y: u32, seed: u32) -> [u8; 4] {
    let mut h = x.wrapping_mul(ALU_MUL_X)
        .wrapping_add(y.wrapping_mul(ALU_MUL_Y))
        .wrapping_add(seed);
    h ^= h >> ALU_SHIFT_HI;
    h = h.wrapping_mul(ALU_MUL_C);
    h ^= h >> ALU_SHIFT_MID;
    h = h.wrapping_mul(ALU_MUL_D);
    h ^= h >> ALU_SHIFT_HI;
    let a = x.wrapping_add(y.wrapping_mul(ALU_Y_TERM)).wrapping_add(seed);
    let mut b = x.wrapping_mul(y)
        .wrapping_add(seed.wrapping_mul(ALU_SEED_TERM))
        .wrapping_add(ALU_BIAS);
    b ^= b >> ALU_SHIFT_B;
    let mut c = x.wrapping_add(1).wrapping_mul(ALU_MUL_E)
        .wrapping_add(y.wrapping_add(1).wrapping_mul(ALU_Y_STRIDE));
    c ^= c << ALU_SHIFT_C;
    let d = h.wrapping_add(a.wrapping_mul(3)).wrapping_add(b).wrapping_add(c);
    [d as u8, (d >> 8) as u8, (d >> 16) as u8, (d >> 24) as u8]
}

/// Fills `out` with the oracle's expected bytes for a whole check, reusing the
/// caller's buffer so a probe every submission does not allocate.
fn fill_alu_oracle_expected(seed: u32, out: &mut Vec<u8>) {
    out.clear();
    out.reserve(ALU_ORACLE_WIDTH as usize * ALU_ORACLE_HEIGHT as usize * 4);
    for y in 0..ALU_ORACLE_HEIGHT {
        for x in 0..ALU_ORACLE_WIDTH {
            out.extend_from_slice(&alu_oracle_pixel(x, y, seed));
        }
    }
}

/// The whole expectation for one seed. Production fills straight into the
/// readback slot's buffer (`issue_readback`), so this owned copy exists for the
/// tests that pin the CPU function against the generated HLSL.
#[cfg(test)]
fn alu_oracle_expected(seed: u32) -> Vec<u8> {
    let mut out = Vec::new();
    fill_alu_oracle_expected(seed, &mut out);
    out
}

/// Bytes in the oracle's own staging readback that differ from the expectation.
/// The staging texture is exactly `ALU_ORACLE_WIDTH x ALU_ORACLE_HEIGHT`, so the
/// region starts at row 0 and follows `row_pitch` (the driver may pad rows); a
/// short row counts as mismatched so a broken map can never look clean. With
/// `inject` (debug only) one expected byte is flipped, which teaches the check a
/// wrong answer and proves the detection chain.
fn alu_oracle_mismatched_bytes(
    expected: &[u8], row_pitch: u32, data: &[u8], inject: bool,
) -> u64 {
    let width = ALU_ORACLE_WIDTH as usize;
    let mut mismatched = 0u64;
    for row in 0..ALU_ORACLE_HEIGHT as usize {
        let got_row_start = row * row_pitch as usize;
        let want_row_start = row * width * 4;
        for x in 0..width {
            let got = got_row_start + x * 4;
            let want = want_row_start + x * 4;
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

/// One exact-pattern band the workload wrote onto a verification target, kept
/// until the lagged probe has read it back. The expectation is band-relative,
/// so the record only has to remember where the band lives, not what it says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BandRecord {
    tick: u64,
    target: usize,
    band_start: u32,
}

/// The bands one probe reads back: the newest records that are at least
/// `PROBE_LAG_SUBMISSIONS` submissions old, newest first.
///
/// Reading *older* than the freshest possible band is the whole point. The band
/// the previous submission wrote is still in L2; a band written two or more
/// submissions ago has had at least one full sweep (~40 GiB) of DRAM traffic
/// streamed over it, so the readback is a DRAM read of a surface the stress
/// passes themselves produced. Pure, so the lag is provable without a GPU.
fn lagged_probe_records(history: &[BandRecord], tick: u64) -> Vec<BandRecord> {
    history.iter().rev()
        .filter(|record| tick.saturating_sub(record.tick) >= PROBE_LAG_SUBMISSIONS)
        .filter(|record| record.tick < tick)
        .take(PROBE_BANDS_PER_CHECK)
        .copied()
        .collect()
}

/// Bytes across the K lagged bands that differ from the expected pattern.
///
/// The bands are stacked `ARTIFACT_BAND_HEIGHT` rows apart in one staging
/// texture, so band `i` starts at row `i * ARTIFACT_BAND_HEIGHT` and the row
/// pitch of the map applies to every band. The expectation is the same
/// `band_expected` buffer for all of them: the shader derives the pattern from
/// the *band-relative* row, so a band at row 1408 has the same bytes as a band
/// at row 0. A short readback counts as mismatched, exactly like the
/// single-band compare, so a broken map can never look clean.
fn lagged_band_mismatched_bytes(
    records: &[BandRecord], expected: &[u8], row_pitch: u32, data: &[u8], inject: bool,
) -> u64 {
    let band_rows = ARTIFACT_BAND_HEIGHT as usize;
    let band_bytes = row_pitch as usize * band_rows;
    let mut mismatched = 0u64;
    for (index, _record) in records.iter().enumerate() {
        let start = index * band_bytes;
        let Some(band) = data.get(start..start.saturating_add(band_bytes)) else {
            // The map returned less than the bands that were copied: the check
            // is a failure, never a clean read.
            mismatched += expected.len() as u64;
            continue;
        };
        // Only the first band carries the injected fault, so a check reports
        // one corrupted band rather than K identical corruptions.
        mismatched += band_mismatched_bytes(
            expected, TEXTURE_WIDTH, ARTIFACT_BAND_HEIGHT, row_pitch, band, inject && index == 0);
    }
    mismatched
}

/// The first lagged band whose bytes differ, with its mismatch count. Called
/// only after the whole-check compare already failed, so the extra per-band
/// work is a failure-path cost and never touches a healthy window.
fn first_mismatched_band(
    records: &[BandRecord], expected: &[u8], row_pitch: u32, data: &[u8], inject: bool,
) -> Option<(BandRecord, u64)> {
    let band_rows = ARTIFACT_BAND_HEIGHT as usize;
    let band_bytes = row_pitch as usize * band_rows;
    for (index, record) in records.iter().enumerate() {
        let start = index * band_bytes;
        let Some(band) = data.get(start..start.saturating_add(band_bytes)) else {
            return Some((*record, expected.len() as u64));
        };
        let mismatched = band_mismatched_bytes(
            expected, TEXTURE_WIDTH, ARTIFACT_BAND_HEIGHT, row_pitch, band, inject && index == 0);
        if mismatched > 0 { return Some((*record, mismatched)); }
    }
    None
}

/// The one place a probe verdict moves a health counter, shared by the periodic
/// probe and the window-end probe so a corrupted band can never be counted
/// twice for one readback. Returns true when the verdict must stop the workload.
fn record_probe_verdict(health: &WorkloadHealth, mismatched: bool) -> bool {
    if !mismatched { return false; }
    health.record_artifact_mismatch();
    true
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

/// The probe residency contract this allocation actually runs under. Published
/// on the workload status so a report can say *how* the integrity probe proved
/// DRAM reach (four reserved targets, a two-submission lag, four bands per
/// check) instead of only how many checks landed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProbePlan {
    mode: &'static str,
    lag_submissions: u64,
    bands_per_check: usize,
    verification_targets: usize,
    /// Submissions in one full (target, band) cycle: every verification target
    /// gets every band position written once. A rung window that has not seen
    /// this many submissions has not exercised the whole memory path.
    cycle_submissions: u64,
    /// Completed readbacks needed to read every (target, band) pair once.
    cycle_checks: u64,
    /// `exact-alu` when this allocation built the integer compute oracle,
    /// `not-measured` otherwise. Published so a report never has to infer it
    /// from silence.
    compute_oracle: &'static str,
}

impl ProbePlan {
    fn of(texture_count: usize, compute_oracle: &'static str) -> Self {
        let verification_targets = verification_target_count(texture_count);
        let cycle_submissions = (ARTIFACT_BAND_POSITIONS * verification_targets) as u64;
        // Consecutive checks share bands: each reads the newest
        // PROBE_BANDS_PER_CHECK lagged records, so check N+1 overlaps N in
        // bands-1 records. After N checks the distinct pairs read is
        // bands + (N-1), not N*bands - 47 checks cover only ~50 pairs, not
        // the 188 a full cycle writes. One check per pair beyond the first
        // check's bands is the honest requirement.
        let cycle_checks = if cycle_submissions == 0 { 0 }
            else { cycle_submissions.saturating_sub(PROBE_BANDS_PER_CHECK as u64) + 1 };
        Self {
            mode: PROBE_MODE,
            lag_submissions: PROBE_LAG_SUBMISSIONS,
            bands_per_check: PROBE_BANDS_PER_CHECK,
            verification_targets,
            cycle_submissions,
            cycle_checks,
            compute_oracle,
        }
    }

    fn to_status(&self, status: &mut Value) {
        status["workloadProbeMode"] = json!(self.mode);
        status["workloadProbeLagSubmissions"] = json!(self.lag_submissions);
        status["workloadProbeBandsPerCheck"] = json!(self.bands_per_check);
        status["workloadProbeVerificationTargets"] = json!(self.verification_targets);
        status["workloadProbeCycleSubmissions"] = json!(self.cycle_submissions);
        status["workloadProbeCycleChecks"] = json!(self.cycle_checks);
        status["workloadProbeComputeOracle"] = json!(self.compute_oracle);
    }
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
    probe: ProbePlan,
    /// Submissions between probe readbacks for this run. Persisted with the
    /// report so a dead interval-1 window is diagnosable offline.
    probe_interval: u64,
    /// The unique (DRAM-comparable) rate this allocation's plan sizes for. The
    /// host load gate compares the window's measured unique rate to THIS, so
    /// the floor travels with the plan instead of pinning an absolute number.
    plan_unique_bytes_per_sec: f64,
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
    // An idle workload plans nothing, so it publishes a zero plan rate instead
    // of a number the load gate could read as "this window met its plan".
    status["workloadPlanUniqueBytesPerSec"] = json!(0);
    status["workloadSweepPasses"] = json!(0);
    status["workloadDramBytes"] = json!(0);
    status["workloadBandwidthBytesPerSec"] = json!(0);
    // The probe window is published even when idle: a run controller reads it
    // every tick and an absent key must never read as "a probe is wedged".
    status["workloadProbeInFlight"] = json!(false);
    status["workloadProbeWaitMs"] = json!(0);
    // The cadence and its worst observed wait travel with the readback window:
    // without them a dead run reads as "a probe that took 0 ms", and the
    // interval-1 stall that produced 52 W was invisible in the stored report.
    // An idle workload has run no cadence, so it publishes the default.
    status["workloadProbeInterval"] = json!(ARTIFACT_CHECK_INTERVAL);
    status["workloadProbeWaitMsMax"] = json!(0);
    // The probe residency contract is published even when idle: an absent key
    // must never read as "the probe is back to reading L2-resident bands".
    // An idle workload has measured no ALU, so it says so ("not-measured")
    // instead of defaulting to the strongest mode.
    ProbePlan::of(0, COMPUTE_ORACLE_NOT_MEASURED).to_status(&mut status);
    // Autonomous defaults are published even when idle (mode null, seed 1):
    // an absent key must never read as a segment that never existed.
    if let Some(fields) = WorkloadHealth::new().autonomous_status_fields().as_object() {
        for (key, value) in fields { status[key.clone()] = value.clone(); }
    }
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

#[cfg(test)]
pub(crate) fn test_curve_workload_status() -> Value {
    let health = Arc::new(WorkloadHealth::new());
    *health.curve_schedule.lock().unwrap() = Some((CurveSweepSchedule::for_window(30, 283), 30));
    health.current_level.store(1, Ordering::SeqCst);
    for (counter, value) in health.level_counts.iter().zip([2, 3, 4]) { counter.store(value, Ordering::SeqCst); }
    let active = ActiveWorkload {
        stop: Arc::new(AtomicBool::new(false)), handle: None, adapter_luid: "0:1".into(),
        tick: Arc::new(AtomicU64::new(3)), errors: Arc::new(AtomicU64::new(0)),
        draws: Arc::new(AtomicU64::new(6)), copies: Arc::new(AtomicU64::new(2)),
        frames: Arc::new(AtomicU64::new(2)), sweeps: Arc::new(AtomicU64::new(256)),
        bytes: Arc::new(AtomicU64::new(0)), bandwidth: Arc::new(AtomicU64::new(0)),
        unique: Arc::new(AtomicU64::new(0)), unique_bandwidth: Arc::new(AtomicU64::new(0)),
        health, last_error: Arc::new(Mutex::new(None)), allocation: json!({}),
        probe: ProbePlan::of(283, COMPUTE_ORACLE_MODE), probe_interval: 1,
        plan_unique_bytes_per_sec: TickWork::plan(283).plan_unique_bytes_per_sec(283),
    };
    active_workload_status(&active)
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
    // A probe readback no longer drains the queue: the copies are ordered, a
    // dedicated query is polled and only a completed slot is mapped. This
    // window is therefore the map itself (or an overdue readback, which reads
    // past the budget: the controller exempts a probe only while it is inside
    // one and must still abort once the wait passes it).
    status["workloadProbeInFlight"] = json!(active.health.probe_in_flight());
    status["workloadProbeWaitMs"] = json!(active.health.probe_wait_ms());
    // The run's own cadence and the longest probe observation it recorded.
    // This is what makes the interval-1 readback visible from `stability.json`
    // alone instead of only from a live status poll.
    status["workloadProbeInterval"] = json!(active.probe_interval);
    status["workloadProbeWaitMsMax"] = json!(active.health.probe_wait_ms_max());
    // Residency evidence: the lag and the reserved-target count are what make
    // the probe a DRAM read instead of an L2 hit, so they travel with the
    // coverage counters rather than living only in the source.
    active.probe.to_status(&mut status);
    // The first render-integrity failure's attribution, when one happened:
    // which half failed, the byte counts, and the band it came from.
    if let Some(failure) = active.health.artifact_failure() {
        status["workloadArtifactFailure"] = failure;
    }
    // The plan's own unique-bytes rate: the host load gate compares the
    // measured window to this, so an under-delivering ring fails a ratio of the
    // plan instead of an absolute number another allocation could also pass.
    status["workloadPlanUniqueBytesPerSec"] = json!(
        (active.plan_unique_bytes_per_sec * 1000.0).round() / 1000.0);
    // Autonomous segment fields (frozen names: mode, segmentIndex,
    // segmentElapsedMs, scheduleSeed, plus per-segment counters). For
    // soak/curve-sweep these carry the idle defaults (mode null).
    if let Some(fields) = active.health.autonomous_status_fields().as_object() {
        for (key, value) in fields { status[key.clone()] = value.clone(); }
    }
    status["workloadLevel"] = json!("h");
    if let Ok(guard) = active.health.curve_schedule.lock() {
        if let Some((schedule, duration)) = guard.as_ref() {
            let index = active.health.current_level.load(Ordering::SeqCst).min(2) as usize;
            status["workloadProfile"] = json!("curve-sweep");
            status["workloadLevel"] = json!(["h", "m", "l"][index]);
            status["workloadLevelTicks"] = json!({"h":active.health.level_counts[0].load(Ordering::SeqCst), "m":active.health.level_counts[1].load(Ordering::SeqCst), "l":active.health.level_counts[2].load(Ordering::SeqCst)});
            status["workloadCycleMs"] = json!(schedule.cycle_ms());
            status["workloadPlanIntensity"] = json!(schedule.intensity(*duration));
        }
    }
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
                        *error = Some(format!(
                            "stability workload did not stop within {} ms; the thread was detached",
                            WORKLOAD_STOP_DEADLINE.as_millis()));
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
            // Read the residency plan before the resources move into the submit
            // thread: the status must describe the allocation that is running.
            let probe = resources.probe_plan();
            let probe_interval = resources.probe_interval();
            // Read the allocation's plan rate before the resources move into the
            // submit thread: the status must describe the plan that runs.
            let plan_unique_bytes_per_sec = resources.plan_unique_bytes_per_sec();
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
                    let mut busy_since: Option<std::time::Instant> = None;
                    let started = std::time::Instant::now();
                    // Don't start the hang clock until the first successful
                    // submission: the initial ring fill is not evidence that a
                    // device stopped retiring work, so a cold start must never
                    // be reported as a hang.
                    let mut issued_once = false;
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
                                issued_once = true;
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
                            d3d::Submit::IdleGap(gap) => {
                                // Burst-gaming idle: sleep the seeded gap issuing
                                // nothing. The ring drains into the gap and the
                                // next burst refills it; no probe is issued.
                                thread::sleep(gap);
                            }
                            // The ring is full: every query slot is occupied, so
                            // this is delivery backpressure, not pacing. The
                            // queued submissions keep the engine busy while the
                            // thread sleeps the retry and feeds the hang clock.
                            d3d::Submit::Busy => {
                                // Device-removed is checked before the ring gate
                                // inside `submit`; `Busy` therefore means queued
                                // work that has not retired yet. Only a warmed
                                // pipeline can be judged as hung.
                                if !issued_once {
                                    thread::sleep(Duration::from_millis(BUSY_RETRY_MS));
                                    continue;
                                }
                                let since = *busy_since.get_or_insert_with(std::time::Instant::now);
                                if hang_deadline_exceeded(since.elapsed().as_millis() as f64) {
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
                                record_probe_verdict(&thread_health, true);
                                if let Ok(mut last_error) = thread_last_error.lock() {
                                    *last_error = Some("stability workload final integrity probe failed".into());
                                }
                            }
                            d3d::ArtifactCheck::DeviceRemoved(code) => {
                                thread_health.record_tdr();
                                thread_errors.fetch_add(1, Ordering::SeqCst);
                                if let Ok(mut last_error) = thread_last_error.lock() {
                                    *last_error = Some(format!(
                                        "D3D11 {} during the final integrity probe",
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
                health, last_error, allocation: allocation.clone(), probe, probe_interval,
                plan_unique_bytes_per_sec,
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
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_COMMAND_LIST_TYPE, D3D12_COMMAND_LIST_TYPE_COPY, D3D12_COMMAND_QUEUE_FLAGS,
        D3D12_COMMAND_QUEUE_FLAG_NONE, D3D12_RESOURCE_DIMENSION,
        D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_FLAGS, D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATE_COMMON, D3D12_TEXTURE_LAYOUT,
        D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_UINT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN,
        DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, DXGI_ERROR_NOT_FOUND,
    };

    // --- Pure D3D12 copy-engine model (no COM objects; testable with fakes) ---

    /// Committed 36 MiB copy buffers: two fixed sources and two fixed
    /// destinations. Separate from the D3D11 textures so the COPY queue owns
    /// its own buffers; the pool is 144 MiB total.
    pub(super) const COPY_POOL_BUFFERS: usize = 4;
    pub(super) const COPY_SOURCE_BUFFERS: [usize; 2] = [0, 1];
    pub(super) const COPY_DEST_BUFFERS: [usize; 2] = [2, 3];
    pub(super) const COPY_RING_DEPTH: usize = 4;
    pub(super) const COPY_POOL_BYTES: u64 = COPY_POOL_BUFFERS as u64 * TEXTURE_BYTES;
    pub(super) const COPY_UNIQUE_BYTES: u64 = 4 * TEXTURE_BYTES;

    /// Plain `D3D12_RESOURCE_DESC` buffer fields in struct order plus the
    /// initial state: (Dimension, Alignment, Width, Height, DepthOrArraySize,
    /// MipLevels, Format, SampleCount, SampleQuality, Layout, Flags,
    /// InitialState).
    pub(super) fn copy_buffer_desc_fields() -> (
        D3D12_RESOURCE_DIMENSION, u64, u64, u32, u16, u16, DXGI_FORMAT, u32, u32,
        D3D12_TEXTURE_LAYOUT, D3D12_RESOURCE_FLAGS, D3D12_RESOURCE_STATES,
    ) {
        (
            D3D12_RESOURCE_DIMENSION_BUFFER,
            0,
            TEXTURE_BYTES,
            1,
            1,
            1,
            DXGI_FORMAT_UNKNOWN,
            1,
            0,
            D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COMMON,
        )
    }

    /// Plain `D3D12_COMMAND_QUEUE_DESC` fields: (Type, Priority, Flags,
    /// NodeMask). The copy engine creates one COPY queue and no other type.
    pub(super) fn copy_queue_desc_fields() -> (
        D3D12_COMMAND_LIST_TYPE, i32, D3D12_COMMAND_QUEUE_FLAGS, u32,
    ) {
        (D3D12_COMMAND_LIST_TYPE_COPY, 0, D3D12_COMMAND_QUEUE_FLAG_NONE, 0)
    }

    /// True only when the autonomous schedule has a copy-engine segment.
    /// A subset, empty schedule, custom mode list or absent schedule never
    /// creates D3D12 objects.
    pub(super) fn copy_engine_required(autonomous: &Option<AutonomousSchedule>) -> bool {
        autonomous.as_ref().is_some_and(|schedule| schedule.segments().iter()
            .any(|segment| segment.mode == AutonomousMode::CopyEngine))
    }

    /// Whether the 144 MiB copy pool fits beside the soak allocation and stays
    /// within one sixteenth of the effective reported VRAM. An unknown total
    /// uses the same conservative 4 GiB assumption as the soak planner.
    pub(super) fn copy_pool_fits(total_bytes: u64) -> bool {
        let effective_total = if total_bytes == 0 { SOAK_VRAM_UNKNOWN_TOTAL_BYTES } else { total_bytes };
        let remaining = effective_total.saturating_sub(soak_vram_target_bytes(effective_total));
        COPY_POOL_BYTES <= remaining && COPY_POOL_BYTES <= effective_total / 16
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct CopyPair {
        pub source: usize,
        pub destination: usize,
    }

    /// Rotates the 64 full-buffer copies of one batch across the two fixed
    /// sources and two fixed destinations: every destination receives 32
    /// copies (16 from each source), sources and destinations are disjoint,
    /// and no copy ever has source == destination.
    pub(super) fn copy_pair_for(index: usize) -> CopyPair {
        let pairs = COPY_SOURCE_BUFFERS.len() * COPY_DEST_BUFFERS.len();
        let pair = index % pairs;
        CopyPair {
            source: COPY_SOURCE_BUFFERS[pair % COPY_SOURCE_BUFFERS.len()],
            destination: COPY_DEST_BUFFERS[pair / COPY_SOURCE_BUFFERS.len()],
        }
    }

    /// The copy-engine submission batch derived from the same TickWork the
    /// plan uses: copies, issued traffic (copy_dram_bytes) and the fixed
    /// four-buffer pool unique bytes.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct CopyBatch {
        pub copies: u64,
        pub issued_bytes: u64,
        pub unique_bytes: u64,
    }

    impl CopyBatch {
        pub(super) fn for_work(work: &TickWork, texture_count: usize, tick: u64) -> Self {
            Self {
                copies: work.copies as u64,
                issued_bytes: work.copy_dram_bytes(),
                unique_bytes: work.unique_dram_bytes(texture_count, tick),
            }
        }
    }

    /// Per-slot ledger of the D3D12 copy ring: the fence value that completes
    /// the batch and the bytes/copies it carries.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct CopySlotRecord {
        pub fence_value: u64,
        pub issued_bytes: u64,
        pub unique_bytes: u64,
        pub copies: u64,
    }

    /// Pure four-deep copy ring. Fence values strictly increase; a completed
    /// fence retires only the oldest contiguous slots and moves their ledger
    /// into the retired totals; the ring never blocks.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct CopyRing {
        slots: [Option<CopySlotRecord>; COPY_RING_DEPTH],
        head: usize,
        len: usize,
        next_fence_value: u64,
        retired_issued_bytes: u64,
        retired_unique_bytes: u64,
        retired_copies: u64,
    }

    impl CopyRing {
        pub(super) fn new() -> Self {
            Self {
                slots: [None; COPY_RING_DEPTH],
                head: 0,
                len: 0,
                next_fence_value: 1,
                retired_issued_bytes: 0,
                retired_unique_bytes: 0,
                retired_copies: 0,
            }
        }

        pub(super) fn depth(&self) -> usize { self.len }
        pub(super) fn is_full(&self) -> bool { self.len >= COPY_RING_DEPTH }
        pub(super) fn next_fence_value(&self) -> u64 { self.next_fence_value }

        pub(super) fn next_slot(&self) -> Option<usize> {
            (!self.is_full()).then(|| (self.head + self.len) % COPY_RING_DEPTH)
        }

        pub(super) fn oldest(&self) -> Option<CopySlotRecord> {
            (self.len > 0).then(|| self.slots[self.head]).flatten()
        }

        /// Adds a slot with the ring's next fence value. Refuses a full ring
        /// or a value that would not strictly increase the fence sequence.
        pub(super) fn push(&mut self, slot: usize, fence_value: u64,
            issued_bytes: u64, unique_bytes: u64, copies: u64,
        ) -> bool {
            if self.is_full() || slot >= COPY_RING_DEPTH || fence_value != self.next_fence_value {
                return false;
            }
            let index = (self.head + self.len) % COPY_RING_DEPTH;
            if index != slot { return false; }
            self.slots[index] = Some(CopySlotRecord {
                fence_value, issued_bytes, unique_bytes, copies,
            });
            self.next_fence_value = self.next_fence_value.saturating_add(1);
            self.len += 1;
            true
        }

        /// Retires every oldest slot whose fence has completed. Returns the
        /// number retired; bytes move to the retired counters only here.
        /// `u64::MAX` is D3D12's device-loss sentinel from `GetCompletedValue`,
        /// never a completion, so it retires nothing.
        pub(super) fn retire_through(&mut self, completed_fence_value: u64) -> usize {
            if completed_fence_value == u64::MAX { return 0; }
            let mut retired = 0;
            while self.len > 0 {
                let Some(slot) = self.slots[self.head] else { break; };
                if slot.fence_value > completed_fence_value { break; }
                self.slots[self.head] = None;
                self.retired_issued_bytes = self.retired_issued_bytes.saturating_add(slot.issued_bytes);
                self.retired_unique_bytes = self.retired_unique_bytes.saturating_add(slot.unique_bytes);
                self.retired_copies = self.retired_copies.saturating_add(slot.copies);
                self.head = (self.head + 1) % COPY_RING_DEPTH;
                self.len -= 1;
                retired += 1;
            }
            retired
        }

        pub(super) fn retired_issued_bytes(&self) -> u64 { self.retired_issued_bytes }
        pub(super) fn retired_unique_bytes(&self) -> u64 { self.retired_unique_bytes }
        pub(super) fn retired_copies(&self) -> u64 { self.retired_copies }
    }

    /// D3D12 copy engine for the autonomous copy-engine segment. One COPY
    /// command queue on the same selected adapter, four committed DEFAULT
    /// buffers (two fixed sources, two fixed destinations), four allocators
    /// and closed command lists, one fence. RAII drains a signaled fence for
    /// at most `COPY_ENGINE_TEARDOWN_WAIT_MS` and releases dependents before
    /// the device; it never waits unbounded.
    pub(super) mod d3d12_copy {
        use super::{
            copy_buffer_desc_fields, copy_pair_for, copy_queue_desc_fields, CopyBatch, CopyRing,
            COPY_POOL_BUFFERS, COPY_RING_DEPTH,
        };
        use super::Submit;
        use super::super::{is_device_removed_code, DXGI_ERROR_DEVICE_REMOVED_CODE, TEXTURE_BYTES};
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12CreateDevice, D3D12_COMMAND_LIST_TYPE_COPY, D3D12_COMMAND_QUEUE_DESC,
            D3D12_CPU_PAGE_PROPERTY_UNKNOWN, D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE,
            D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_MEMORY_POOL_UNKNOWN,
            D3D12_RESOURCE_DESC, ID3D12CommandAllocator, ID3D12CommandList, ID3D12CommandQueue,
            ID3D12Device, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12PipelineState,
            ID3D12Resource,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        use windows::Win32::Graphics::Dxgi::IDXGIAdapter1;

        const E_INVALIDARG_CODE: u32 = 0x8007_0057;
        /// Fixed upper bound on the copy-engine teardown fence wait. It must
        /// stay well inside `WORKLOAD_STOP_DEADLINE` so releasing the engine
        /// cannot hold the submit thread past the stop join deadline.
        pub(super) const COPY_ENGINE_TEARDOWN_WAIT_MS: u32 = 500;

        /// Highest fence value successfully signaled. `u64::MAX` is the
        /// D3D12 device-loss sentinel and is never a drain target.
        fn note_signaled_fence(current: Option<u64>, fence_value: u64) -> Option<u64> {
            if fence_value == u64::MAX { return current; }
            Some(current.map_or(fence_value, |value| value.max(fence_value)))
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum TeardownWait {
            Skip,
            Wait { fence_value: u64, timeout_ms: u32 },
        }

        /// Chooses whether teardown may wait on the copy fence: only when a
        /// fence value was successfully signaled and the device is still alive.
        fn teardown_wait_plan(device_removed: bool, last_signaled_fence: Option<u64>) -> TeardownWait {
            if device_removed { return TeardownWait::Skip; }
            match last_signaled_fence {
                Some(fence_value) if fence_value != u64::MAX => TeardownWait::Wait {
                    fence_value,
                    timeout_ms: COPY_ENGINE_TEARDOWN_WAIT_MS,
                },
                _ => TeardownWait::Skip,
            }
        }

        /// Ordered-release seam for the copy-engine COM objects. The real
        /// implementation releases the D3D12 interfaces in dependency order;
        /// tests use a fake and never create a device.
        trait CopyTeardownOps {
            fn device_removed(&mut self) -> bool;
            fn wait_for_fence(&mut self, fence_value: u64, timeout_ms: u32) -> bool;
            fn release_lists(&mut self);
            fn release_allocators(&mut self);
            fn release_buffers(&mut self);
            fn release_fence(&mut self);
            fn release_queue(&mut self);
            fn release_device(&mut self);
        }

        /// Bounded drain then dependency-ordered release. The wait is skipped
        /// with no signaled fence or after device removal; dependents (lists,
        /// allocators, buffers, fence, queue) are always released before the
        /// device because D3D12 does not keep queued resources alive.
        fn teardown_copy_engine<O: CopyTeardownOps>(
            ops: &mut O,
            last_signaled_fence: Option<u64>,
        ) {
            if let TeardownWait::Wait { fence_value, timeout_ms } =
                teardown_wait_plan(ops.device_removed(), last_signaled_fence)
            {
                let _ = ops.wait_for_fence(fence_value, timeout_ms);
            }
            ops.release_lists();
            ops.release_allocators();
            ops.release_buffers();
            ops.release_fence();
            ops.release_queue();
            ops.release_device();
        }

        /// Cumulative issued accounting of the copy engine. The ring owns the
        /// per-slot ledger; the retirable totals live in the ring too.
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub(super) struct CopySubmitState {
            pub ring: CopyRing,
            pub issued_copies: u64,
            pub issued_bytes: u64,
            pub issued_unique_bytes: u64,
            /// Highest fence value the queue successfully signaled. Retained
            /// across the post-signal health check and ring push so teardown
            /// drains a signaled-but-failed submission too.
            pub last_signaled_fence: Option<u64>,
        }

        impl CopySubmitState {
            pub(super) fn new() -> Self {
                Self {
                    ring: CopyRing::new(),
                    issued_copies: 0,
                    issued_bytes: 0,
                    issued_unique_bytes: 0,
                    last_signaled_fence: None,
                }
            }

            fn note_signaled_fence(&mut self, fence_value: u64) {
                self.last_signaled_fence =
                    note_signaled_fence(self.last_signaled_fence, fence_value);
            }

            pub(super) fn retired_totals(&self) -> (u64, u64) {
                (self.ring.retired_issued_bytes(), self.ring.retired_unique_bytes())
            }
        }

        /// The submit handshake seam. The real implementation forwards to the
        /// D3D12 COM objects; tests use a fake and never create a device.
        pub(super) trait CopySubmitOps {
            fn completed_fence_value(&mut self) -> u64;
            fn reset_allocator(&mut self, slot: usize) -> Result<(), u32>;
            fn reset_command_list(&mut self, slot: usize) -> Result<(), u32>;
            fn record_copies(&mut self, slot: usize, copies: usize);
            fn close_command_list(&mut self, slot: usize) -> Result<(), u32>;
            fn execute_command_list(&mut self, slot: usize);
            fn signal_fence(&mut self, slot: usize, fence_value: u64) -> Result<(), u32>;
            fn device_removed_reason(&mut self) -> Result<(), u32>;
        }

        fn copy_engine_failure(action: &str, code: u32) -> Submit {
            if is_device_removed_code(code) {
                Submit::DeviceRemoved(code)
            } else {
                Submit::Failed(format!("D3D12 copy engine {action} failed (0x{code:08x})"))
            }
        }

        /// A `GetCompletedValue()` of `u64::MAX` means the D3D12 device is
        /// removed, not that every slot completed: treat it as device loss and
        /// leave the ring and counters untouched.
        fn fence_sentinel_device_removed<O: CopySubmitOps>(ops: &mut O) -> Submit {
            let code = match ops.device_removed_reason() {
                Err(code) if is_device_removed_code(code) => code,
                _ => DXGI_ERROR_DEVICE_REMOVED_CODE,
            };
            Submit::DeviceRemoved(code)
        }

        /// One copy batch handshake. Retires completed ring slots, refuses
        /// Busy when the ring is full with an incomplete oldest slot (never
        /// blocks), then resets the slot's allocator/list, records the copies,
        /// closes, executes, signals the fence and checks the device. A fence
        /// sentinel from a removed device is device loss before any retire.
        /// Issued counters and the ring advance only after the whole handshake
        /// succeeds with a healthy device.
        pub(super) fn submit_copy_batch<O: CopySubmitOps>(
            state: &mut CopySubmitState,
            ops: &mut O,
            batch: CopyBatch,
        ) -> Submit {
            let completed = ops.completed_fence_value();
            if completed == u64::MAX {
                return fence_sentinel_device_removed(ops);
            }
            state.ring.retire_through(completed);
            if state.ring.is_full() {
                return Submit::Busy;
            }
            let Some(slot) = state.ring.next_slot() else { return Submit::Busy; };
            let fence_value = state.ring.next_fence_value();
            if let Err(code) = ops.reset_allocator(slot) {
                return copy_engine_failure("command allocator reset", code);
            }
            if let Err(code) = ops.reset_command_list(slot) {
                return copy_engine_failure("command list reset", code);
            }
            ops.record_copies(slot, batch.copies as usize);
            if let Err(code) = ops.close_command_list(slot) {
                return copy_engine_failure("command list close", code);
            }
            ops.execute_command_list(slot);
            if let Err(code) = ops.signal_fence(slot, fence_value) {
                return copy_engine_failure("fence signal", code);
            }
            state.note_signaled_fence(fence_value);
            if let Err(code) = ops.device_removed_reason() {
                return copy_engine_failure("device health check", code);
            }
            if !state.ring.push(slot, fence_value, batch.issued_bytes, batch.unique_bytes, batch.copies) {
                return Submit::Failed("D3D12 copy engine ring rejected a non-monotonic slot".into());
            }
            state.issued_copies = state.issued_copies.saturating_add(batch.copies);
            state.issued_bytes = state.issued_bytes.saturating_add(batch.issued_bytes);
            state.issued_unique_bytes = state.issued_unique_bytes.saturating_add(batch.unique_bytes);
            Submit::Submitted
        }

        struct CopyEngineCom {
            device: Option<ID3D12Device>,
            queue: Option<ID3D12CommandQueue>,
            buffers: Vec<ID3D12Resource>,
            allocators: Vec<ID3D12CommandAllocator>,
            lists: Vec<ID3D12GraphicsCommandList>,
            fence: Option<ID3D12Fence>,
        }

        /// Waits for `fence_value` with a private event, bounded by
        /// `timeout_ms`. Used only by teardown; a failure or timeout just lets
        /// the dependency-ordered release proceed.
        fn wait_for_fence_bounded(fence: &ID3D12Fence, fence_value: u64, timeout_ms: u32) -> bool {
            use windows::Win32::Foundation::HANDLE;
            use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
            use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
            if fence_value == u64::MAX { return false; }
            let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if event.is_null() { return false; }
            let set = unsafe { fence.SetEventOnCompletion(fence_value, HANDLE(event)) }.is_ok();
            let completed = set
                && unsafe { WaitForSingleObject(event, timeout_ms) } == WAIT_OBJECT_0;
            unsafe { let _ = CloseHandle(event); }
            completed
        }

        impl CopySubmitOps for CopyEngineCom {
            fn completed_fence_value(&mut self) -> u64 {
                match self.fence.as_ref() {
                    Some(fence) => unsafe { fence.GetCompletedValue() },
                    None => u64::MAX,
                }
            }

            fn reset_allocator(&mut self, slot: usize) -> Result<(), u32> {
                let Some(allocator) = self.allocators.get(slot) else { return Err(E_INVALIDARG_CODE); };
                unsafe { allocator.Reset() }.map_err(|error| error.code().0 as u32)
            }

            fn reset_command_list(&mut self, slot: usize) -> Result<(), u32> {
                let Some(list) = self.lists.get(slot) else { return Err(E_INVALIDARG_CODE); };
                let Some(allocator) = self.allocators.get(slot) else { return Err(E_INVALIDARG_CODE); };
                unsafe { list.Reset(allocator, None::<&ID3D12PipelineState>) }
                    .map_err(|error| error.code().0 as u32)
            }

            fn record_copies(&mut self, slot: usize, copies: usize) {
                let Some(list) = self.lists.get(slot) else { return; };
                for index in 0..copies {
                    let pair = copy_pair_for(index);
                    let (Some(source), Some(destination)) =
                        (self.buffers.get(pair.source), self.buffers.get(pair.destination)) else {
                        continue;
                    };
                    unsafe { list.CopyBufferRegion(destination, 0, source, 0, TEXTURE_BYTES); }
                }
            }

            fn close_command_list(&mut self, slot: usize) -> Result<(), u32> {
                let Some(list) = self.lists.get(slot) else { return Err(E_INVALIDARG_CODE); };
                unsafe { list.Close() }.map_err(|error| error.code().0 as u32)
            }

            fn execute_command_list(&mut self, slot: usize) {
                let Some(queue) = self.queue.as_ref() else { return; };
                let Some(list) = self.lists.get(slot).cloned() else { return; };
                let list: ID3D12CommandList = list.into();
                let lists = [Some(list)];
                unsafe { queue.ExecuteCommandLists(&lists); }
            }

            fn signal_fence(&mut self, _slot: usize, fence_value: u64) -> Result<(), u32> {
                let Some(queue) = self.queue.as_ref() else { return Err(E_INVALIDARG_CODE); };
                let Some(fence) = self.fence.as_ref() else { return Err(E_INVALIDARG_CODE); };
                unsafe { queue.Signal(fence, fence_value) }
                    .map_err(|error| error.code().0 as u32)
            }

            fn device_removed_reason(&mut self) -> Result<(), u32> {
                let Some(device) = self.device.as_ref() else {
                    return Err(DXGI_ERROR_DEVICE_REMOVED_CODE);
                };
                unsafe { device.GetDeviceRemovedReason() }
                    .map_err(|error| error.code().0 as u32)
            }
        }

        impl CopyTeardownOps for CopyEngineCom {
            fn device_removed(&mut self) -> bool {
                match self.device.as_ref() {
                    Some(device) => unsafe { device.GetDeviceRemovedReason() }.is_err(),
                    None => true,
                }
            }

            fn wait_for_fence(&mut self, fence_value: u64, timeout_ms: u32) -> bool {
                let Some(fence) = self.fence.as_ref() else { return false; };
                wait_for_fence_bounded(fence, fence_value, timeout_ms)
            }

            fn release_lists(&mut self) { self.lists.clear(); }
            fn release_allocators(&mut self) { self.allocators.clear(); }
            fn release_buffers(&mut self) { self.buffers.clear(); }
            fn release_fence(&mut self) { self.fence = None; }
            fn release_queue(&mut self) { self.queue = None; }
            fn release_device(&mut self) { self.device = None; }
        }

        pub(super) struct CopyEngine {
            com: CopyEngineCom,
            state: CopySubmitState,
        }

        impl Drop for CopyEngine {
            fn drop(&mut self) {
                teardown_copy_engine(&mut self.com, self.state.last_signaled_fence);
            }
        }

        impl CopyEngine {
            /// Builds the D3D12 copy engine on the same selected adapter as
            /// the D3D11 workload. Every error fails the workload start with
            /// a clear D3D12 copy-engine reason; there is no fallback.
            pub(super) fn new(adapter: &IDXGIAdapter1) -> Result<Self, String> {
                let mut device: Option<ID3D12Device> = None;
                unsafe { D3D12CreateDevice(adapter, D3D_FEATURE_LEVEL_11_0, &mut device) }
                    .map_err(|error| format!(
                        "D3D12 copy-engine device creation failed (0x{:08x})",
                        error.code().0 as u32))?;
                let device = device.ok_or("D3D12 copy-engine device creation returned no device")?;

                let (queue_type, priority, flags, node_mask) = copy_queue_desc_fields();
                let queue_desc = D3D12_COMMAND_QUEUE_DESC {
                    Type: queue_type,
                    Priority: priority,
                    Flags: flags,
                    NodeMask: node_mask,
                };
                let queue: ID3D12CommandQueue = unsafe { device.CreateCommandQueue(&queue_desc) }
                    .map_err(|error| format!(
                        "D3D12 copy-engine command queue creation failed (0x{:08x})",
                        error.code().0 as u32))?;

                let (dimension, alignment, width, height, depth_array, mip_levels,
                    format, sample_count, sample_quality, layout, resource_flags,
                    initial_state) = copy_buffer_desc_fields();
                let resource_desc = D3D12_RESOURCE_DESC {
                    Dimension: dimension,
                    Alignment: alignment,
                    Width: width,
                    Height: height,
                    DepthOrArraySize: depth_array,
                    MipLevels: mip_levels,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: sample_count, Quality: sample_quality },
                    Layout: layout,
                    Flags: resource_flags,
                };
                let heap = D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_DEFAULT,
                    CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
                    MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
                    CreationNodeMask: 0,
                    VisibleNodeMask: 0,
                };
                let mut buffers = Vec::with_capacity(COPY_POOL_BUFFERS);
                for _ in 0..COPY_POOL_BUFFERS {
                    let mut resource: Option<ID3D12Resource> = None;
                    unsafe {
                        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE,
                            &resource_desc, initial_state, None, &mut resource)
                    }.map_err(|error| format!(
                        "D3D12 copy-engine buffer creation failed (0x{:08x})",
                        error.code().0 as u32))?;
                    buffers.push(resource.ok_or(
                        "D3D12 copy-engine buffer creation returned no buffer")?);
                }

                let mut allocators = Vec::with_capacity(COPY_RING_DEPTH);
                for _ in 0..COPY_RING_DEPTH {
                    let allocator: ID3D12CommandAllocator =
                        unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY) }
                        .map_err(|error| format!(
                            "D3D12 copy-engine command allocator creation failed (0x{:08x})",
                            error.code().0 as u32))?;
                    allocators.push(allocator);
                }
                let mut lists = Vec::with_capacity(COPY_RING_DEPTH);
                for allocator in &allocators {
                    let list: ID3D12GraphicsCommandList = unsafe {
                        device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, allocator,
                            None::<&ID3D12PipelineState>)
                    }.map_err(|error| format!(
                        "D3D12 copy-engine command list creation failed (0x{:08x})",
                        error.code().0 as u32))?;
                    unsafe { list.Close() }.map_err(|error| format!(
                        "D3D12 copy-engine command list close failed (0x{:08x})",
                        error.code().0 as u32))?;
                    lists.push(list);
                }

                let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
                    .map_err(|error| format!(
                        "D3D12 copy-engine fence creation failed (0x{:08x})",
                        error.code().0 as u32))?;
                unsafe { device.GetDeviceRemovedReason() }.map_err(|error| format!(
                    "D3D12 copy-engine device health check failed (0x{:08x})",
                    error.code().0 as u32))?;

                Ok(Self {
                    com: CopyEngineCom {
                        device: Some(device),
                        queue: Some(queue),
                        buffers,
                        allocators,
                        lists,
                        fence: Some(fence),
                    },
                    state: CopySubmitState::new(),
                })
            }

            pub(super) fn submit(&mut self, batch: CopyBatch) -> Submit {
                submit_copy_batch(&mut self.state, &mut self.com, batch)
            }

            pub(super) fn device_health(&self) -> Result<(), u32> {
                match self.com.device.as_ref() {
                    Some(device) => unsafe { device.GetDeviceRemovedReason() }
                        .map_err(|error| error.code().0 as u32),
                    None => Err(DXGI_ERROR_DEVICE_REMOVED_CODE),
                }
            }

            pub(super) fn retired_totals(&self) -> (u64, u64) {
                self.state.retired_totals()
            }
        }
        #[cfg(test)]
        mod tests {
            use super::*;
            use super::super::super::{
                DXGI_ERROR_DEVICE_REMOVED_CODE, DXGI_ERROR_DRIVER_INTERNAL_ERROR_CODE,
                WORKLOAD_STOP_DEADLINE,
            };
            use std::time::Duration;

            #[derive(Default)]
            struct FakeOps {
                completed: u64,
                reset_allocator_calls: usize,
                reset_allocator_err: Option<u32>,
                reset_list_calls: usize,
                reset_list_err: Option<u32>,
                recorded_calls: usize,
                recorded_copies: usize,
                close_calls: usize,
                close_err: Option<u32>,
                execute_calls: usize,
                last_executed_slot: Option<usize>,
                signal_calls: usize,
                signal_err: Option<u32>,
                last_signal: Option<(usize, u64)>,
                device_check_calls: usize,
                device_removed_err: Option<u32>,
            }

            impl CopySubmitOps for FakeOps {
                fn completed_fence_value(&mut self) -> u64 { self.completed }
                fn reset_allocator(&mut self, _slot: usize) -> Result<(), u32> {
                    self.reset_allocator_calls += 1;
                    match self.reset_allocator_err { Some(code) => Err(code), None => Ok(()) }
                }
                fn reset_command_list(&mut self, _slot: usize) -> Result<(), u32> {
                    self.reset_list_calls += 1;
                    match self.reset_list_err { Some(code) => Err(code), None => Ok(()) }
                }
                fn record_copies(&mut self, _slot: usize, copies: usize) {
                    self.recorded_calls += 1;
                    self.recorded_copies += copies;
                }
                fn close_command_list(&mut self, _slot: usize) -> Result<(), u32> {
                    self.close_calls += 1;
                    match self.close_err { Some(code) => Err(code), None => Ok(()) }
                }
                fn execute_command_list(&mut self, slot: usize) {
                    self.execute_calls += 1;
                    self.last_executed_slot = Some(slot);
                }
                fn signal_fence(&mut self, slot: usize, fence_value: u64) -> Result<(), u32> {
                    self.signal_calls += 1;
                    self.last_signal = Some((slot, fence_value));
                    match self.signal_err { Some(code) => Err(code), None => Ok(()) }
                }
                fn device_removed_reason(&mut self) -> Result<(), u32> {
                    self.device_check_calls += 1;
                    match self.device_removed_err { Some(code) => Err(code), None => Ok(()) }
                }
            }

            fn batch(copies: u64) -> CopyBatch {
                CopyBatch {
                    copies,
                    issued_bytes: copies * TEXTURE_BYTES * 2,
                    unique_bytes: 4 * TEXTURE_BYTES,
                }
            }

            #[test]
            fn copy_handshake_success_advances_counters_and_busy_full_never_blocks() {
                let b = batch(64);
                let mut state = CopySubmitState::new();
                let mut ops = FakeOps::default();
                assert!(matches!(submit_copy_batch(&mut state, &mut ops, b), Submit::Submitted));
                assert_eq!(state.issued_copies, 64);
                assert_eq!(state.issued_bytes, 64 * TEXTURE_BYTES * 2);
                assert_eq!(state.issued_unique_bytes, 4 * TEXTURE_BYTES);
                assert_eq!(state.ring.depth(), 1);
                assert_eq!(state.ring.next_fence_value(), 2);
                assert_eq!((ops.reset_allocator_calls, ops.reset_list_calls, ops.close_calls,
                    ops.execute_calls, ops.signal_calls, ops.device_check_calls), (1, 1, 1, 1, 1, 1));
                assert_eq!(ops.recorded_copies, 64);
                assert_eq!(ops.last_executed_slot, Some(0));
                assert_eq!(ops.last_signal, Some((0, 1)));

                for _ in 1..COPY_RING_DEPTH {
                    assert!(matches!(submit_copy_batch(&mut state, &mut ops, b), Submit::Submitted));
                }
                assert_eq!(state.ring.depth(), COPY_RING_DEPTH);
                assert_eq!(state.ring.next_fence_value(), 5);
                assert_eq!(state.issued_copies, 4 * 64);

                let calls_before = (ops.reset_allocator_calls, ops.recorded_calls,
                    ops.execute_calls, ops.signal_calls);
                let issued_before = (state.issued_copies, state.issued_bytes, state.issued_unique_bytes);
                let busy = submit_copy_batch(&mut state, &mut ops, b);
                assert!(matches!(busy, Submit::Busy), "full ring with incomplete oldest is Busy");
                assert_eq!(state.ring.depth(), COPY_RING_DEPTH);
                assert_eq!((state.issued_copies, state.issued_bytes, state.issued_unique_bytes), issued_before);
                assert_eq!((ops.reset_allocator_calls, ops.recorded_calls,
                    ops.execute_calls, ops.signal_calls), calls_before,
                    "Busy must not touch any command object");
            }

            #[test]
            fn copy_handshake_retirement_moves_bytes_to_retired_before_reusing_the_slot() {
                let b = batch(64);
                let mut state = CopySubmitState::new();
                let mut ops = FakeOps::default();
                for _ in 0..COPY_RING_DEPTH {
                    assert!(matches!(submit_copy_batch(&mut state, &mut ops, b), Submit::Submitted));
                }
                assert_eq!(state.ring.retired_issued_bytes(), 0);
                assert_eq!(state.ring.retired_unique_bytes(), 0);
                ops.completed = 1;
                assert!(matches!(submit_copy_batch(&mut state, &mut ops, b), Submit::Submitted));
                assert_eq!(state.ring.depth(), COPY_RING_DEPTH, "one retired then reused");
                assert_eq!(state.ring.retired_issued_bytes(), b.issued_bytes);
                assert_eq!(state.ring.retired_unique_bytes(), b.unique_bytes);
                assert_eq!(state.ring.retired_copies(), b.copies);
                assert_eq!(state.ring.next_fence_value(), 6);
                assert_eq!(ops.last_signal, Some((0, 5)), "slot 0 reused with the next fence");
                ops.completed = 2;
                assert!(matches!(submit_copy_batch(&mut state, &mut ops, b), Submit::Submitted));
                assert_eq!(state.ring.retired_issued_bytes(), 2 * b.issued_bytes);
                assert_eq!(state.ring.retired_unique_bytes(), 2 * b.unique_bytes);
                assert_eq!(state.ring.retired_copies(), 2 * b.copies);
                assert_eq!(ops.last_signal, Some((1, 6)));
            }

            #[test]
            fn copy_handshake_failures_and_device_loss_advance_nothing() {
                let b = batch(64);
                for device_removed in [false, true] {
                    for (stage, code) in [
                        ("allocator reset", if device_removed { 0x887a_0005u32 } else { 0x8000_4005u32 }),
                        ("command list reset", if device_removed { 0x887a_0006 } else { 0x8000_4005 }),
                        ("command list close", if device_removed { 0x887a_0007 } else { 0x8000_4005 }),
                        ("fence signal", if device_removed { 0x887a_0005 } else { 0x8000_4005 }),
                        ("device health check", if device_removed { 0x887a_0020 } else { 0x8000_4005 }),
                    ] {
                        let mut state = CopySubmitState::new();
                        let mut ops = FakeOps::default();
                        match stage {
                            "allocator reset" => ops.reset_allocator_err = Some(code),
                            "command list reset" => ops.reset_list_err = Some(code),
                            "command list close" => ops.close_err = Some(code),
                            "fence signal" => ops.signal_err = Some(code),
                            _ => ops.device_removed_err = Some(code),
                        }
                        let outcome = submit_copy_batch(&mut state, &mut ops, b);
                        if device_removed {
                            assert!(matches!(outcome, Submit::DeviceRemoved(reported) if reported == code),
                                "{stage} device-loss code must map to DeviceRemoved");
                        } else {
                            match outcome {
                                Submit::Failed(detail) => assert!(
                                    detail.starts_with("D3D12 copy engine") && detail.contains(stage),
                                    "{stage}: {detail}"),
                                _ => panic!("{stage} must fail, not complete"),
                            }
                        }
                        assert_eq!((state.issued_copies, state.issued_bytes, state.issued_unique_bytes),
                            (0, 0, 0), "{stage}");
                        assert_eq!(state.ring.depth(), 0, "{stage}");
                        assert_eq!(state.ring.retired_issued_bytes(), 0, "{stage}");
                        assert_eq!(state.ring.retired_unique_bytes(), 0, "{stage}");
                        assert_eq!(ops.device_check_calls,
                            usize::from(stage == "device health check"), "{stage}");
                    }
                }
            }

            #[test]
            fn last_signaled_fence_keeps_the_highest_signaled_value_and_ignores_sentinel() {
                assert_eq!(note_signaled_fence(None, 1), Some(1));
                assert_eq!(note_signaled_fence(Some(4), 3), Some(4), "never regress");
                assert_eq!(note_signaled_fence(Some(4), 5), Some(5), "later higher wins");
                assert_eq!(note_signaled_fence(Some(5), u64::MAX), Some(5),
                    "the device-loss sentinel is not a signal");
                assert_eq!(note_signaled_fence(None, u64::MAX), None);
            }

            #[test]
            fn signaled_fence_is_tracked_before_health_check_but_failed_signal_is_not() {
                let b = batch(64);
                let mut state = CopySubmitState::new();
                let mut ops = FakeOps::default();
                ops.signal_err = Some(0x8000_4005);
                assert!(matches!(submit_copy_batch(&mut state, &mut ops, b), Submit::Failed(_)));
                assert_eq!(state.last_signaled_fence, None,
                    "a failed fence signal is not something teardown can wait for");

                let mut state = CopySubmitState::new();
                let mut ops = FakeOps::default();
                ops.device_removed_err = Some(DXGI_ERROR_DRIVER_INTERNAL_ERROR_CODE);
                let outcome = submit_copy_batch(&mut state, &mut ops, b);
                assert!(matches!(outcome, Submit::DeviceRemoved(code)
                    if code == DXGI_ERROR_DRIVER_INTERNAL_ERROR_CODE));
                assert_eq!(state.last_signaled_fence, Some(1),
                    "signal-before-health-failure still needs teardown drain");
                assert_eq!(state.ring.depth(), 0);
                assert_eq!((state.issued_copies, state.issued_bytes, state.issued_unique_bytes),
                    (0, 0, 0));
                assert_eq!(state.ring.retired_issued_bytes(), 0);
                assert_eq!(state.ring.retired_unique_bytes(), 0);
            }

            #[test]
            fn completed_fence_sentinel_is_device_loss_and_retires_nothing() {
                let b = batch(64);
                for (reason, expected_code) in [
                    (None, DXGI_ERROR_DEVICE_REMOVED_CODE),
                    (Some(DXGI_ERROR_DRIVER_INTERNAL_ERROR_CODE),
                        DXGI_ERROR_DRIVER_INTERNAL_ERROR_CODE),
                ] {
                    let mut state = CopySubmitState::new();
                    let mut ops = FakeOps::default();
                    for _ in 0..2 {
                        assert!(matches!(submit_copy_batch(&mut state, &mut ops, b), Submit::Submitted));
                    }
                    let depth_before = state.ring.depth();
                    let next_before = state.ring.next_fence_value();
                    let issued_before = (state.issued_copies, state.issued_bytes,
                        state.issued_unique_bytes);
                    let retired_before = (state.ring.retired_issued_bytes(),
                        state.ring.retired_unique_bytes(), state.ring.retired_copies());
                    let signaled_before = state.last_signaled_fence;
                    let calls_before = (ops.reset_allocator_calls, ops.recorded_calls,
                        ops.execute_calls, ops.signal_calls);
                    let checks_before = ops.device_check_calls;

                    ops.completed = u64::MAX;
                    ops.device_removed_err = reason;
                    let outcome = submit_copy_batch(&mut state, &mut ops, b);
                    assert!(matches!(outcome, Submit::DeviceRemoved(code) if code == expected_code),
                        "sentinel must fail closed as DeviceRemoved");

                    assert_eq!(state.ring.depth(), depth_before, "no slot retired or pushed");
                    assert_eq!(state.ring.next_fence_value(), next_before);
                    assert_eq!((state.issued_copies, state.issued_bytes, state.issued_unique_bytes),
                        issued_before);
                    assert_eq!((state.ring.retired_issued_bytes(), state.ring.retired_unique_bytes(),
                        state.ring.retired_copies()), retired_before);
                    assert_eq!(state.last_signaled_fence, signaled_before);
                    assert_eq!((ops.reset_allocator_calls, ops.recorded_calls,
                        ops.execute_calls, ops.signal_calls), calls_before,
                        "sentinel device loss must not touch any command object");
                    assert_eq!(ops.device_check_calls, checks_before + 1,
                        "sentinel asks the device for its removal reason once");

                    assert_eq!(state.ring.retire_through(u64::MAX), 0,
                        "the retire path also refuses the sentinel");
                    assert_eq!(state.ring.depth(), depth_before);
                }
            }

            #[derive(Default)]
            struct FakeTeardownOps {
                device_removed: bool,
                wait_calls: Vec<(u64, u32)>,
                release_calls: Vec<&'static str>,
            }

            impl CopyTeardownOps for FakeTeardownOps {
                fn device_removed(&mut self) -> bool { self.device_removed }
                fn wait_for_fence(&mut self, fence_value: u64, timeout_ms: u32) -> bool {
                    self.wait_calls.push((fence_value, timeout_ms));
                    true
                }
                fn release_lists(&mut self) { self.release_calls.push("lists"); }
                fn release_allocators(&mut self) { self.release_calls.push("allocators"); }
                fn release_buffers(&mut self) { self.release_calls.push("buffers"); }
                fn release_fence(&mut self) { self.release_calls.push("fence"); }
                fn release_queue(&mut self) { self.release_calls.push("queue"); }
                fn release_device(&mut self) { self.release_calls.push("device"); }
            }

            const RELEASE_ORDER: &[&str] =
                &["lists", "allocators", "buffers", "fence", "queue", "device"];

            #[test]
            fn teardown_wait_plan_skips_when_removed_or_no_signaled_fence() {
                assert_eq!(teardown_wait_plan(true, Some(7)), TeardownWait::Skip);
                assert_eq!(teardown_wait_plan(false, None), TeardownWait::Skip);
                assert_eq!(teardown_wait_plan(false, Some(u64::MAX)), TeardownWait::Skip);
                assert_eq!(teardown_wait_plan(false, Some(7)), TeardownWait::Wait {
                    fence_value: 7,
                    timeout_ms: COPY_ENGINE_TEARDOWN_WAIT_MS,
                });
                assert!(COPY_ENGINE_TEARDOWN_WAIT_MS > 0);
                assert!(
                    Duration::from_millis(COPY_ENGINE_TEARDOWN_WAIT_MS as u64) * 2
                        < WORKLOAD_STOP_DEADLINE,
                    "teardown wait must stay well inside the stop deadline");
            }

            #[test]
            fn teardown_skips_wait_when_device_removed_but_still_releases_in_order() {
                let mut ops = FakeTeardownOps { device_removed: true, ..Default::default() };
                teardown_copy_engine(&mut ops, Some(12));
                assert!(ops.wait_calls.is_empty(),
                    "device removal must never attempt a fence wait");
                assert_eq!(ops.release_calls.as_slice(), RELEASE_ORDER,
                    "dependents must be released before the device");
            }

            #[test]
            fn teardown_waits_bounded_for_last_signaled_fence_then_releases_in_order() {
                let mut ops = FakeTeardownOps::default();
                teardown_copy_engine(&mut ops, Some(12));
                assert_eq!(ops.wait_calls, vec![(12, COPY_ENGINE_TEARDOWN_WAIT_MS)]);
                assert_eq!(ops.release_calls.as_slice(), RELEASE_ORDER,
                    "dependents must be released before the device");

                let mut none = FakeTeardownOps::default();
                teardown_copy_engine(&mut none, None);
                assert!(none.wait_calls.is_empty(),
                    "no signaled fence means nothing to drain");
                assert_eq!(none.release_calls.as_slice(), RELEASE_ORDER);
            }
        }
    }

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

    /// The exact-ALU oracle shader. Generated from the same Rust literals as
    /// `alu_oracle_pixel`, so the shader and the CPU expectation are one
    /// formula. Pure `uint` arithmetic (no float, no transcendental, no
    /// `.Sample`): mod-2^32 add/multiply/shift/xor are exact under any
    /// optimisation level, which is what makes a byte-exact expectation a
    /// sound oracle instead of a tolerance.
    pub(super) fn alu_oracle_shader_source() -> String {
        format!(r#"
cbuffer Alu : register(b0) {{ uint g_seed; }};
struct VSOut {{ float4 position : SV_Position; float2 uv : TEXCOORD0; }};
uint4 main(VSOut input) : SV_Target {{
  // SV_Position carries the pixel centre (x + 0.5); the uint cast truncates
  // back to the integer pixel index. Same derivation as the artifact probe.
  uint x = uint(input.position.x);
  uint y = uint(input.position.y);
  uint h = x * {mul_x:#010X} + y * {mul_y:#010X} + g_seed;
  h ^= h >> {shift_hi}u;
  h *= {mul_c:#010X};
  h ^= h >> {shift_mid}u;
  h *= {mul_d:#010X};
  h ^= h >> {shift_hi}u;
  uint a = x + {y_term}u * y + g_seed;
  uint b = x * y + g_seed * {seed_term}u + {bias}u;
  b ^= b >> {shift_b}u;
  uint c = (x + 1u) * {mul_e:#010X} + (y + 1u) * {y_stride}u;
  c ^= c << {shift_c}u;
  uint d = h + a * 3u + b + c;
  // One 32-bit result split into the four bytes of the R8G8B8A8_UINT target;
  // the unsigned format stores each component verbatim, so the compare is
  // byte-exact with no UNORM rounding in the path at all.
  uint4 result;
  result.x = d & 0xFFu;
  result.y = (d >> 8u) & 0xFFu;
  result.z = (d >> 16u) & 0xFFu;
  result.w = d >> 24u;
  return result;
}}"#, mul_x = ALU_MUL_X, mul_y = ALU_MUL_Y, mul_c = ALU_MUL_C,
            mul_d = ALU_MUL_D, mul_e = ALU_MUL_E, y_term = ALU_Y_TERM,
            seed_term = ALU_SEED_TERM, bias = ALU_BIAS, y_stride = ALU_Y_STRIDE,
            shift_hi = ALU_SHIFT_HI, shift_mid = ALU_SHIFT_MID, shift_b = ALU_SHIFT_B,
            shift_c = ALU_SHIFT_C)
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

    /// The autonomous ALU-compute pass shader: one minimal Load of a source
    /// target, then a bounded heavy float3 ALU loop, full-screen. Generated
    /// from ALU_SHADER_ITERATIONS so the plan and the HLSL cannot drift, and
    /// kept to the same features the blend shader already uses (no new
    /// crates, no new D3D11 surfaces).
    pub(super) fn alu_fullscreen_shader_source() -> String {
        format!(r#"
Texture2D<float4> g_input : register(t0);
struct VSOut {{ float4 position : SV_Position; float2 uv : TEXCOORD0; }};
float4 main(VSOut input) : SV_Target {{
  float4 tex = g_input.Load(int3(int2(input.uv * float2({width}.0, {height}.0)), 0));
  float3 seed = tex.rgb * 0.37 + float3(input.uv, 0.37);
  float3 a = seed;
  float3 b = frac(seed * 1.6180339 + 0.113);
  float3 c = frac(b * 1.7320508 + 0.271);
  float3 d = frac(c * 2.2360679 + 0.419);
  [loop] for (uint i = 0; i < {iterations}; ++i) {{
    a = frac(a * 1.6180339 + 0.6180339);
    b = frac(b * 1.7320508 + 0.7320508);
    c = frac(c * 2.6457513 + 0.6457513);
    d = frac(d * 2.2360679 + 0.6457513);
  }}
  return float4(frac((a + b + c + d) * 0.25 + tex.rgb * 0.01), 1.0);
}}"#, width = TEXTURE_WIDTH, height = TEXTURE_HEIGHT, iterations = ALU_SHADER_ITERATIONS)
    }

    pub enum Submit {
        Submitted,
        /// Burst-gaming idle gap elapsed its burst: the submit thread sleeps
        /// for this long issuing nothing (no check is fabricated while idle).
        IdleGap(Duration),
        Busy,
        Failed(String),
        /// The device returned a device-loss HRESULT; the health counter has
        /// already been raised.
        DeviceRemoved(u32),
        /// The render-integrity probe did not match; the counter is raised.
        ArtifactMismatch,
    }

    pub(super) enum ArtifactCheck { Clean, Mismatch, DeviceRemoved(u32), Failed(String) }

    /// What an attempt to issue a probe readback did. Neither non-error variant
    /// is a failure: `NothingToRead` is the warm-up (no band is old enough yet),
    /// and `SlotsFull` is the outstanding-readback cap doing its job.
    pub(super) enum IssueReadback { Issued, NothingToRead, SlotsFull }

    /// Why a failed staging `Map` (or, indirectly, a copy that never executed)
    /// must fail the workload instead of being compared. D3D11's copy calls
    /// return `void`, so this is where a readback that did not happen surfaces;
    /// a device-loss code is device removal, anything else is a workload
    /// failure. It is never a `Mismatch`: unread bytes are not evidence about
    /// the GPU's output, and counting them as corruption would fail healthy
    /// hardware.
    pub(super) fn map_failure(code: u32) -> ArtifactCheck {
        if is_device_removed_code(code) {
            ArtifactCheck::DeviceRemoved(code)
        } else {
            ArtifactCheck::Failed(format!("D3D11 artifact readback map failed (0x{code:08x})"))
        }
    }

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

    /// The exact-ALU compute oracle's GPU resources. Optional only because a
    /// driver that cannot create an `R8G8B8A8_UINT` render target must degrade
    /// to an honest `not-measured` report instead of failing a soak; every
    /// normal allocation builds one.
    struct AluOracle {
        texture: ID3D11Texture2D,
        view: ID3D11RenderTargetView,
        /// CPU-readable copies of the 256x64 integer target, one per readback
        /// slot. Each check owns one: the copy of check N is still in flight (or
        /// still mapped) while check N+1 draws its own seed into the shared
        /// target, so a single staging texture would be overwritten by the next
        /// `CopyResource` before its bytes were compared.
        staging: Vec<ID3D11Texture2D>,
        shader: ID3D11PixelShader,
        /// 16-byte constant buffer carrying the per-check seed.
        buffer: ID3D11Buffer,
    }

    /// One probe readback the GPU has been given but has not yet signalled: the
    /// lagged bands it copied, the CPU expectation for the seed it drew, and
    /// when it was issued (the age the probe budget is measured against).
    ///
    /// Nothing here blocks. The copies and the oracle draw were ordered on the
    /// stream at issue time; `poll_readbacks` maps the staging textures only
    /// after the slot's own query reports `S_OK`.
    struct PendingReadback {
        records: Vec<BandRecord>,
        /// The oracle expectation for this readback's seed. Empty when the
        /// allocation has no oracle: the lagged bands are then the whole check.
        expected: Vec<u8>,
        /// The submission tick that issued this check (the band rotation
        /// input) and the exact-ALU seed it drew. Persisted into the failure
        /// attribution so a report can replay which check failed.
        tick: u64,
        seed: u32,
        issued: Instant,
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
        /// Autonomous ALU-compute shader; built only for an autonomous run.
        alu_pixel: Option<ID3D11PixelShader>,
        blend: ID3D11BlendState,
        /// One STAGING texture per readback slot, holding
        /// `PROBE_BANDS_PER_CHECK` stacked 3072 x 64 bands from the verification
        /// targets. Per-slot, not shared: a slot's bands stay untouched while
        /// another submission copies into its own slot.
        band_staging: Vec<ID3D11Texture2D>,
        /// One event query per readback slot. It is ended right after the slot's
        /// copies, so its completion is the signal that the bytes are in
        /// `band_staging`/`oracle.staging` and may be mapped.
        readback_queries: Vec<ID3D11Query>,
        /// Which readback slots are taken (the cap on outstanding readbacks).
        readback: ReadbackSlots,
        /// The readback describing each taken slot; `None` means the slot is
        /// free. Indexed like `band_staging` and `readback_queries`.
        pending: Vec<Option<PendingReadback>>,
        /// 16-byte constant buffer carrying the rotating band start.
        band_buffer: ID3D11Buffer,
        /// 16-byte constant buffer carrying the sweep's band/column rotation.
        sweep_buffer: ID3D11Buffer,
        band_expected: Vec<u8>,
        /// Exact-ALU oracle. `None` means this allocation could not build it and
        /// the run reports `computeOracle: "not-measured"`.
        alu: Option<AluOracle>,
        band: u32,
        sweep_band: u32,
        sweep_column: u32,
        /// The last `PROBE_LAG_SUBMISSIONS + PROBE_BANDS_PER_CHECK` verification
        /// band writes, oldest first. The probe reads the records that are old
        /// enough to have been evicted from L2.
        band_history: Vec<BandRecord>,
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
        schedule: Option<CurveSweepSchedule>,
        autonomous: Option<AutonomousSchedule>,
        autonomous_started: Instant,
        autonomous_segment: Option<usize>,
        /// D3D12 copy engine for schedules containing a copy-engine segment;
        /// `None` for every other schedule (no D3D12 objects are created).
        copy_engine: Option<d3d12_copy::CopyEngine>,
        burst_gate: BurstGate,
        duration_sec: u64,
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

        /// The unique (DRAM-comparable) rate this allocation's plan sizes for.
        /// The submit thread does not widen or narrow the plan, so this is the
        /// reference the host load gate measures the window against.
        pub(super) fn plan_unique_bytes_per_sec(&self) -> f64 {
            if let Some(autonomous) = &self.autonomous {
                return autonomous.plan_unique_bytes_per_sec();
            }
            self.schedule.as_ref().map_or_else(|| self.work.plan_unique_bytes_per_sec(self.textures.len()),
                |schedule| schedule.plan_unique_bytes_per_sec(self.duration_sec, self.textures.len()))
        }

        /// The autonomous segment covering the run's elapsed time, if any.
        fn autonomous_segment_at_now(&self) -> Option<(usize, SegmentPlan, u64)> {
            let schedule = self.autonomous.as_ref()?;
            let elapsed_ms = self.autonomous_started.elapsed().as_millis().min(u64::MAX as u128) as u64;
            schedule.segment_at(elapsed_ms).map(|(index, plan, in_segment)| (index, *plan, in_segment))
        }

        /// A degenerate (sub-two-target) allocation issues no work at all.
        pub fn work_is_empty(&self) -> bool { self.work.is_empty() }

        /// The probe residency contract for this allocation (reserved-target
        /// count, lag, bands per check and whether the ALU oracle ran), for the
        /// workload status.
        pub(super) fn probe_plan(&self) -> ProbePlan {
            ProbePlan::of(self.textures.len(), self.compute_oracle_mode())
        }

        /// What the report's `probeCoverage.computeOracle` must say.
        fn compute_oracle_mode(&self) -> &'static str {
            if self.alu.is_some() { COMPUTE_ORACLE_MODE } else { COMPUTE_ORACLE_NOT_MEASURED }
        }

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

        /// The submission cadence this run publishes, for the report's
        /// `probeCoverage`. A VRAM step asks for 1 (every submission), a long
        /// validation keeps the default 8.
        pub fn probe_interval(&self) -> u64 { self.probe_interval }

        /// Copies one probe's inputs onto the stream. The exact-ALU oracle is
        /// drawn, the lagged bands and the oracle are copied into this slot's
        /// staging textures, the slot's own event query is ended and the batch
        /// is flushed. Nothing is awaited and nothing is mapped: the readback
        /// lands later and is collected by `poll_readbacks`.
        ///
        /// Nothing else touches a verification target: it is excluded from the
        /// sweep, the copies, the clears and the blend rotation, and the only
        /// pass that writes it is the band pass. So the band still says exactly
        /// what the shader wrote, and because at least one full sweep happened
        /// in between it can only be read from DRAM.
        ///
        /// The exact-ALU oracle is copied into its own UINT staging texture:
        /// D3D11 has no legal UINT -> UNORM copy, so it can never share the band
        /// staging texture. Each slot owns one of each, so check N's bytes stay
        /// intact while check N+1 is drawn and copied.
        fn issue_readback(&mut self) -> Result<IssueReadback, ArtifactCheck> {
            let records = lagged_probe_records(&self.band_history, self.tick as u64);
            let oracle_active = self.alu.is_some();
            // The first submissions have not written a band old enough to be
            // evicted yet: there is nothing to read back and nothing to count.
            // The ALU oracle has no such warm-up, so it still runs and counts.
            if records.is_empty() && !oracle_active { return Ok(IssueReadback::NothingToRead); }
            let count = self.textures.len();
            if count == 0 { return Err(ArtifactCheck::Failed("D3D11 workload has no render targets".into())); }
            // A record must name a reserved verification target inside the
            // allocation. Anything else means the rotation and the traffic set
            // disagree - a bug to report, never an index to dereference.
            if let Some(bad) = records.iter().find(|record| {
                record.target >= count || !is_verification_target_index(record.target, count)
            }) {
                return Err(ArtifactCheck::Failed(format!(
                    "D3D11 workload probe target is not a verification target ({})", bad.target)));
            }
            // Every slot is still waiting on the GPU. Skipping this probe IS the
            // cap on outstanding readbacks: queueing a third would turn a slow
            // queue into a per-submission probe loop, which is the stall this
            // replaces. The cadence retries on the next submission.
            let Some(slot) = self.readback.claim() else { return Ok(IssueReadback::SlotsFull); };
            // One seed feeds the draw and the compare: the tick is the only
            // input, so the CPU expectation is exactly what the shader computed.
            let seed = alu_oracle_seed(self.tick as u64);
            let mut expected = Vec::new();
            if oracle_active { fill_alu_oracle_expected(seed, &mut expected); }
            unsafe {
                // The exact-ALU oracle is drawn inside this readback, so its
                // bytes are produced by the same GPU that produced the stress
                // traffic and come back through the same check. A wrong integer
                // result - what an undervolt miscompute looks like - fails the
                // check below on the existing path.
                if oracle_active { self.draw_alu_oracle(seed); }
                for (index, record) in records.iter().enumerate() {
                    let source = self.textures[record.target].clone();
                    let region = D3D11_BOX {
                        left: 0, top: record.band_start, front: 0,
                        right: TEXTURE_WIDTH, bottom: record.band_start + ARTIFACT_BAND_HEIGHT, back: 1,
                    };
                    self.context.CopySubresourceRegion(
                        &self.band_staging[slot], 0, 0,
                        (index as u32) * ARTIFACT_BAND_HEIGHT, 0,
                        &source, 0, Some(&region));
                }
                if let Some(oracle) = self.alu.as_ref() {
                    // `CopyResource` is the only copy shape here whose validity
                    // is structural: it requires identical types, dimensions and
                    // formats, and the oracle target and this slot's staging
                    // texture are both `R8G8B8A8_UINT` at the same size.
                    // Copying the UINT target into the UNORM band staging would
                    // be an invalid cross-format copy that leaves stale bytes.
                    self.context.CopyResource(&oracle.staging[slot], &oracle.texture);
                }
                // The slot's own event query, ended after the copies: its
                // completion is the signal that the bytes are in the staging
                // textures. `Flush` hands the batch to the GPU now so the
                // readback rides the queue instead of waiting for another
                // submission to release it.
                self.context.End(&self.readback_queries[slot]);
                self.context.Flush();
            }
            // D3D11's copy calls return `void`, so there is no copy HRESULT to
            // read. A copy that did not execute is observable only as device
            // loss here or as this slot's `GetData`/`Map` failing; neither may
            // fall through into a compare, a clean verdict or a silent mismatch.
            if let Some(code) = self.device_removed_code() {
                self.readback.release(slot);
                return Err(ArtifactCheck::DeviceRemoved(code));
            }
            if let Some(entry) = self.pending.get_mut(slot) {
                *entry = Some(PendingReadback {
                    records, expected, tick: self.tick as u64, seed, issued: Instant::now(),
                });
            }
            Ok(IssueReadback::Issued)
        }

        /// Polls every outstanding readback once and reads the ones whose query
        /// has signalled. Never blocks and never maps early:
        /// `D3D11_ASYNC_GETDATA_DONOTFLUSH` reports "not yet" instead of waiting,
        /// and a staging texture is mapped only after its own slot completed.
        fn poll_readbacks(&mut self) -> ArtifactCheck {
            let inject = fault_injection_enabled();
            for slot in 0..self.pending.len() {
                if self.pending[slot].is_none() { continue; }
                let mut complete = 0u32;
                let result = unsafe {
                    self.context.GetData(&self.readback_queries[slot],
                        Some(&mut complete as *mut u32 as *mut c_void), 4,
                        D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32)
                };
                if let Err(error) = result {
                    let code = error.code().0 as u32;
                    if is_device_removed_code(code) {
                        self.health.record_tdr();
                        return ArtifactCheck::DeviceRemoved(code);
                    }
                    return ArtifactCheck::Failed(
                        format!("D3D11 probe readback query failed (0x{code:08x})"));
                }
                if complete == 0 { continue; }
                let Some(pending) = self.pending[slot].take() else { continue; };
                self.readback.release(slot);
                // How long the GPU held this readback. Persisted as
                // `probeWaitMsMax`, so a slow probe is diagnosable from the
                // stored run alone.
                self.health.record_probe_wait(
                    pending.issued.elapsed().as_millis().min(u64::MAX as u128) as u64);
                match self.read_readback(slot, &pending, inject) {
                    ArtifactCheck::Clean => {}
                    // One check, one counter: a mismatch anywhere in a readback
                    // is a single failed check, and the submit loop stops here.
                    ArtifactCheck::Mismatch => return ArtifactCheck::Mismatch,
                    other => return other,
                }
            }
            ArtifactCheck::Clean
        }

        /// Maps, compares and unmaps one completed readback slot. Both compares
        /// are the existing byte-exact ones: the lagged bands against the fixed
        /// band-relative pattern, and the oracle against the CPU's integer
        /// recomputation for this readback's own seed.
        ///
        /// Each staging texture is mapped and unmapped exactly once, on every
        /// path including the failure ones, so a slot never stays mapped and can
        /// be reused as soon as its check is recorded.
        fn read_readback(&mut self, slot: usize, pending: &PendingReadback, inject: bool) -> ArtifactCheck {
            // Kept apart on purpose: a failure must say WHICH half failed - the
            // lagged band probe (memory path) or the exact-ALU oracle (compute
            // path) - and a band failure must name its target/band/tick.
            let mut band_mismatched = 0u64;
            let mut alu_mismatched = 0u64;
            let mut bad_band: Option<(BandRecord, u64)> = None;
            // The lagged bands: one Map of the 3 MiB UNORM staging texture.
            if !pending.records.is_empty() {
                let staging = self.band_staging[slot].clone();
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                // The in-flight window is published around the map itself: a
                // driver that blocks inside `Map` must still be attributable to
                // this readback rather than read as a frozen submitter.
                self.health.begin_probe();
                if let Err(error) = unsafe {
                    self.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                } {
                    self.health.end_probe();
                    return map_failure(error.code().0 as u32);
                }
                let bytes = (mapped.RowPitch as usize)
                    .saturating_mul(ARTIFACT_BAND_HEIGHT as usize)
                    .saturating_mul(pending.records.len());
                if mapped.pData.is_null() || bytes == 0 {
                    unsafe { self.context.Unmap(&staging, 0); }
                    self.health.end_probe();
                    return ArtifactCheck::Failed("D3D11 artifact readback returned no data".into());
                }
                let data = unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, bytes) };
                band_mismatched = lagged_band_mismatched_bytes(
                    &pending.records, &self.band_expected, mapped.RowPitch, data, inject);
                if band_mismatched > 0 {
                    bad_band = first_mismatched_band(
                        &pending.records, &self.band_expected, mapped.RowPitch, data, inject);
                }
                unsafe { self.context.Unmap(&staging, 0); }
                self.health.end_probe();
            }
            // The exact-ALU oracle: its own 64 KiB Map of its own UINT staging
            // texture, so the bytes compared here are the bytes the shader wrote.
            if let Some(oracle) = self.alu.as_ref() {
                let staging = oracle.staging[slot].clone();
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.health.begin_probe();
                if let Err(error) = unsafe {
                    self.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                } {
                    self.health.end_probe();
                    return map_failure(error.code().0 as u32);
                }
                let bytes = (mapped.RowPitch as usize).saturating_mul(ALU_ORACLE_HEIGHT as usize);
                if mapped.pData.is_null() || bytes == 0 {
                    unsafe { self.context.Unmap(&staging, 0); }
                    self.health.end_probe();
                    return ArtifactCheck::Failed("D3D11 ALU oracle readback returned no data".into());
                }
                let data = unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, bytes) };
                alu_mismatched = alu_oracle_mismatched_bytes(
                    &pending.expected, mapped.RowPitch, data, inject);
                unsafe { self.context.Unmap(&staging, 0); }
                self.health.end_probe();
            }
            self.health.record_artifact_check();
            if band_mismatched == 0 && alu_mismatched == 0 { return ArtifactCheck::Clean; }
            self.health.record_artifact_failure(json!({
                "bandProbeFailed": band_mismatched > 0,
                "aluOracleFailed": alu_mismatched > 0,
                "bandProbeMismatchedBytes": band_mismatched,
                "aluOracleMismatchedBytes": alu_mismatched,
                "target": bad_band.map(|(record, _)| record.target),
                "bandStart": bad_band.map(|(record, _)| record.band_start),
                "bandTick": bad_band.map(|(record, _)| record.tick),
                "tick": pending.tick,
                "seed": pending.seed,
            }));
            ArtifactCheck::Mismatch
        }

        /// The window-end probe, bounded by the stop deadline. Issues one final
        /// readback when a slot is free and drains whatever the GPU completes
        /// inside `PROBE_STOP_DRAIN_MS`; a readback still in flight when that
        /// expires is abandoned - never mapped, never counted - so stopping a
        /// run never waits on the card and never leaves a staging texture
        /// mapped. The window ends with the evidence it actually gathered.
        pub(super) fn probe_now(&mut self) -> ArtifactCheck {
            let deadline = Instant::now() + probe_stop_drain();
            let mut issued = false;
            loop {
                if !issued {
                    match self.issue_readback() {
                        Ok(IssueReadback::Issued) => issued = true,
                        // Nothing to read yet, or every slot is still waiting on
                        // the GPU: drain what exists instead of queueing a
                        // duplicate check.
                        Ok(_) => {}
                        Err(check) => return check,
                    }
                }
                match self.poll_readbacks() {
                    ArtifactCheck::Clean => {}
                    other => return other,
                }
                if self.readback.is_empty() { return ArtifactCheck::Clean; }
                if Instant::now() >= deadline { return ArtifactCheck::Clean; }
                thread::sleep(Duration::from_millis(BUSY_RETRY_MS));
            }
        }

        /// Age of the oldest readback the GPU has not signalled, or `None` when
        /// nothing is outstanding. The probe budget is measured against this.
        fn oldest_readback_age_ms(&self) -> Option<u64> {
            self.pending.iter().flatten()
                .map(|pending| pending.issued.elapsed().as_millis().min(u64::MAX as u128) as u64)
                .min()
        }

        /// Draws the exact-ALU oracle into its small UINT target. The readback
        /// copies that target into the issuing slot's own UINT staging texture
        /// (see `issue_readback`). It is the only work drawn by a check, so it
        /// costs 16 384 integer pixels and one 64 KiB copy, never a phase of the
        /// memory-bound load. The viewport, vertex shader and blend state are set
        /// here because a probe can run before the submission's own state setup;
        /// every phase that follows rebinds what it needs.
        fn draw_alu_oracle(&mut self, seed: u32) {
            let Some(oracle) = self.alu.as_mut() else { return; };
            let viewport = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: ALU_ORACLE_WIDTH as f32,
                Height: ALU_ORACLE_HEIGHT as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            unsafe {
                self.context.UpdateSubresource(
                    &oracle.buffer, 0, None,
                    &seed as *const u32 as *const c_void, 0, 0);
                self.context.VSSetShader(&self.vertex, None);
                self.context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                self.context.RSSetViewports(Some(&[viewport]));
                self.context.PSSetShader(&oracle.shader, None);
                self.context.PSSetConstantBuffers(0, Some(&[Some(oracle.buffer.clone())]));
                // Integer render targets cannot blend: an enabled blend state
                // with a UINT format is invalid, so it is disabled here.
                self.context.OMSetBlendState(None, None, u32::MAX);
                self.context.OMSetRenderTargets(
                    Some(&[Some(oracle.view.clone())]), None::<&ID3D11DepthStencilView>);
                self.context.Draw(3, 0);
                self.context.OMSetRenderTargets(None, None::<&ID3D11DepthStencilView>);
                self.context.PSSetConstantBuffers(0, Some(&[None]));
                self.context.RSSetViewports(Some(&[self.viewport]));
            }
        }

        /// Polls the oldest D3D11 ring slot without blocking. Returns `true`
        /// when its query completed and the slot retired (moving its bytes to
        /// the retired totals), `false` while it is still in flight.
        fn poll_oldest_d3d11_ring(&mut self) -> Result<bool, Submit> {
            if self.ring.depth() == 0 { return Ok(false); }
            let oldest = self.ring.oldest();
            let mut complete = 0u32;
            let result = unsafe {
                self.context.GetData(&self.queries[oldest],
                    Some(&mut complete as *mut u32 as *mut c_void), 4,
                    D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32)
            };
            if let Err(error) = result {
                let code = error.code().0 as u32;
                if is_device_removed_code(code) {
                    self.health.record_tdr();
                    return Err(Submit::DeviceRemoved(code));
                }
                return Err(Submit::Failed(format!(
                    "D3D11 event query GetData failed (0x{code:08x})")));
            }
            if complete == 0 { return Ok(false); }
            self.ring.retire();
            self.retired_dram_bytes = self.retired_dram_bytes
                .saturating_add(self.frame_bytes[oldest]);
            self.retired_unique_bytes = self.retired_unique_bytes
                .saturating_add(self.frame_unique_bytes[oldest]);
            Ok(true)
        }

        /// Submits one autonomous copy-engine batch on the same selected
        /// adapter's D3D12 COPY queue. Never falls back to D3D11 work or
        /// probes; a missing engine is a workload failure, not a silent pass.
        fn submit_copy_segment(
            &mut self, autonomous_segment: Option<(usize, SegmentPlan, u64)>,
        ) -> Submit {
            let Some((index, plan, in_segment)) = autonomous_segment else {
                return Submit::Failed("the autonomous copy-engine segment is missing".into());
            };
            let Some(engine) = self.copy_engine.as_mut() else {
                return Submit::Failed(
                    "the D3D12 copy engine is not available for the copy-engine segment".into());
            };
            let count = self.textures.len();
            let tick = self.tick as u64;
            let work = TickWork::for_segment(&plan, count, in_segment);
            if work.copies == 0 {
                return Submit::Busy;
            }
            if let Err(code) = engine.device_health() {
                if is_device_removed_code(code) {
                    self.health.record_tdr();
                    return Submit::DeviceRemoved(code);
                }
                return Submit::Failed(format!(
                    "D3D12 copy engine device health check failed (0x{code:08x})"));
            }
            let batch = CopyBatch::for_work(&work, count, tick);
            let before = engine.retired_totals();
            let outcome = engine.submit(batch);
            let after = engine.retired_totals();
            self.retired_dram_bytes = self.retired_dram_bytes
                .saturating_add(after.0.saturating_sub(before.0));
            self.retired_unique_bytes = self.retired_unique_bytes
                .saturating_add(after.1.saturating_sub(before.1));
            match outcome {
                Submit::Submitted => {
                    self.tick += 1;
                    self.issued_copies = self.issued_copies.saturating_add(batch.copies);
                    self.issued_dram_bytes = self.issued_dram_bytes.saturating_add(batch.issued_bytes);
                    self.issued_unique_bytes = self.issued_unique_bytes.saturating_add(batch.unique_bytes);
                    self.health.observe_autonomous_segment(index, self.issued_draws,
                        self.issued_copies, self.issued_unique_bytes);
                    Submit::Submitted
                }
                Submit::Busy => Submit::Busy,
                Submit::DeviceRemoved(code) => {
                    self.health.record_tdr();
                    Submit::DeviceRemoved(code)
                }
                Submit::Failed(detail) => Submit::Failed(detail),
                other => other,
            }
        }

        pub fn submit(&mut self) -> Submit {
            // Before the ring gate: a hung device may never signal a query, so a
            // `Busy` return here could otherwise spin forever without ever
            // observing the removal.
            if let Some(code) = self.device_removed_code() {
                self.health.record_tdr();
                return Submit::DeviceRemoved(code);
            }
            // Collect whatever the GPU has finished. This never waits: the
            // readback queries are polled without a flush, and only a completed
            // slot is mapped. A mismatch, a lost device or a failed query stops
            // the loop here, exactly as the blocking readback did.
            //
            // Collecting BEFORE the budget check is what keeps a slow-but-alive
            // readback recoverable: a slot that lands is always read, so only a
            // readback the GPU has genuinely stopped producing stays overdue.
            match self.poll_readbacks() {
                ArtifactCheck::Clean => {}
                ArtifactCheck::Mismatch => {
                    // One check, one counter: the lagged readback is the only
                    // place a mismatch is recorded, and returning here stops the
                    // submit loop before another submission.
                    record_probe_verdict(&self.health, true);
                    return Submit::ArtifactMismatch;
                }
                ArtifactCheck::DeviceRemoved(code) => {
                    self.health.record_tdr();
                    return Submit::DeviceRemoved(code);
                }
                ArtifactCheck::Failed(error) => return Submit::Failed(error),
            }
            // An outstanding readback that has outstayed its budget is a wedged
            // probe, not a slow one. Stop issuing and publish the overdue
            // window: the run controller only exempts a probe still inside
            // `PROBE_BUDGET_MS`, so the frozen counters turn into the same
            // `workload-stalled` abort a frozen submitter gets. Issuing more
            // work here would keep the counters moving and let a dead readback
            // pass silently.
            if let Some(age_ms) = self.oldest_readback_age_ms() {
                if probe_overdue(age_ms) {
                    if let Some(issued) = self.pending.iter().flatten()
                        .map(|pending| pending.issued).min() {
                        self.health.mark_probe_overdue(issued);
                    }
                    return Submit::Busy;
                }
            }
            // Autonomous segment selection (elapsed run time, no new IPC).
            // Resolved BEFORE the D3D11 ring gate so a copy-engine segment
            // never gates on the D3D11 ring. Burst idle still lets completed
            // work and pending readbacks land, and no probe is issued while
            // the gate idles.
            let autonomous_segment = self.autonomous_segment_at_now();
            if let Some((index, plan, _)) = autonomous_segment {
                if self.autonomous_segment != Some(index) {
                    self.autonomous_segment = Some(index);
                    if plan.mode == AutonomousMode::BurstGaming {
                        self.burst_gate = BurstGate::new(plan.params.seed, plan.params.burst_ticks,
                            plan.params.burst_gap_min_ms, plan.params.burst_gap_max_ms);
                    }
                }
                self.health.observe_autonomous_segment(index, self.issued_draws,
                    self.issued_copies, self.issued_unique_bytes);
                if plan.mode == AutonomousMode::BurstGaming && self.burst_gate.should_gap() {
                    let gap = self.burst_gate.next_gap_ms();
                    return Submit::IdleGap(Duration::from_millis(gap));
                }
            }
            // The copy-engine segment runs ONLY on the D3D12 COPY queue. It
            // skips the D3D11 ring gate, D3D11 probe issue and every D3D11
            // draw/copy/clear; D3D11 readbacks already polled above still
            // land, and completed D3D11 ring slots retire opportunistically
            // without ever returning Busy for them.
            if autonomous_segment.is_some_and(|(_, plan, _)| plan.mode == AutonomousMode::CopyEngine) {
                loop {
                    match self.poll_oldest_d3d11_ring() {
                        Ok(true) => continue,
                        Ok(false) => break,
                        Err(outcome) => return outcome,
                    }
                }
                return self.submit_copy_segment(autonomous_segment);
            }
            // Backpressure only when the ring is full, i.e. the queue is
            // actually occupied. Polling a fence before a submission is what
            // drained the engine between batches; below the ring depth the
            // other submissions are still queued, so issuing now keeps the GPU
            // loaded.
            if self.ring.is_full() {
                match self.poll_oldest_d3d11_ring() {
                    Ok(true) => {}
                    Ok(false) => return Submit::Busy,
                    Err(outcome) => return outcome,
                }
            }
            // The submission countdown keeps the historical cadence; the
            // wall-clock bound is an additional trigger so a slow submission
            // rate cannot leave a short window with zero checks. A due probe
            // ISSUES a readback and returns: the copies ride this queue, and the
            // map happens on a later submission once the slot's query signals.
            // No queue drain, so the ring - and the load - survive the probe.
            if probe_due(self.probe_countdown, self.health.ms_since_last_check()) {
                match self.issue_readback() {
                    Ok(IssueReadback::Issued) | Ok(IssueReadback::NothingToRead) => {
                        self.probe_countdown = self.probe_interval;
                    }
                    // Every slot is still waiting on the GPU. Leave the countdown
                    // at zero so the next submission retries; the cap, not the
                    // cadence, decides when the probe lands.
                    Ok(IssueReadback::SlotsFull) => {}
                    Err(ArtifactCheck::DeviceRemoved(code)) => {
                        self.health.record_tdr();
                        return Submit::DeviceRemoved(code);
                    }
                    Err(ArtifactCheck::Mismatch) => {
                        record_probe_verdict(&self.health, true);
                        return Submit::ArtifactMismatch;
                    }
                    Err(ArtifactCheck::Failed(error)) => return Submit::Failed(error),
                    Err(ArtifactCheck::Clean) => {}
                }
            }
            // A due probe that could not claim a slot leaves the countdown at
            // zero, so the next submission retries instead of underflowing.
            self.probe_countdown = self.probe_countdown.saturating_sub(1);
            let count = self.textures.len();
            if count == 0 { return Submit::Failed("D3D11 workload has no render targets".into()); }
            let tick = self.tick as u64;
            let level = self.schedule.as_ref().map_or(SweepLevel::H, |schedule| schedule.level_for(tick));
            let work = autonomous_segment.map_or_else(
                || TickWork::for_level(level, count),
                |(_, plan, in_segment)| TickWork::for_segment(&plan, count, in_segment));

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
            // blend phase touches is re-patterned afterwards. Clears stay on the
            // traffic set so a verification band can never be wiped between its
            // write and its lagged readback.
            for pass in 0..work.clears {
                let view = &self.views[clear_target_index(pass, tick, count)];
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
            // 3b. Autonomous ALU-compute: full-screen passes on the bounded
            // generated shader, one sampled neighbour per pass and no blend,
            // so the destination is written outright. Only runs when the
            // segment's plan carries ALU passes; every other profile skips it.
            if work.alu_draws > 0 {
                if let Some(shader) = &self.alu_pixel {
                    unsafe {
                        self.context.PSSetShader(shader, None);
                        self.context.OMSetBlendState(None, None, u32::MAX);
                    }
                    let alu_traffic = traffic_target_count(count);
                    for pass in 0..work.alu_draws {
                        let index = blend_target_index(pass, tick, count);
                        let source = self.srvs[(index + 1) % alu_traffic].clone();
                        let view = self.views[index].clone();
                        unsafe {
                            self.context.OMSetRenderTargets(Some(&[Some(view)]), None::<&ID3D11DepthStencilView>);
                            self.context.PSSetShaderResources(0, Some(&[Some(source)]));
                            self.context.Draw(3, 0);
                        }
                    }
                    let released: [Option<ID3D11ShaderResourceView>; 1] = Default::default();
                    unsafe { self.context.PSSetShaderResources(0, Some(&released)); }
                }
            }
            // 4. Blended, sampled passes: the ROP load. They run on the traffic
            // set only, so the band a verification target is holding is never
            // folded by a pass that writes a different band row.
            unsafe {
                self.context.PSSetShader(&self.pixel, None);
                self.context.PSSetConstantBuffers(0, Some(&[Some(self.band_buffer.clone())]));
                // The blend is what makes each pass a read-modify-write of the
                // whole target: a write-only pass would be compressible and the
                // memory load would vanish again, exactly like the copies did.
                self.context.OMSetBlendState(Some(&self.blend), None, u32::MAX);
            }
            // The rotating exact-pattern band the band pass writes onto the
            // verification target.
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
            let traffic = traffic_target_count(count);
            for pass in 0..work.blend_draws {
                let index = blend_target_index(pass, tick, count);
                // Sample one target while rendering another: a render target may
                // not be bound as an SRV at the same time, and the pass needs a
                // real read on top of the blend's read of its own destination.
                let source = self.srvs[(index + 1) % traffic].clone();
                let view = self.views[index].clone();
                unsafe {
                    self.context.OMSetRenderTargets(Some(&[Some(view)]), None::<&ID3D11DepthStencilView>);
                    self.context.PSSetShaderResources(0, Some(&[Some(source)]));
                    self.context.Draw(3, 0);
                }
            }
            // 5. Verification band pass: the ONLY work that touches a reserved
            // target. The viewport is the band itself, so the pass rasterises
            // 64 rows instead of the whole 3072-row target, and the shader's
            // band branch writes the exact pattern with alpha 1. Nothing later
            // in this submission (or a later one until the rotation returns)
            // can fold those bytes, which is what keeps the lagged readback a
            // DRAM read of what this shader produced.
            if let Some(target) = verification_target_index(tick, count) {
                if work.verify_draws > 0 {
                    let view = self.views[target].clone();
                    // A real traffic source: the band branch never Loads, but
                    // leaving a stale SRV bound is undefined across drivers.
                    let source = self.srvs[0].clone();
                    let viewport = D3D11_VIEWPORT {
                        TopLeftX: 0.0,
                        TopLeftY: band as f32,
                        Width: TEXTURE_WIDTH as f32,
                        Height: ARTIFACT_BAND_HEIGHT as f32,
                        MinDepth: 0.0,
                        MaxDepth: 1.0,
                    };
                    unsafe {
                        self.context.RSSetViewports(Some(&[viewport]));
                        self.context.OMSetRenderTargets(Some(&[Some(view)]), None::<&ID3D11DepthStencilView>);
                        self.context.PSSetShaderResources(0, Some(&[Some(source)]));
                        self.context.Draw(3, 0);
                        self.context.PSSetShaderResources(0, Some(&[None]));
                        self.context.RSSetViewports(Some(&[self.viewport]));
                    }
                    self.band_history.push(BandRecord { tick, target, band_start: band });
                    let keep = PROBE_LAG_SUBMISSIONS as usize + PROBE_BANDS_PER_CHECK;
                    if self.band_history.len() > keep {
                        let excess = self.band_history.len() - keep;
                        self.band_history.drain(..excess);
                    }
                }
            }
            // End marks this submission. Claim the ring slot first so the query
            // that gets marked is this submission's own, and so a full ring can
            // never overwrite a query that is still in flight. Flush pushes the
            // batch to the GPU now: the ring depth, not a per-submission poll,
            // is what keeps the engine occupied.
            let slot = self.ring.claim();
            let unique_bytes = work.unique_dram_bytes(count, tick);
            self.frame_bytes[slot] = work.total_issued_bytes();
            self.frame_unique_bytes[slot] = unique_bytes;
            unsafe {
                self.context.End(&self.queries[slot]);
                self.context.Flush();
            }
            self.tick += 1;
            if self.schedule.is_some() {
                self.health.level_counts[level.index()].fetch_add(1, Ordering::SeqCst);
                self.health.current_level.store(level.index() as u64, Ordering::SeqCst);
            }
            self.issued_draws += work.draw_calls() as u64;
            self.issued_copies += work.copies as u64;
            self.issued_sweep_draws += work.sweep_draws as u64;
            self.issued_dram_bytes = self.issued_dram_bytes.saturating_add(work.total_issued_bytes());
            self.issued_unique_bytes = self.issued_unique_bytes.saturating_add(unique_bytes);
            if let Some((index, plan, _)) = autonomous_segment {
                self.health.observe_autonomous_segment(index, self.issued_draws,
                    self.issued_copies, self.issued_unique_bytes);
                if plan.mode == AutonomousMode::BurstGaming { self.burst_gate.record_submitted(); }
            }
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

    /// Builds the exact-ALU oracle: a 256x64 `R8G8B8A8_UINT` render target, a
    /// CPU-readable copy, and the integer pixel shader. Returns `None` when the
    /// driver cannot create the format or the shader, which the status reports
    /// as `computeOracle: "not-measured"` - a soak must never claim ALU coverage
    /// it did not measure. The oracle is seeded per check, so even the first
    /// submission (which has no evicted band yet) produces ALU evidence.
    /// The oracle's integer render target: `R8G8B8A8_UINT` stores each component
    /// verbatim, so the CPU compare has no UNORM rounding in the path. The
    /// staging description is derived from this one, which is what keeps the
    /// copy pair same-format.
    pub(super) fn oracle_texture_desc() -> D3D11_TEXTURE2D_DESC {
        D3D11_TEXTURE2D_DESC {
            Width: ALU_ORACLE_WIDTH,
            Height: ALU_ORACLE_HEIGHT,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UINT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        }
    }

    /// The oracle's CPU-readable copy: same format and size as its target, so
    /// `CopyResource` (which validates both) is the only copy shape in play.
    /// UINT -> UNORM would be invalid, which is exactly why the oracle has its
    /// own staging texture instead of sharing the band one.
    pub(super) fn oracle_staging_desc() -> D3D11_TEXTURE2D_DESC {
        D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..oracle_texture_desc()
        }
    }

    /// The lagged-band staging texture: K stacked 3072 x 64 UNORM bands. It is
    /// deliberately NOT the oracle's destination because the formats differ.
    pub(super) fn band_staging_desc() -> D3D11_TEXTURE2D_DESC {
        D3D11_TEXTURE2D_DESC {
            Width: TEXTURE_WIDTH,
            Height: ARTIFACT_BAND_HEIGHT * PROBE_BANDS_PER_CHECK as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        }
    }

    fn build_alu_oracle(device: &ID3D11Device) -> Option<AluOracle> {
        let description = oracle_texture_desc();
        let mut texture = None;
        if unsafe { device.CreateTexture2D(&description, None, Some(&mut texture)) }.is_err() { return None; }
        let texture = texture?;
        let mut view = None;
        if unsafe { device.CreateRenderTargetView(&texture, None, Some(&mut view)) }.is_err() { return None; }
        let view = view?;
        // One CPU-readable copy per readback slot: a slot's bytes are still
        // being copied or compared while the next check draws its own seed.
        let staging_description = oracle_staging_desc();
        let mut stagings = Vec::with_capacity(PROBE_READBACK_SLOTS);
        for _ in 0..PROBE_READBACK_SLOTS {
            let mut staging = None;
            if unsafe { device.CreateTexture2D(&staging_description, None, Some(&mut staging)) }.is_err() { return None; }
            stagings.push(staging?);
        }
        let source = alu_oracle_shader_source();
        let code = compile(&source, "main", windows::core::s!("main"), windows::core::s!("ps_5_0")).ok()?;
        let mut shader = None;
        if unsafe { device.CreatePixelShader(&code, None::<&ID3D11ClassLinkage>, Some(&mut shader)) }.is_err() {
            return None;
        }
        let shader = shader?;
        let buffer_description = D3D11_BUFFER_DESC {
            ByteWidth: 16,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut buffer = None;
        if unsafe { device.CreateBuffer(&buffer_description, None, Some(&mut buffer)) }.is_err() { return None; }
        let buffer = buffer?;
        Some(AluOracle { texture, view, staging: stagings, shader, buffer })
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
        // The sizing always yields a target (an adapter that reports no VRAM
        // gets the fixed conservative cap), so this guard is defensive and no
        // longer the "selected adapter reports no VRAM" failure path.
        let plan = allocation_plan(adapter_description.DedicatedVideoMemory as u64);
        if plan.texture_count == 0 {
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
        let alu_is_autonomous = ["workloadProfile", "loadProfile"].iter()
            .any(|key| target.get(*key).and_then(Value::as_str) == Some("autonomous"));
        let alu_pixel = if alu_is_autonomous {
            let alu_source = alu_fullscreen_shader_source();
            let alu_code = compile(&alu_source, "main", windows::core::s!("main"), windows::core::s!("ps_5_0"))?;
            let mut shader = None;
            unsafe { device.CreatePixelShader(&alu_code, None::<&ID3D11ClassLinkage>, Some(&mut shader)) }
                .map_err(|error| format!("D3D11 autonomous ALU shader creation failed (0x{:08x})", error.code().0 as u32))?;
            Some(shader.ok_or("D3D11 autonomous ALU shader creation returned no shader")?)
        } else { None };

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

        // Render-integrity probe: one STAGING copy per readback slot of
        // `PROBE_BANDS_PER_CHECK` stacked 64-row bands from the 3072 x 3072
        // verification targets, plus the constant buffers that tell the pass
        // shader where to write the exact pattern and the oracle shader which
        // seed to use. A slot's map reads its bands (3 MiB); the exact-ALU
        // oracle has its own UINT staging per slot and its own 64 KiB map (it
        // cannot share this UNORM one).
        // Required, not optional: a run that cannot read its own output must not
        // claim render integrity, so a failure here fails the workload start.
        // One 3 MiB band staging texture and one event query per readback slot:
        // the query is ended right after a slot's copies, so it (and nothing
        // else) says when that slot may be mapped.
        let band_description = band_staging_desc();
        let mut band_staging = Vec::with_capacity(PROBE_READBACK_SLOTS);
        let mut readback_queries = Vec::with_capacity(PROBE_READBACK_SLOTS);
        for _ in 0..PROBE_READBACK_SLOTS {
            let mut staging = None;
            unsafe { device.CreateTexture2D(&band_description, None, Some(&mut staging)) }
                .map_err(|error| format!("D3D11 artifact staging texture creation failed (0x{:08x})", error.code().0 as u32))?;
            band_staging.push(staging.ok_or("D3D11 artifact staging texture creation returned no texture")?);
            let mut query = None;
            unsafe { device.CreateQuery(&query_desc, Some(&mut query)) }
                .map_err(|error| format!("D3D11 probe query creation failed (0x{:08x})", error.code().0 as u32))?;
            readback_queries.push(query.ok_or("D3D11 probe query creation returned no query")?);
        }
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
        // The exact-ALU oracle is optional only so a driver without
        // R8G8B8A8_UINT render-target support degrades to an honest
        // "not-measured" report; it never silently claims ALU coverage.
        let alu = build_alu_oracle(&device);

        let work = TickWork::plan(textures.len());
        let duration_sec = target.get("durationSec").and_then(Value::as_u64).unwrap_or(60).clamp(1, 900);
        let schedule = (target.get("workloadProfile").and_then(Value::as_str) == Some("curve-sweep"))
            .then(|| CurveSweepSchedule::for_window(duration_sec, textures.len()));
        // Autonomous start seam: the runtime threads workloadProfile (copied
        // from loadProfile) plus an optional scheduleSeed (or seed) and an
        // optional autonomousSubset/autonomousModes selection through the
        // same target Value the curve-sweep profile reads. Absent seed is
        // AUTONOMOUS_DEFAULT_SEED; absent selection is the full schedule.
        let autonomous_started = Instant::now();
        let autonomous = if alu_is_autonomous {
            let seed = target.get("scheduleSeed").and_then(Value::as_u64)
                .or_else(|| target.get("seed").and_then(Value::as_u64))
                .or_else(|| target.get("workloadSeed").and_then(Value::as_u64))
                .unwrap_or(AUTONOMOUS_DEFAULT_SEED);
            let explicit_modes: Vec<AutonomousMode> = target.get("autonomousModes")
                .and_then(Value::as_array)
                .map(|items| items.iter()
                    .filter_map(|item| item.as_str())
                    .filter_map(AutonomousMode::from_name)
                    .collect())
                .unwrap_or_default();
            let subset = target.get("autonomousSubset").and_then(Value::as_bool).unwrap_or(false)
                || target.get("autonomousSubset").and_then(Value::as_str)
                    .is_some_and(|value| value == "auto-tuning" || value == "subset");
            Some(if !explicit_modes.is_empty() {
                AutonomousSchedule::build_with_modes(duration_sec, seed, textures.len(), &explicit_modes)
            } else if subset {
                AutonomousSchedule::build_subset(duration_sec, seed, textures.len())
            } else {
                AutonomousSchedule::build(duration_sec, seed, textures.len())
            })
        } else { None };
        // The D3D12 copy engine is built only for a schedule that contains a
        // copy-engine segment, after the D3D11 textures exist, on the same
        // selected adapter. Setup or pool-fit failure fails the start; there
        // is no silent fallback to D3D11 work or an inconclusive start.
        let copy_engine = if copy_engine_required(&autonomous) {
            let reported_total = adapter_description.DedicatedVideoMemory as u64;
            if !copy_pool_fits(reported_total) {
                return Err(BuildError {
                    reason: format!(
                        "the selected adapter cannot fit the D3D12 copy-engine pool: {} MiB of copy buffers must stay free beside the D3D11 workload and within one sixteenth of the {} MiB reported VRAM",
                        COPY_POOL_BYTES / (1024 * 1024), reported_total / (1024 * 1024)),
                    allocation: Some(allocation_summary(&plan, textures.len())),
                });
            }
            Some(d3d12_copy::CopyEngine::new(adapter).map_err(|reason| BuildError {
                reason,
                allocation: Some(allocation_summary(&plan, textures.len())),
            })?)
        } else {
            None
        };
        if let Some(schedule) = &autonomous {
            health.install_autonomous(schedule.clone(), autonomous_started);
        }
        if let Ok(mut slot) = health.curve_schedule.lock() { *slot = schedule.clone().map(|s| (s, duration_sec)); }

        let resources = Resources {
            device,
            context,
            queries,
            ring: FrameRing::new(FRAMES_IN_FLIGHT),
            vertex,
            pixel,
            sweep_pixel,
            alu_pixel,
            blend,
            band_staging,
            readback_queries,
            readback: ReadbackSlots::new(),
            pending: (0..PROBE_READBACK_SLOTS).map(|_| None).collect(),
            band_buffer,
            sweep_buffer,
            band_expected,
            alu,
            band: 0,
            // D3D11 zero-initialises a new buffer, so these match its contents.
            sweep_band: 0,
            sweep_column: 0,
            band_history: Vec::with_capacity(
                PROBE_LAG_SUBMISSIONS as usize + PROBE_BANDS_PER_CHECK),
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
            schedule,
            autonomous,
            autonomous_started,
            autonomous_segment: None,
            copy_engine,
            burst_gate: BurstGate::new(AUTONOMOUS_DEFAULT_SEED, 16, BURST_MIN_GAP_MS, BURST_MAX_GAP_MS),
            duration_sec,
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
    fn a_slow_submission_cadence_still_records_a_check_within_the_wall_gap() {
        // This models the band half of the cadence: the first submission has no
        // evicted band yet, so only a later due submission records a band check.
        // (The exact-ALU oracle has no warm-up: when it is built the first
        // readback is a real check and records itself in `Resources::submit`.)
        let interval = super::probe_interval_from(&json!({}));
        let tick = |cadence_ms: u64, span_ms: u64| -> Vec<u64> {
            let mut countdown = 0u64;
            let mut blended = false;
            let mut last_check: Option<u64> = None;
            let mut recorded = Vec::new();
            let mut at = 0u64;
            while at <= span_ms {
                if super::probe_due(countdown, last_check.map(|last| at - last)) {
                    countdown = interval;
                    if blended {
                        last_check = Some(at);
                        recorded.push(at);
                    }
                }
                countdown = countdown.saturating_sub(1);
                blended = true;
                at += cadence_ms;
            }
            recorded
        };

        // 700 ms submissions: a countdown-only probe would wait 8 submissions
        // (5.6 s). The wall-clock bound records a check well inside 2 s, and
        // every later gap stays within the bound plus one submission period
        // (a check can only run when a submission runs).
        let slow = tick(700, 10_000);
        assert_eq!(slow.first().copied(), Some(700), "no 8-submission wait to the first check");
        assert!(slow.iter().any(|at| *at <= 2000), "a check lands by ~2 s: {slow:?}");
        for pair in slow.windows(2) {
            let gap = pair[1] - pair[0];
            assert!(gap <= PROBE_MAX_GAP_MS + 700, "gap {gap} ms exceeds the bound: {slow:?}");
        }

        // The countdown still governs a fast cadence: at 90 ms the probes land
        // every 8 submissions (~720 ms), not on the 1.5 s wall clock.
        let fast = tick(90, 10_000);
        assert_eq!(fast.first().copied(), Some(90));
        assert_eq!(fast.get(1).copied(), Some(90 + interval * 90),
            "the interval, not the wall gap, drives the fast cadence: {fast:?}");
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
        // Built as a variable and extended below: two more keys inside the
        // literal would exceed the crate's macro recursion budget.
        let mut expected = json!({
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
            "workloadPeakBytesPerSec":WORKLOAD_DRAM_PEAK_BYTES_PER_SEC,
            // An idle workload plans nothing: a zero plan rate can never read as
            // a met plan by the host load gate.
            "workloadPlanUniqueBytesPerSec":0,
            // An idle workload is never inside a probe readback.
            "workloadProbeInFlight":false,"workloadProbeWaitMs":0,
            // The probe residency contract is published even with no
            // allocation: the mode and cadence are fixed, the reserved-target
            // count is zero until an allocation exists.
            "workloadProbeMode":PROBE_MODE,
            "workloadProbeLagSubmissions":PROBE_LAG_SUBMISSIONS,
            "workloadProbeBandsPerCheck":PROBE_BANDS_PER_CHECK,
            "workloadProbeVerificationTargets":0,
            // No allocation means no oracle: an idle status must never claim
            // exact-ALU coverage it did not measure.
            "workloadProbeComputeOracle":COMPUTE_ORACLE_NOT_MEASURED
        });
        // An idle workload has run no cadence, so it publishes the default and
        // a zero wait: an absent key must never read as "no probes".
        expected["workloadProbeInterval"] = json!(ARTIFACT_CHECK_INTERVAL);
        expected["workloadProbeWaitMsMax"] = json!(0);
        // One full (target, band) cycle over zero verification targets is
        // zero submissions and zero checks: published, never absent.
        expected["workloadProbeCycleSubmissions"] = json!(0);
        expected["workloadProbeCycleChecks"] = json!(0);
        expected["mode"] = Value::Null;
        expected["segmentIndex"] = json!(0);
        expected["segmentElapsedMs"] = json!(0);
        expected["segmentDwellMs"] = json!(0);
        expected["scheduleSeed"] = json!(AUTONOMOUS_DEFAULT_SEED);
        expected["segmentDraws"] = json!(0);
        expected["segmentCopies"] = Value::Null;
        expected["segmentUniqueBytes"] = json!(0);
        expected["segmentChecks"] = json!(0);
        expected["segmentErrors"] = json!(0);
        expected["autonomousSchedule"] = json!([]);
        assert_eq!(workload.status(), expected);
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
            probe: ProbePlan::of(283, COMPUTE_ORACLE_MODE), probe_interval: 1,
            plan_unique_bytes_per_sec: TickWork::plan(283).plan_unique_bytes_per_sec(283),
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
        // The probe window is published from the same health seam the submit
        // thread updates, so a status reader can attribute a blocking `Map` (a
        // driver that waits anyway) to the readback it is running.
        assert_eq!(status["workloadProbeInFlight"], json!(false));
        assert_eq!(status["workloadProbeWaitMs"], json!(0));
        // Residency evidence: a 283-target plan reserves all four verification
        // targets and reads them two submissions late.
        assert_eq!(status["workloadProbeMode"], json!(PROBE_MODE));
        assert_eq!(status["workloadProbeLagSubmissions"], json!(PROBE_LAG_SUBMISSIONS));
        assert_eq!(status["workloadProbeBandsPerCheck"], json!(PROBE_BANDS_PER_CHECK));
        assert_eq!(status["workloadProbeVerificationTargets"], json!(PROBE_VERIFICATION_TARGETS));
        health.begin_probe();
        let probing = active_workload_status(&active);
        assert_eq!(probing["workloadProbeInFlight"], json!(true));
        assert!(probing["workloadProbeWaitMs"].as_u64().unwrap() < PROBE_BUDGET_MS,
            "a fresh probe is inside the map budget");
        health.end_probe();
        let settled = active_workload_status(&active);
        assert_eq!(settled["workloadProbeInFlight"], json!(false));
        assert_eq!(settled["workloadProbeWaitMs"], json!(0));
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
    fn the_hang_deadline_is_five_seconds_inclusive() {
        assert_eq!(HANG_DEADLINE_MS, 5000);
        assert!(!hang_deadline_exceeded(0.0));
        assert!(!hang_deadline_exceeded(4999.0));
        assert!(!hang_deadline_exceeded(4999.999));
        assert!(hang_deadline_exceeded(5000.0), "5000 ms is the deadline, not the last safe instant");
        assert!(hang_deadline_exceeded(5000.001));
        // A non-finite age is not a hang: the clock failed, not the GPU.
        assert!(!hang_deadline_exceeded(f64::NAN));
        assert!(!hang_deadline_exceeded(f64::INFINITY));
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
        assert_eq!(work.verify_draws, 1, "one band-height pass writes the lagged probe band");
        assert_eq!(work.draw_calls(),
            BLEND_PASSES_PER_TICK + SWEEP_PASSES_PER_TICK + work.verify_draws);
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
        assert_eq!(single.verify_draws, 0, "no target is left to reserve");
        assert_eq!(TickWork::plan(SWEEP_READS_PER_PIXEL).sweep_draws, 0,
            "a sweep needs its eight sources distinct from the destination");
        assert_eq!(TickWork::plan(SWEEP_READS_PER_PIXEL + 1).sweep_draws, SWEEP_PASSES_PER_TICK);
        // The analytic minimum has no target to spare for the probe, and a
        // 13-target allocation is the first that can reserve all four.
        assert_eq!(TickWork::plan(SWEEP_READS_PER_PIXEL + 1).verify_draws, 0);
        assert_eq!(TickWork::plan(SWEEP_READS_PER_PIXEL + PROBE_VERIFICATION_TARGETS + 1).verify_draws, 1);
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

        let blend_ms = work.blend_dram_bytes() as f64 / BLEND_PLAN_BYTES_PER_SEC * 1000.0;
        let sweep_ms = work.sweep_dram_bytes() as f64 / SWEEP_PLAN_BYTES_PER_SEC * 1000.0;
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

    /// The ring is the load lever, and its stop tail has to stay bounded.
    ///
    /// Three in flight delivered a quarter of the plan: the engine emptied
    /// between submissions, so the depth - not the batch size - capped the
    /// window. Six doubles the queued work, and the window-end probe's readback
    /// is ordered behind every queued submission, so the drain is sized to the
    /// ring and the whole stop tail (queue + drain) has to fit the join
    /// deadline or `stop()` detaches a live submit thread.
    #[test]
    fn a_deeper_ring_doubles_the_queued_work_and_still_stops_inside_the_deadline() {
        let work = TickWork::plan(283);
        let period = work.planned_submission_period();
        assert!(period >= Duration::from_millis(100),
            "the plan period {period:?} must bridge a timer tick");
        assert_eq!(FRAMES_IN_FLIGHT, 6, "the ring depth is the load lever");
        let queued = period.mul_f64(FRAMES_IN_FLIGHT as f64);
        assert!(queued >= Duration::from_millis(900),
            "six queued submissions must hold ~0.94 s of work, got {queued:?}");
        // Throughput headroom: half of the ring still covers a Windows timer
        // tick many times over, so a late wake-up cannot drain the engine.
        let half_ring = period.mul_f64((FRAMES_IN_FLIGHT / 2) as f64);
        assert!(half_ring >= Duration::from_millis(10) * 10,
            "half the ring {half_ring:?} must outlast the timer tick");
        // The stop tail: the window-end drain covers the queued submissions and
        // the pair fits the join deadline with room for the thread to exit.
        assert!(super::probe_stop_drain() >= queued,
            "the drain {:?} must cover the queued {queued:?}", super::probe_stop_drain());
        assert!(queued + super::probe_stop_drain() < WORKLOAD_STOP_DEADLINE,
            "the stop tail must fit inside {WORKLOAD_STOP_DEADLINE:?}");
        // The probe cadence is unchanged by the depth: a check still lands
        // inside one submission or the wall-clock gap, never behind the ring.
        assert!(PROBE_MAX_GAP_MS as u64 >= period.as_millis() as u64);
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
        // The four reserved verification targets carry no blend/sweep traffic,
        // so the DRAM-comparable set is the 508 traffic targets. At tick 0 the
        // sweep reads all of them and writes targets 0..127; the blend's 96
        // targets and their neighbours fall inside that set.
        let traffic = MAX_TEXTURE_COUNT - PROBE_VERIFICATION_TARGETS;
        assert_eq!(unique_full,
            (traffic as u64 + SWEEP_PASSES_PER_TICK as u64) * TEXTURE_BYTES);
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
    fn the_sweep_phase_touches_every_traffic_target_and_never_a_verification_target() {
        // Every allocation the soak plan can produce, up to the 512-target cap.
        for count in [SWEEP_READS_PER_PIXEL + 1, 16, 89, 283, 376, MAX_TEXTURE_COUNT] {
            let work = TickWork::plan(count);
            assert_eq!(work.sweep_draws, SWEEP_PASSES_PER_TICK);
            let traffic = traffic_target_count(count);
            let mut touched = vec![false; count];
            for pass in 0..work.sweep_draws {
                let target = sweep_target_index(pass, 11, count, &work);
                assert!(target < traffic, "count={count} swept a verification target");
                touched[target] = true;
                let mut sources: Vec<usize> = Vec::with_capacity(SWEEP_READS_PER_PIXEL);
                for read in 0..SWEEP_READS_PER_PIXEL {
                    let source = sweep_source_index(target, read, count);
                    assert_ne!(source, target, "a sweep may not sample its own destination");
                    assert!(source < traffic, "count={count} read a verification target");
                    assert!(!sources.contains(&source), "one pass, eight distinct sources");
                    sources.push(source);
                    touched[source] = true;
                }
            }
            // The sweep covers every traffic target and nothing else.
            assert!(touched[..traffic].iter().all(|touched| *touched),
                "count={count} left a traffic target untouched by the sweep");
            assert!(touched[traffic..].iter().all(|touched| !*touched),
                "count={count} swept a reserved verification target");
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
    }

    /// AC2/H4: a slot is never reused while its query is unsignalled, and the
    /// ring stays at its cap however long the window runs. A third outstanding
    /// readback is refused (the submission skips it) instead of overwriting a
    /// staging texture the GPU is still copying into.
    #[test]
    fn a_readback_slot_is_never_reused_while_its_query_is_unsignalled() {
        let mut slots = super::ReadbackSlots::new();
        assert!(slots.is_empty());
        let first = slots.claim().expect("a free slot takes the first readback");
        let second = slots.claim().expect("the second slot takes the next readback");
        assert_ne!(first, second, "two outstanding readbacks never share a slot");
        assert_eq!(slots.occupied(), PROBE_READBACK_SLOTS);
        assert_eq!(slots.claim(), None, "an unsignalled readback is never overwritten");
        // A slot becomes reusable only by completing, and only that slot is
        // handed back: the other readback keeps its own staging bytes.
        slots.release(first);
        assert_eq!(slots.occupied(), PROBE_READBACK_SLOTS - 1);
        assert_eq!(slots.claim(), Some(first));
        slots.release(first);
        slots.release(second);
        assert!(slots.is_empty());
        // An out-of-range release is ignored, never a panic on a wedged device.
        slots.release(PROBE_READBACK_SLOTS + 3);
        assert!(slots.is_empty());
    }

    /// AC2/H4 over a whole soak: one probe per submission for the longest
    /// window the UI offers (876 s at the planned ~156 ms submission is ~5 615
    /// submissions). A readback lands two submissions after it is issued, so
    /// the ring is at its cap in the steady state and never grows with time.
    #[test]
    fn the_readback_ring_stays_at_its_cap_over_a_full_soak() {
        let mut slots = super::ReadbackSlots::new();
        let mut issued_at: Vec<Option<u64>> = vec![None; PROBE_READBACK_SLOTS];
        let mut issued = 0u64;
        let mut completed = 0u64;
        for submission in 0..5_615u64 {
            for slot in 0..PROBE_READBACK_SLOTS {
                // A readback lands about two submissions after it was issued
                // (the query is ended right after its copies).
                if issued_at[slot].is_some_and(|at| submission >= at + 2) {
                    slots.release(slot);
                    issued_at[slot] = None;
                    completed += 1;
                }
            }
            if let Some(slot) = slots.claim() {
                issued_at[slot] = Some(submission);
                issued += 1;
            }
            assert!(slots.occupied() <= PROBE_READBACK_SLOTS,
                "the outstanding-readback cap must not grow with the window");
        }
        assert!(issued > 2_000 && completed > 2_000, "issued {issued} completed {completed}");
        assert_eq!(issued - completed, slots.occupied() as u64,
            "every issued readback is either completed or still in flight");
    }

    /// AC2: a readback that never signals is a stall with the same reason a
    /// frozen submitter gets, never a silent pass and never a mismatch. The stop
    /// path's drain is a fraction of the stop deadline, so stopping a run never
    /// waits on the card (AC4).
    #[test]
    fn a_readback_past_the_probe_budget_is_a_stall_and_the_stop_drain_is_bounded() {
        assert!(!super::probe_overdue(0), "a fresh readback is not overdue");
        assert!(!super::probe_overdue(PROBE_BUDGET_MS - 1));
        assert!(super::probe_overdue(PROBE_BUDGET_MS), "the budget is inclusive");
        assert!(super::probe_overdue(PROBE_BUDGET_MS * 12));
        assert!(super::probe_stop_drain() < WORKLOAD_STOP_DEADLINE,
            "the window-end drain must leave the join room inside the stop deadline");
    }

    /// AC5/H6/H7: the host load gate. A window that never stressed the card
    /// cannot be promoted, and the predicate is fail-closed: a missing or
    /// non-finite measurement fails its floor instead of passing it.
    #[test]
    fn the_validation_load_gate_fails_closed_on_every_floor() {
        // The plan's own unique rate for the reference allocation: the byte
        // floor is a RATIO of this, never an absolute number.
        let plan = TickWork::plan(283).plan_unique_bytes_per_sec(283);
        assert!(plan > 0.0, "the plan must size a unique-bytes rate");
        let healthy = ValidationLoad {
            artifact_checks: 0,
            plan_intensity_fraction: 1.0,
            checks_per_sec: 8.0,
            unique_bytes_per_sec: plan,
            plan_bytes_per_sec: plan,
            frames_in_flight: FRAMES_IN_FLIGHT as f64,
            mean_power_w: Some(210.0),
            power_limit_w: Some(217.0),
            mean_util_pct: Some(97.0),
        };
        assert_eq!(super::validation_load_gate(&healthy), None);
        // Exactly on each floor passes; just under it does not.
        let on_the_floors = ValidationLoad {
            artifact_checks: 0,
            plan_intensity_fraction: 1.0,
            checks_per_sec: VALIDATION_MIN_CHECKS_PER_SEC,
            unique_bytes_per_sec: plan * VALIDATION_MIN_UNIQUE_PLAN_RATIO,
            plan_bytes_per_sec: plan,
            frames_in_flight: VALIDATION_MIN_FRAMES_IN_FLIGHT,
            mean_power_w: Some(100.0 * VALIDATION_MIN_POWER_FRACTION),
            power_limit_w: Some(100.0),
            mean_util_pct: Some(VALIDATION_MIN_UTIL_PCT),
        };
        assert_eq!(super::validation_load_gate(&on_the_floors), None, "{on_the_floors:?}");
        for (window, floor) in [
            (ValidationLoad { checks_per_sec: 3.9, ..healthy }, "checksPerSec"),
            (ValidationLoad {
                unique_bytes_per_sec: plan * (VALIDATION_MIN_UNIQUE_PLAN_RATIO - 0.01),
                ..healthy
            }, "workloadUniqueBytesPerSec"),
            (ValidationLoad { frames_in_flight: 1.0, ..healthy }, "workloadFramesInFlight"),
            (ValidationLoad {
                mean_power_w: Some(217.0 * (VALIDATION_MIN_POWER_FRACTION - 0.01)),
                ..healthy
            }, "meanPowerW"),
            (ValidationLoad { mean_util_pct: Some(VALIDATION_MIN_UTIL_PCT - 0.1), ..healthy },
                "gpuUtilPct"),
        ] {
            assert_eq!(super::validation_load_gate(&window), Some(floor), "{window:?}");
        }
        // The regression this closes: a padded window drew ~52 W on a ~217 W
        // limit at ~42 % utilization while delivering ~112 GB/s - a quarter of
        // the plan and a quarter of the limit - and used to pass the old
        // absolute 50 GB/s byte floor, recording an LKG and completing the lease
        // for a card nobody had loaded.
        let padded = ValidationLoad {
            artifact_checks: 0,
            plan_intensity_fraction: 1.0,
            checks_per_sec: 6.0,
            unique_bytes_per_sec: 112_000_000_000.0,
            plan_bytes_per_sec: plan,
            frames_in_flight: 3.0,
            mean_power_w: Some(52.0),
            power_limit_w: Some(217.0),
            mean_util_pct: Some(42.0),
        };
        assert!(super::validation_load_gate(&padded).is_some(),
            "an idle-power window must not be certified");
        assert_eq!(super::validation_load_gate(&padded), Some("meanPowerW"));
        // A plan-rate, limit-drawing window is exactly what the gate admits.
        assert_eq!(super::validation_load_gate(&ValidationLoad {
            mean_power_w: Some(214.0), ..healthy
        }), None);
        // Fail-closed: an absent plan, a zero plan, an unmeasured utilization and
        // a non-finite measurement each fail their own floor.
        for missing in [f64::NAN, f64::NEG_INFINITY, 0.0] {
            assert!(super::validation_load_gate(&ValidationLoad {
                checks_per_sec: missing, ..healthy }).is_some(), "{missing}");
            assert!(super::validation_load_gate(&ValidationLoad {
                unique_bytes_per_sec: missing, ..healthy }).is_some(), "{missing}");
            assert!(super::validation_load_gate(&ValidationLoad {
                frames_in_flight: missing, ..healthy }).is_some(), "{missing}");
            assert!(super::validation_load_gate(&ValidationLoad {
                plan_bytes_per_sec: missing, ..healthy }).is_some(),
                "a window without a plan cannot meet its plan ({missing})");
        }
        assert_eq!(super::validation_load_gate(&ValidationLoad {
            mean_util_pct: None, ..healthy }), Some("gpuUtilPct"),
            "an unmeasured utilization is not a pass");
        assert_eq!(super::validation_load_gate(&ValidationLoad {
            mean_power_w: None, ..healthy }), Some("meanPowerW"),
            "an unmeasured power is not a load");
        // A percent-shaped limit has no watts to compare: the power floor is
        // skipped and the utilization floor carries the evidence.
        assert_eq!(super::validation_load_gate(&ValidationLoad {
            mean_power_w: None, power_limit_w: None, ..healthy }), None);
    }

    /// AC7: the report's telemetry comes from the same health seam the submit
    /// thread updates, so the cadence and the worst probe wait survive the run.
    #[test]
    fn the_status_publishes_the_probe_cadence_and_its_worst_wait() {
        let health = Arc::new(WorkloadHealth::new());
        health.record_probe_wait(180);
        health.record_probe_wait(2_400);
        health.record_probe_wait(12);
        assert_eq!(health.probe_wait_ms_max(), 2_400, "the maximum never decreases");
        let active = ActiveWorkload {
            stop: Arc::new(AtomicBool::new(false)), handle: None, adapter_luid: "0:1".into(),
            tick: Arc::new(AtomicU64::new(0)), errors: Arc::new(AtomicU64::new(0)),
            draws: Arc::new(AtomicU64::new(0)), copies: Arc::new(AtomicU64::new(0)),
            frames: Arc::new(AtomicU64::new(FRAMES_IN_FLIGHT as u64)),
            sweeps: Arc::new(AtomicU64::new(0)),
            bytes: Arc::new(AtomicU64::new(0)),
            bandwidth: Arc::new(AtomicU64::new(0)),
            unique: Arc::new(AtomicU64::new(0)),
            unique_bandwidth: Arc::new(AtomicU64::new(0)),
            health: health.clone(), last_error: Arc::new(Mutex::new(None)), allocation: json!({}),
            probe: ProbePlan::of(283, COMPUTE_ORACLE_MODE), probe_interval: 1,
            plan_unique_bytes_per_sec: TickWork::plan(283).plan_unique_bytes_per_sec(283),
        };
        let status = active_workload_status(&active);
        assert_eq!(status["workloadProbeInterval"], json!(1));
        assert_eq!(status["workloadProbeWaitMsMax"], json!(2_400));
        // The live in-flight window keeps its existing meaning; the maximum is
        // the additive figure a stored run is diagnosed from.
        assert_eq!(status["workloadProbeInFlight"], json!(false));
        assert_eq!(status["workloadProbeWaitMs"], json!(0));
        assert!(health.probe_wait_ms_max() < PROBE_BUDGET_MS * 2);
        // An OVERDUE readback publishes its own issue time, so `waitMs` reads
        // past the budget and the run controller cannot exempt it as a
        // healthy map window (AC2: a dead probe becomes `workload-stalled`).
        let overdue = Arc::new(WorkloadHealth::new());
        overdue.mark_probe_overdue(Instant::now() - Duration::from_millis(PROBE_BUDGET_MS + 500));
        assert!(overdue.probe_in_flight());
        assert!(overdue.probe_wait_ms() >= PROBE_BUDGET_MS,
            "an overdue readback must read past the budget, not reset it");
        assert!(super::probe_overdue(overdue.probe_wait_ms()));
        overdue.end_probe();
        assert!(!overdue.probe_in_flight());
        assert_eq!(overdue.probe_wait_ms(), 0);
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
    fn the_artifact_band_rotates_over_the_verification_targets_only() {
        for tick in 0..100u64 {
            let band = artifact_band_start(tick);
            assert_eq!(band % ARTIFACT_BAND_HEIGHT, 0, "band must stay aligned");
            assert!(band + ARTIFACT_BAND_HEIGHT <= TEXTURE_HEIGHT);
        }
        // The band pass rotates over the reserved tail: four submissions fill
        // all four targets, and no traffic index is ever chosen.
        let count = 283;
        let mut written = vec![false; count];
        for tick in 0..(PROBE_VERIFICATION_TARGETS as u64 * 2) {
            let target = verification_target_index(tick, count).expect("283 targets reserve four");
            assert!(is_verification_target_index(target, count),
                "tick {tick} wrote a band onto a traffic target");
            written[target] = true;
        }
        assert_eq!(written[..traffic_target_count(count)].iter().filter(|w| **w).count(), 0);
        assert_eq!(written.iter().filter(|w| **w).count(), PROBE_VERIFICATION_TARGETS,
            "the rotation visits every verification target");
        // A subsequent band pass over the same target rewrites (not folds) the
        // band, and consecutive bands do not overlap, so a lagged record still
        // describes the exact bytes it wrote for any lag below the band count.
        for tick in 0..200u64 {
            let next = artifact_band_start(tick + 1);
            let here = artifact_band_start(tick);
            assert!(next + ARTIFACT_BAND_HEIGHT <= here
                || here + ARTIFACT_BAND_HEIGHT <= next
                || (next == 0 && here >= TEXTURE_HEIGHT - ARTIFACT_BAND_HEIGHT * 2),
                "tick {tick}: bands {here} and {next} must not overlap");
        }
        // Allocations too small to spare a target report no verification target.
        assert_eq!(verification_target_index(0, SWEEP_READS_PER_PIXEL + 1), None);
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

    /// AC2: the verification set is a hard exclusion, for every allocation the
    /// soak plan can produce. Both the sweep (destination and sources), the
    /// copies (source and destination), the clears and the blend rotation take
    /// their modulus from the traffic count, so none of them can name a
    /// reserved index.
    #[test]
    fn the_verification_targets_are_never_selected_by_any_traffic_index() {
        for count in 9usize..=MAX_TEXTURE_COUNT {
            let work = TickWork::plan(count);
            let reserved = verification_target_count(count);
            let traffic = traffic_target_count(count);
            assert_eq!(traffic + reserved, count, "count={count} lost a target");
            assert!(reserved <= PROBE_VERIFICATION_TARGETS);
            assert!(traffic >= SWEEP_READS_PER_PIXEL + 1,
                "count={count} left the sweep fewer than nine targets");
            let reserved_set: Vec<usize> = (traffic..count).collect();
            let passes = SWEEP_PASSES_PER_TICK.max(work.copies)
                .max(work.clears).max(work.blend_draws);
            for tick in [0u64, 1, 7, 41, 283, 10_000] {
                for pass in 0..=passes {
                    let target = sweep_target_index(pass, tick, count, &work);
                    assert!(!reserved_set.contains(&target),
                        "count={count} tick={tick} pass={pass}: sweep wrote a verification target");
                    for read in 0..SWEEP_READS_PER_PIXEL {
                        let source = sweep_source_index(target, read, count);
                        assert!(!reserved_set.contains(&source),
                            "count={count} tick={tick}: sweep read a verification target");
                    }
                    let copy_source = copy_source_index(pass, tick, count);
                    let copy_dest = copy_dest_index(copy_source, count);
                    assert!(!reserved_set.contains(&copy_source),
                        "count={count} tick={tick}: copy read a verification target");
                    assert!(!reserved_set.contains(&copy_dest),
                        "count={count} tick={tick}: copy wrote a verification target");
                    assert!(!reserved_set.contains(&clear_target_index(pass, tick, count)),
                        "count={count} tick={tick}: clear wiped a verification target");
                    assert!(!reserved_set.contains(&blend_target_index(pass, tick, count)),
                        "count={count} tick={tick}: blend folded a verification target");
                }
            }
        }
    }

    /// AC3: the probe reads band(t-2) — never the band the previous submission
    /// wrote — and the expectation is band-relative, so the lagged band is
    /// compared against exactly the bytes a fresh band would be.
    #[test]
    fn the_lagged_probe_reads_band_two_submissions_back_with_the_fresh_expectation() {
        let history: Vec<BandRecord> = (0..8u64).map(|tick| BandRecord {
            tick,
            target: verification_target_index(tick, 283).expect("283 targets reserve four"),
            band_start: artifact_band_start(tick),
        }).collect();
        let records = lagged_probe_records(&history, 7);
        assert_eq!(records.len(), PROBE_BANDS_PER_CHECK);
        assert_eq!(records[0].tick, 5, "the newest readable band is t-2, not t-1");
        assert!(records.iter().all(|record| 7 - record.tick >= PROBE_LAG_SUBMISSIONS));
        // The check's bands cover the whole verification set, newest lag first.
        let mut targets: Vec<usize> = records.iter().map(|record| record.target).collect();
        targets.sort_unstable();
        targets.dedup();
        assert_eq!(targets,
            (traffic_target_count(283)..283).collect::<Vec<usize>>(),
            "one readback must cover every verification target");

        // The oracle is the unchanged band pattern: identical for any band row.
        let expected = artifact_band_expected();
        let pitch = (TEXTURE_WIDTH * 4) as u32;
        let mut mapped = vec![0u8; pitch as usize * ARTIFACT_BAND_HEIGHT as usize * records.len()];
        for index in 0..records.len() {
            let start = index * ARTIFACT_BAND_HEIGHT as usize * pitch as usize;
            mapped[start..start + expected.len()].copy_from_slice(&expected);
        }
        assert_eq!(lagged_band_mismatched_bytes(&records, &expected, pitch, &mapped, false), 0,
            "the lagged bands carry the same expected bytes as a fresh band");
        for record in &records {
            assert!(record.band_start + ARTIFACT_BAND_HEIGHT <= TEXTURE_HEIGHT,
                "band {} runs off the target", record.band_start);
        }
        // A lag of one would read the band the previous submission just wrote;
        // the pure selector must never return it.
        assert!(lagged_probe_records(&history, 1).is_empty(),
            "the first submissions have no evicted band to read");
    }

    /// AC1: one wrong byte in a lagged band is one artifact error, and that
    /// verdict stops the submit loop. The fake health seam is the same counter
    /// path the GPU submit thread uses, so the chain
    /// readback -> compare -> counter -> stop is provable without a device.
    #[test]
    fn one_corrupted_lagged_band_records_one_artifact_error_and_stops_the_workload() {
        let history: Vec<BandRecord> = (0..8u64).map(|tick| BandRecord {
            tick,
            target: verification_target_index(tick, 283).expect("283 targets reserve four"),
            band_start: artifact_band_start(tick),
        }).collect();
        let records = lagged_probe_records(&history, 7);
        let expected = artifact_band_expected();
        let pitch = (TEXTURE_WIDTH * 4) as u32;
        let band_bytes = pitch as usize * ARTIFACT_BAND_HEIGHT as usize;
        let mut mapped = vec![0u8; band_bytes * records.len()];
        for index in 0..records.len() {
            mapped[index * band_bytes..(index + 1) * band_bytes].copy_from_slice(&expected);
        }
        // A single flipped byte in the second lagged band: what a misclocked
        // memory write looks like on one surface.
        let mut corrupted = mapped.clone();
        corrupted[band_bytes + 3] ^= 0xff;
        assert_eq!(lagged_band_mismatched_bytes(&records, &expected, pitch, &corrupted, false), 1,
            "one wrong byte is exactly one mismatched byte");
        // The debug-only injector flips one expected byte of the first band, so
        // the fault-injection chain still reports one corrupted band.
        assert_eq!(lagged_band_mismatched_bytes(&records, &expected, pitch, &mapped, true), 1);

        let health = WorkloadHealth::new();
        assert_eq!(lagged_band_mismatched_bytes(&records, &expected, pitch, &mapped, false), 0,
            "a clean readback is a clean check");
        assert!(!record_probe_verdict(&health, false), "a clean check stops nothing");
        assert_eq!(health.artifact_error_count(), 0);
        // One corrupted readback: exactly one counter, and the submit loop is
        // told to stop (it maps the boolean to Submit::ArtifactMismatch, and
        // that branch breaks the loop).
        let stop = record_probe_verdict(&health, true);
        assert!(stop, "a corrupted band must stop the workload");
        assert_eq!(health.artifact_error_count(), 1, "one check, one counter");
        // A second check would count again, but the loop is already gone: the
        // single abort path is what keeps one corruption at one error.
        assert!(WorkloadHealth::new().artifact_checks() == 0,
            "checks are recorded by the readback, not by the verdict");
    }

    /// AC1 attribution: a corrupted band names the target/band/tick it came
    /// from, and the first failure is kept even when a later check fails.
    #[test]
    fn a_band_failure_is_attributed_to_the_target_band_and_tick() {
        let history: Vec<BandRecord> = (0..8u64).map(|tick| BandRecord {
            tick,
            target: verification_target_index(tick, 283).expect("283 targets reserve four"),
            band_start: artifact_band_start(tick),
        }).collect();
        let records = lagged_probe_records(&history, 7);
        let expected = artifact_band_expected();
        let pitch = (TEXTURE_WIDTH * 4) as u32;
        let band_bytes = pitch as usize * ARTIFACT_BAND_HEIGHT as usize;
        let mut mapped = vec![0u8; band_bytes * records.len()];
        for index in 0..records.len() {
            mapped[index * band_bytes..(index + 1) * band_bytes].copy_from_slice(&expected);
        }
        mapped[band_bytes + 3] ^= 0xff;
        let (record, bytes) = first_mismatched_band(&records, &expected, pitch, &mapped, false)
            .expect("the second band is corrupted");
        assert_eq!(record, records[1], "the attribution names the corrupted band's record");
        assert_eq!(bytes, 1);

        let health = WorkloadHealth::new();
        assert!(health.artifact_failure().is_none());
        health.record_artifact_failure(json!({
            "bandProbeFailed": true, "aluOracleFailed": false,
            "bandProbeMismatchedBytes": 1, "target": record.target,
            "bandStart": record.band_start, "bandTick": record.tick, "tick": 7, "seed": 42,
        }));
        health.record_artifact_failure(json!({"aluOracleFailed": true}));
        let failure = health.artifact_failure().expect("the first failure is kept");
        assert_eq!(failure["bandProbeFailed"], json!(true));
        assert_eq!(failure["target"], json!(record.target));
        assert_eq!(failure["bandTick"], json!(record.tick));
        assert_eq!(failure["aluOracleFailed"], json!(false),
            "a later failure never overwrites the first attribution: {failure}");
    }

    /// The coverage unit: 47 band positions x 4 verification targets = 188
    /// submissions. Consecutive checks OVERLAP in 3 of their 4 bands, so 47
    /// checks read only ~50 distinct pairs - the check count is
    /// 188 - 4 + 1 = 185, not 188/4.
    #[test]
    fn a_full_probe_cycle_needs_one_check_per_pair_beyond_the_first_overlap() {
        let plan = ProbePlan::of(283, COMPUTE_ORACLE_MODE);
        assert_eq!(plan.verification_targets, 4);
        assert_eq!(plan.cycle_submissions, 188);
        assert_eq!(plan.cycle_checks, 185);
        assert_ne!(plan.cycle_checks, plan.cycle_submissions.div_ceil(plan.bands_per_check as u64),
            "one check per band would count overlapping reads as new pairs");
        assert_eq!(ARTIFACT_BAND_POSITIONS, 47);
        // No reserved target means no cycle to claim: a small allocation must
        // not publish a coverage unit it cannot exercise.
        let small = ProbePlan::of(SWEEP_READS_PER_PIXEL + 1, COMPUTE_ORACLE_NOT_MEASURED);
        assert_eq!(small.verification_targets, 0);
        assert_eq!(small.cycle_submissions, 0);
        assert_eq!(small.cycle_checks, 0);
    }

    /// The CPU expectation IS the oracle: a second implementation with 64-bit
    /// arithmetic and explicit masking must agree byte-exactly with
    /// `alu_oracle_pixel` for a wide grid of pixel ids and seeds, and the seeded
    /// expectation must change when the seed changes.
    #[test]
    fn the_alu_oracle_expectation_is_a_pure_byte_exact_function_of_the_pixel_id() {
        let mask = |value: u64| (value & 0xffff_ffff) as u32;
        let reference = |x: u32, y: u32, seed: u32| -> [u8; 4] {
            let mut h = mask(x as u64 * ALU_MUL_X as u64
                + y as u64 * ALU_MUL_Y as u64 + seed as u64);
            h = mask((h ^ (h >> 16)) as u64);
            h = mask(h as u64 * ALU_MUL_C as u64);
            h = mask((h ^ (h >> 15)) as u64);
            h = mask(h as u64 * ALU_MUL_D as u64);
            h = mask((h ^ (h >> 16)) as u64);
            let a = mask(x as u64 + 7 * y as u64 + seed as u64);
            let mut b = mask(x as u64 * y as u64 + seed as u64 * 13 + 101);
            b = mask(b as u64 ^ (b as u64 >> 7));
            let mut c = mask((x as u64 + 1) * ALU_MUL_E as u64 + (y as u64 + 1) * 40_503);
            c = mask(c as u64 ^ ((c as u64) << 13));
            let d = mask(h as u64 + a as u64 * 3 + b as u64 + c as u64);
            [d as u8, (d >> 8) as u8, (d >> 16) as u8, (d >> 24) as u8]
        };
        let seeds = [0u32, 1, 0xdead_beef, alu_oracle_seed(41), alu_oracle_seed(1_000_000)];
        let xs = [0u32, 1, 2, 63, 64, 127, 255, ALU_ORACLE_WIDTH - 1];
        let ys = [0u32, 1, 2, 31, 63, ALU_ORACLE_HEIGHT - 1];
        for seed in seeds {
            for &x in &xs {
                for &y in &ys {
                    assert_eq!(alu_oracle_pixel(x, y, seed), reference(x, y, seed),
                        "pixel ({x},{y}) seed {seed:#010X} must match the reference chain");
                }
            }
            let expected = alu_oracle_expected(seed);
            assert_eq!(expected.len(), (ALU_ORACLE_WIDTH * ALU_ORACLE_HEIGHT * 4) as usize);
            // First and last pixels land at their exact offsets (row-major RGBA).
            let last = ALU_ORACLE_HEIGHT as usize - 1;
            let last_x = ALU_ORACLE_WIDTH as usize - 1;
            let last_offset = (last * ALU_ORACLE_WIDTH as usize + last_x) * 4;
            assert_eq!(&expected[..4], &reference(0, 0, seed));
            assert_eq!(&expected[last_offset..last_offset + 4],
                &reference(last_x as u32, last as u32, seed));
        }
        // The seed really drives the value: two checks must not compare the same
        // bytes, or a stuck operand would look clean forever.
        assert_ne!(alu_oracle_expected(alu_oracle_seed(7)), alu_oracle_expected(alu_oracle_seed(8)));
        assert_ne!(alu_oracle_seed(7), alu_oracle_seed(8));
        assert_eq!(alu_oracle_seed(7), alu_oracle_seed(7), "the seed is deterministic");
        // And the expectation is not a degenerate constant.
        let expected = alu_oracle_expected(alu_oracle_seed(7));
        let distinct: std::collections::HashSet<u8> =
            expected.chunks(4).map(|pixel| pixel[0]).collect();
        assert!(distinct.len() > 16, "the oracle must not collapse to a few values: {distinct:?}");
    }

    /// The generated HLSL and the CPU function are one formula: every
    /// multiplier is formatted from the same Rust constant, the integer
    /// operation sequence is present, and no float ALU can sneak into the chain.
    #[test]
    fn the_alu_oracle_shader_is_generated_from_the_same_constants_as_the_expectation() {
        let source = d3d::alu_oracle_shader_source();
        for constant in [ALU_MUL_X, ALU_MUL_Y, ALU_MUL_C, ALU_MUL_D, ALU_MUL_E] {
            assert!(source.contains(&format!("{constant:#010X}")),
                "the shader must use {constant:#010X} from the CPU constants");
        }
        assert!(source.contains("uint4 main(VSOut input) : SV_Target"),
            "the oracle must return integer components, never a UNORM float4");
        assert!(source.contains("uint x = uint(input.position.x);"),
            "the pixel id must come from SV_Position, not uv");
        assert!(source.contains(&format!("h ^= h >> {ALU_SHIFT_HI}u;"))
            && source.contains("h *= ")
            && source.contains(&format!("h ^= h >> {ALU_SHIFT_MID}u;")),
            "the hash chain must use the same shift constants as the CPU");
        assert!(source.contains(&format!("b ^= b >> {ALU_SHIFT_B}u;")));
        assert!(source.contains(&format!("c ^= c << {ALU_SHIFT_C}u;")));
        assert!(source.contains(&format!("x + {ALU_Y_TERM}u * y + g_seed;")));
        assert!(source.contains(&format!("g_seed * {ALU_SEED_TERM}u + {ALU_BIAS}u;")));
        assert!(source.contains(&format!("(y + 1u) * {ALU_Y_STRIDE}u;")));
        assert!(source.contains("result.x = d & 0xFFu;")
            && source.contains("result.y = (d >> 8u) & 0xFFu;")
            && source.contains("result.z = (d >> 16u) & 0xFFu;")
            && source.contains("result.w = d >> 24u;"),
            "the four bytes must be the 32-bit result, not a scaled float");
        assert!(!source.contains(".Sample("), "the oracle reads no filtered texture");
        assert!(!source.contains("frac("), "no float ALU in the oracle chain");
        assert!(!source.contains("g_input"), "the oracle samples nothing at all");
    }

    #[test]
    #[cfg(windows)]
    fn the_alu_oracle_shader_compiles_offline() {
        // D3DCompile is CPU-side: this proves the oracle HLSL is valid without a
        // device or a GPU.
        let source = d3d::alu_oracle_shader_source();
        let code = d3d::compile(&source, "main", windows::core::s!("main"), windows::core::s!("ps_5_0"))
            .expect("the exact-ALU oracle shader must compile");
        assert!(!code.is_empty(), "the oracle shader must produce bytecode");
    }

    /// Builds the oracle's own UINT staging map: exactly ALU_ORACLE_HEIGHT rows of
    /// `pitch` bytes (the driver may pad a row beyond its 1024 content bytes).
    /// A wrong pitch or offset is caught by the compare.
    fn staged_oracle(expected: &[u8], pitch: u32) -> Vec<u8> {
        let mut mapped = vec![0u8; pitch as usize * ALU_ORACLE_HEIGHT as usize];
        let row_bytes = ALU_ORACLE_WIDTH as usize * 4;
        for row in 0..ALU_ORACLE_HEIGHT as usize {
            let got = row * pitch as usize;
            let want = row * row_bytes;
            mapped[got..got + row_bytes].copy_from_slice(&expected[want..want + row_bytes]);
        }
        mapped
    }

    /// AC1 for the ALU oracle: a healthy readback is 0 mismatches, one taught-wrong
    /// byte is exactly one, and the verdict travels the same one-counter,
    /// abort-the-window path the lagged bands use. The `artifact-error` label
    /// itself is the runtime's existing mapping of a non-zero artifact count.
    #[test]
    fn a_wrong_alu_expectation_is_one_artifact_error_and_stops_the_window() {
        let seed = alu_oracle_seed(11);
        let expected = alu_oracle_expected(seed);
        // The D3D11 row pitch is at least the 1024 content bytes of a row and may
        // be padded; both must compare correctly.
        for pitch in [(ALU_ORACLE_WIDTH * 4) as u32, (ALU_ORACLE_WIDTH * 4 + 256) as u32] {
            let mapped = staged_oracle(&expected, pitch);
            assert_eq!(alu_oracle_mismatched_bytes(&expected, pitch, &mapped, false), 0,
                "a healthy oracle readback is always clean (pitch {pitch})");
            // A single wrong byte: what a miscomputed integer lane looks like.
            let mut corrupted = mapped.clone();
            let at = 9 * pitch as usize + 4 * 17 + 2;
            corrupted[at] ^= 0x01;
            assert_eq!(alu_oracle_mismatched_bytes(&expected, pitch, &corrupted, false), 1,
                "one wrong byte is exactly one ALU mismatch (pitch {pitch})");
            // The debug-only injector teaches the check one wrong expected byte,
            // so the fault-injection chain also trips on the oracle.
            assert_eq!(alu_oracle_mismatched_bytes(&expected, pitch, &mapped, true), 1,
                "ARC_STABILITY_FAULT_INJECT must trip the oracle too (pitch {pitch})");
            // A map shorter than the oracle can never look clean: the missing
            // rows are read as mismatches, never as agreement.
            let short = &mapped[..pitch as usize * 8];
            assert_eq!(alu_oracle_mismatched_bytes(&expected, pitch, short, false),
                (ALU_ORACLE_HEIGHT as u64 - 8) * ALU_ORACLE_WIDTH as u64,
                "a short readback counts every missing pixel (pitch {pitch})");
        }

        // One mismatch is one artifact counter and one stop verdict, exactly like
        // the band path: `submit` maps that boolean to `Submit::ArtifactMismatch`,
        // so the submit loop breaks and the runtime finishes the run with
        // `artifact-error`.
        let health = WorkloadHealth::new();
        assert!(!record_probe_verdict(&health, false));
        assert_eq!(health.artifact_error_count(), 0);
        assert!(record_probe_verdict(&health, true), "a wrong ALU result must stop the window");
        assert_eq!(health.artifact_error_count(), 1, "one check, one counter");
    }

    /// BLOCKING-fix seam: the oracle is read from its OWN `R8G8B8A8_UINT` staging
    /// texture, never copied into the UNORM band staging texture. The copy is a
    /// full-resource `CopyResource`, which is only valid when both descriptions
    /// match exactly; this test pins the descriptions so a cross-format copy
    /// cannot be reintroduced.
    #[test]
    #[cfg(windows)]
    fn the_oracle_readback_uses_its_own_uint_staging_texture() {
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UINT, DXGI_FORMAT_R8G8B8A8_UNORM};
        let target = d3d::oracle_texture_desc();
        let staging = d3d::oracle_staging_desc();
        let bands = d3d::band_staging_desc();
        assert_eq!(target.Format, DXGI_FORMAT_R8G8B8A8_UINT);
        assert_eq!(staging.Format, target.Format,
            "the oracle copy must be UINT -> UINT; a UNORM destination is an invalid copy");
        assert_eq!((staging.Width, staging.Height), (target.Width, target.Height),
            "CopyResource requires identical dimensions");
        assert_eq!(staging.Usage, windows::Win32::Graphics::Direct3D11::D3D11_USAGE_STAGING);
        assert_eq!(staging.CPUAccessFlags,
            windows::Win32::Graphics::Direct3D11::D3D11_CPU_ACCESS_READ.0 as u32);
        // The band staging is the UNORM texture and must never be the oracle's
        // destination; the two formats are what make a shared copy illegal.
        assert_eq!(bands.Format, DXGI_FORMAT_R8G8B8A8_UNORM);
        assert_ne!(bands.Format, staging.Format, "the oracle must not share the band staging");
        assert_eq!(bands.Height, ARTIFACT_BAND_HEIGHT * PROBE_BANDS_PER_CHECK as u32);
        let bytes = |desc: &windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC| {
            desc.Width as u64 * desc.Height as u64 * 4
        };
        assert_eq!(bytes(&staging), 64 * 1024);
        assert!(bytes(&bands) + bytes(&staging) <= 4 * 1024 * 1024);
    }

    /// A readback that produced no bytes fails the workload; it is never a
    /// mismatch (which would fail healthy hardware) and never a clean read (which
    /// would pass a broken one). D3D11 copy calls return `void`, so the Map (and
    /// the device-removed check before it) is where a copy that did not execute
    /// surfaces.
    #[test]
    #[cfg(windows)]
    fn a_failed_oracle_or_band_map_is_a_workload_failure_never_a_mismatch() {
        for code in [DXGI_ERROR_DEVICE_REMOVED_CODE, DXGI_ERROR_DEVICE_HUNG_CODE,
            DXGI_ERROR_DEVICE_RESET_CODE, DXGI_ERROR_DRIVER_INTERNAL_ERROR_CODE] {
            match d3d::map_failure(code) {
                d3d::ArtifactCheck::DeviceRemoved(reported) => assert_eq!(reported, code),
                _ => panic!("0x{code:08x} must be reported as device removal"),
            }
        }
        match d3d::map_failure(0x8007_000E) {
            d3d::ArtifactCheck::Failed(text) => {
                assert!(text.contains("0x8007000e"), "the HRESULT must survive: {text}");
            }
            _ => panic!("a non-device-loss Map failure must be a workload failure"),
        }
    }
    /// The oracle rides the existing readback: it adds no per-submission draw, so
    /// the VRAM step's cadence and plan traffic are untouched, and the two maps
    /// stay inside the few-MiB budget the probe already paid.
    #[test]
    fn the_alu_oracle_rides_the_probe_readback_without_growing_the_load() {
        // The band staging texture keeps its own 3 MiB shape; the oracle has a
        // separate 64 KiB UINT staging texture and its own small Map.
        let band_rows = ARTIFACT_BAND_HEIGHT * PROBE_BANDS_PER_CHECK as u32;
        let band_bytes = TEXTURE_WIDTH as u64 * band_rows as u64 * 4;
        let oracle_bytes = ALU_ORACLE_WIDTH as u64 * ALU_ORACLE_HEIGHT as u64 * 4;
        assert_eq!(oracle_bytes, 64 * 1024, "the oracle is 64 KiB of integer output");
        assert!(band_bytes <= 3 * 1024 * 1024, "the band map is still 3 MiB: {band_bytes} B");
        assert!(band_bytes + oracle_bytes <= 4 * 1024 * 1024,
            "both maps must stay inside the few-MiB budget: {} B", band_bytes + oracle_bytes);

        // TickWork is the per-submission plan: the oracle is probe work, so it
        // must not appear here (a VRAM step keeps its cadence and its traffic).
        let work = TickWork::plan(283);
        assert_eq!(work.blend_draws, BLEND_PASSES_PER_TICK);
        assert_eq!(work.sweep_draws, SWEEP_PASSES_PER_TICK);
        assert_eq!(work.copies, COPIES_PER_TICK);
        assert_eq!(work.verify_draws, 1);
        assert_eq!(work.draw_calls(), BLEND_PASSES_PER_TICK + SWEEP_PASSES_PER_TICK + 1,
            "the oracle must not add a submission draw");
        // The per-run cadence is unchanged: a VRAM step still probes every
        // submission, and the oracle rides that probe.
        assert_eq!(probe_interval_from(&json!({"probeInterval":1})), 1);

        // The contract value the report publishes follows the built resources,
        // and an idle workload never claims it.
        let mut status = json!({});
        ProbePlan::of(283, COMPUTE_ORACLE_MODE).to_status(&mut status);
        assert_eq!(status["workloadProbeComputeOracle"], json!(COMPUTE_ORACLE_MODE));
        ProbePlan::of(283, COMPUTE_ORACLE_NOT_MEASURED).to_status(&mut status);
        assert_eq!(status["workloadProbeComputeOracle"], json!(COMPUTE_ORACLE_NOT_MEASURED));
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

    /// DXGI's dedicated-video-memory report for a 12 GB B580: 11.86 GiB, which
    /// the old 80 % rule turned into the 10.19 GB resident set that paged the
    /// desktop out and left the GPU idle.
    const B580_12GB_REPORTED: u64 = 12_731_222_016;

    #[test]
    fn soak_vram_target_leaves_real_headroom_on_a_12gb_card() {
        let target = soak_vram_target_bytes(B580_12GB_REPORTED);
        let ratio = target as f64 / B580_12GB_REPORTED as f64;
        assert!((0.55..=0.65).contains(&ratio),
            "a 12 GB card targets {ratio:.3} of its VRAM ({target} B), not the old 0.80");
        // The whole point: the desktop, compositor and WebView2 keep gigabytes
        // to live in, so residency does not page and the engine stays fed.
        let free = B580_12GB_REPORTED - target;
        assert!(free >= 4 * GIB, "{free} B left is less than 4 GiB of headroom");
        assert!(target < B580_12GB_REPORTED * 80 / 100,
            "the target must sit below the old 80 % rule that caused the paging");

        let plan = allocation_plan(B580_12GB_REPORTED);
        assert_eq!(plan.target_bytes, target);
        let allocated = plan.texture_count as u64 * TEXTURE_BYTES;
        assert!(allocated >= plan.target_bytes, "the plan asks for whole textures");
        assert!(plan.texture_count <= MAX_TEXTURE_COUNT);
        assert!(allocated < B580_12GB_REPORTED,
            "the resident set must fit inside the card with room to spare");
        // Still a real soak: tens of 36 MiB targets, far past L2.
        assert!(plan.texture_count >= 100, "only {} targets", plan.texture_count);
    }

    #[test]
    fn soak_vram_target_floors_a_small_adapter_and_never_fills_it() {
        // 4 GiB: 60 % is 2.4 GiB but the 4 GiB desktop reserve leaves nothing,
        // so the floor is what the soak builds - and it is half the card at
        // most, never all of it.
        let four_gib = 4 * GIB;
        assert_eq!(soak_vram_target_bytes(four_gib), SOAK_VRAM_FLOOR_BYTES);
        // 2 GiB is below the floor itself: the half-of-the-card cap binds.
        let two_gib = 2 * GIB;
        assert_eq!(soak_vram_target_bytes(two_gib), two_gib / 2);
        for total in [2 * GIB, 3 * GIB, 4 * GIB, 6 * GIB, 8 * GIB] {
            let target = soak_vram_target_bytes(total);
            assert!(target > 0, "a {total} B adapter still gets a resident set");
            assert!(target <= total / 2, "a {total} B adapter must keep half its VRAM free");
            let plan = allocation_plan(total);
            assert!(plan.texture_count > SWEEP_READS_PER_PIXEL,
                "a {total} B adapter must still have a sweepable set");
        }
    }

    #[test]
    fn soak_vram_target_uses_a_conservative_cap_when_the_total_is_unknown() {
        assert_eq!(soak_vram_target_bytes(0), SOAK_VRAM_UNKNOWN_TOTAL_BYTES);
        assert!(SOAK_VRAM_UNKNOWN_TOTAL_BYTES > 0);
        // Fixed and conservative: small enough to fit beside a desktop on any
        // card that would have reported 4-8 GB of dedicated VRAM.
        assert!(SOAK_VRAM_UNKNOWN_TOTAL_BYTES <= 4 * GIB);
        let plan = allocation_plan(0);
        assert_eq!(plan.target_bytes, SOAK_VRAM_UNKNOWN_TOTAL_BYTES);
        assert!(plan.texture_count > SWEEP_READS_PER_PIXEL,
            "an unknown adapter must still have a sweepable set");
        assert!(plan.texture_count <= MAX_TEXTURE_COUNT);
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

#[cfg(test)]
mod curve_sweep_contract_tests {
    use super::*;
    #[test]
    fn curve_coverage_requires_eight_samples() {
        let mut coverage = CurveCoverage::default();
        for (level, clock) in [(SweepLevel::H, 2400.0), (SweepLevel::M, 2100.0), (SweepLevel::L, 1800.0), (SweepLevel::H, 2400.0), (SweepLevel::M, 2100.0), (SweepLevel::L, 1800.0), (SweepLevel::H, 2400.0)] {
            coverage.observe(level, clock);
        }
        assert_eq!(coverage.verdict_for(true), CurveCoverageVerdict { covered: false, reason: "too-few-samples" });
        coverage.observe(SweepLevel::M, 2100.0);
        assert_eq!(coverage.verdict_for(true), CurveCoverageVerdict { covered: true, reason: "covered" });
    }
    #[test]
    fn curve_levels_schedule_and_coverage() {
        for count in [1, 2, 8, 9, 283, 512] {
            assert_eq!(TickWork::for_level(SweepLevel::H, count), TickWork::plan(count));
        }
        let h = TickWork::for_level(SweepLevel::H, 283);
        let l = TickWork::for_level(SweepLevel::L, 283);
        assert!((0.10..=0.15).contains(&(l.planned_submission_period().as_secs_f64() / h.planned_submission_period().as_secs_f64())));
        assert!(h.planned_submission_period() * FRAMES_IN_FLIGHT as u32 <= WORKLOAD_STOP_DEADLINE);
        for duration in [10, 24, 60] {
            let schedule = CurveSweepSchedule::for_window(duration, 283);
            let mut found = [false; 3];
            for tick in 0..2000 { found[schedule.level_for(tick).index()] = true; }
            assert_eq!(found, [true; 3]);
        }
        assert!((CurveSweepSchedule::for_window(24, 283).intensity(24) - 0.72).abs() < 0.03);
        assert!((CurveSweepSchedule::for_window(60, 283).intensity(60) - 0.79).abs() < 0.03);
        let mut coverage = CurveCoverage::default();
        assert!(!coverage.verdict_for(false).covered);
        coverage.observe(SweepLevel::H, 1000.0);
        coverage.observe(SweepLevel::M, 1200.0);
        coverage.observe(SweepLevel::L, 1500.0);
        for _ in 0..5 { coverage.observe(SweepLevel::H, 1000.0); }
        assert!(coverage.verdict_for(true).covered);
        assert!(!coverage.verdict_for(false).covered);
    }
    #[test]
    fn curve_phase_timings_and_weighted_plan() {
        for count in [9, 283, 512] {
            for level in [SweepLevel::H, SweepLevel::M, SweepLevel::L] {
                assert!(!TickWork::for_level(level, count).is_empty());
            }
        }
        let schedule = CurveSweepSchedule::for_window(24, 283);
        for (actual, target) in schedule.phase_ms().into_iter().zip([1000.0, 500.0, 225.0, 500.0]) {
            assert!((actual / target - 1.0).abs() <= 0.15, "{actual} vs {target}");
        }
        let low = TickWork::for_level(SweepLevel::L, 283).plan_unique_bytes_per_sec(283);
        let high = TickWork::plan(283).plan_unique_bytes_per_sec(283);
        let weighted = schedule.plan_unique_bytes_per_sec(24, 283);
        assert!(weighted >= low.min(high) && weighted <= low.max(high));
        let short = CurveSweepSchedule::for_window(24, 283);
        let long = CurveSweepSchedule::for_window(60, 283);
        assert!((short.front_ticks as f64 * short.periods_ms[0] - 3000.0).abs() < 200.0);
        assert!((long.front_ticks as f64 * long.periods_ms[0] - 20000.0).abs() < 200.0);
        let tiny = CurveSweepSchedule::for_window(4, 283);
        assert!(tiny.front_ticks as f64 * tiny.periods_ms[0] + tiny.cycle_ms() <= 3000.0);
    }
    #[test]
    fn curve_coverage_json_contract() {
        let mut coverage = CurveCoverage::default();
        assert_eq!(coverage.to_json(false, 0.0, 1.0), json!({
            "profile":"soak", "applicable":false, "covered":false, "reason":"not-swept",
            "clockLevels":0, "clockSpreadMhz":null, "samples":{"h":0,"m":0,"l":0},
            "cycleMs":null, "intensity":1.0
        }));
        coverage.observe(SweepLevel::H, 1000.0);
        let one = coverage.to_json(true, 2100.0, 0.79);
        assert_eq!(one["clockSpreadMhz"], Value::Null);
        assert_eq!(one["samples"], json!({"h":1,"m":0,"l":0}));
        coverage.observe(SweepLevel::M, 1200.0);
        coverage.observe(SweepLevel::L, 1500.0);
        for _ in 0..5 { coverage.observe(SweepLevel::H, 1000.0); }
        assert_eq!(coverage.to_json(true, 2100.0, 0.79), json!({
            "profile":"curve-sweep", "applicable":true, "covered":true, "reason":null,
            "clockLevels":3, "clockSpreadMhz":500.0, "samples":{"h":6,"m":1,"l":1},
            "cycleMs":2100.0, "intensity":0.79
        }));
        assert_eq!(coverage.to_json(false, 0.0, 1.0)["covered"], false);
    }
    #[test]
    fn curve_coverage_fail_closed_and_scaled_power() {
        for count in 0..=3 {
            for spread in [0.0, 499.0, 500.0, 501.0] {
                let mut coverage = CurveCoverage::default();
                if count > 0 { coverage.observe(SweepLevel::H, 1000.0); coverage.observe(SweepLevel::H, 1000.0 + spread); }
                if count > 1 { coverage.observe(SweepLevel::M, 1000.0); }
                if count > 2 { coverage.observe(SweepLevel::L, 1000.0); }
                if count > 0 { for _ in 0..6 { coverage.observe(SweepLevel::H, 1000.0); } }
                assert_eq!(coverage.verdict_for(true).covered, count == 3 && spread >= 500.0);
                assert!(!coverage.verdict_for(false).covered);
                let reason = if count == 0 { "no-samples" } else if count < 3 { "levels-too-few" } else if spread < 500.0 { "spread-too-small" } else { "covered" };
                assert_eq!(coverage.verdict_for(true).reason, reason);
                assert_eq!(coverage.verdict_for(false).reason, "not-swept");
            }
        }
        let window = ValidationLoad { artifact_checks: 0, checks_per_sec: 8.0, unique_bytes_per_sec: 100.0,
            plan_bytes_per_sec: 100.0, frames_in_flight: 6.0,
            mean_power_w: Some(30.0), power_limit_w: Some(100.0), mean_util_pct: Some(90.0),
            plan_intensity_fraction: 0.79 };
        assert_eq!(validation_load_gate(&window), None);
        assert_eq!(validation_load_gate(&ValidationLoad { plan_intensity_fraction: 1.0, ..window }), Some("meanPowerW"));
        assert_eq!(validation_load_gate(&ValidationLoad { plan_intensity_fraction: f64::NAN, ..window }), Some("meanPowerW"));
    }

    #[test]
    fn measured_validation_window_uses_absolute_or_rate_and_recalibrated_power() {
        let window = ValidationLoad { artifact_checks: 183, checks_per_sec: 183.0 / 61.55,
            unique_bytes_per_sec: 141.0, plan_bytes_per_sec: 100.0, frames_in_flight: 6.0,
            mean_power_w: Some(217.0 * 0.51), power_limit_w: Some(217.0),
            mean_util_pct: Some(96.0), plan_intensity_fraction: 1.0 };
        assert_eq!(validation_load_gate(&window), None);
        assert_eq!(validation_load_gate(&ValidationLoad { checks_per_sec: 2.97, ..window }), None);
        assert_eq!(validation_load_gate(&ValidationLoad { artifact_checks: 120, checks_per_sec: 1.9, ..window }), Some("checksPerSec"));
        assert_eq!(validation_load_gate(&ValidationLoad { mean_power_w: Some(217.0 * 0.24), ..window }), Some("meanPowerW"));
        assert_eq!(validation_load_gate(&ValidationLoad { artifact_checks: 149, checks_per_sec: 4.0, ..window }), None);
        assert_eq!(validation_load_gate(&ValidationLoad { artifact_checks: 150, checks_per_sec: f64::NAN, ..window }), None);
    }

}

#[cfg(test)]
mod autonomous_contract_tests {
    use super::*;

    #[test]
    fn autonomous_schedule_is_deterministic_and_prorated() {
        let a = AutonomousSchedule::build(60, 1, 283);
        let b = AutonomousSchedule::build(60, 1, 283);
        assert_eq!(a, b, "same seed must reproduce the same plan");
        let modes: Vec<AutonomousMode> = a.segments().iter().map(|s| s.mode).collect();
        assert_eq!(modes, vec![AutonomousMode::RampSteps, AutonomousMode::DramSweep,
            AutonomousMode::AluCompute, AutonomousMode::BurstGaming,
            AutonomousMode::CopyEngine, AutonomousMode::ThermalSoak]);
        assert_eq!(a.segments().iter().map(|s| s.dwell_ms).sum::<u64>(), 60_000);
        assert_eq!(a.segments().iter().map(|s| s.dwell_ms).collect::<Vec<_>>(),
            vec![9_000, 12_000, 12_000, 12_000, 6_000, 9_000]);
        assert!(a.segments().iter().all(|s| s.dwell_ms >= MIN_SEGMENT_DWELL_MS));
        assert_eq!(a.segment_at(0).map(|(i, p, _)| (i, p.mode)), Some((0, AutonomousMode::RampSteps)));
        assert_eq!(a.segment_at(9_000).map(|(i, p, e)| (i, p.mode, e)), Some((1, AutonomousMode::DramSweep, 0)));
        assert!(a.segment_at(60_000).is_none());
        let other = AutonomousSchedule::build(60, 2, 283);
        assert_eq!(other.segments().iter().map(|s| s.dwell_ms).collect::<Vec<_>>(),
            a.segments().iter().map(|s| s.dwell_ms).collect::<Vec<_>>(),
            "the seed changes burst params, not the prorating");
    }

    #[test]
    fn autonomous_trailing_drop_and_min_dwell() {
        let ten = AutonomousSchedule::build(10, 1, 283);
        assert_eq!(ten.segments().iter().map(|s| s.dwell_ms).sum::<u64>(), 10_000);
        assert!(ten.segments().iter().all(|s| s.dwell_ms >= MIN_SEGMENT_DWELL_MS));
        assert_eq!(ten.segments().iter().map(|s| s.mode).collect::<Vec<_>>(),
            vec![AutonomousMode::RampSteps, AutonomousMode::DramSweep,
                AutonomousMode::AluCompute, AutonomousMode::BurstGaming],
            "thermal-soak then copy-engine are the trailing drops at 10 s");
        assert!(AutonomousSchedule::build(1, 1, 283).segments().is_empty(),
            "a window shorter than one minimum dwell fits no segment");
        let subset6 = AutonomousSchedule::build_subset(6, 1, 283);
        assert_eq!(subset6.segments().iter().map(|s| s.mode).collect::<Vec<_>>(),
            vec![AutonomousMode::RampSteps, AutonomousMode::AluCompute]);
        assert_eq!(subset6.segments().iter().map(|s| s.dwell_ms).sum::<u64>(), 6_000);
    }

    #[test]
    fn autonomous_subset_order_and_prorating() {
        let subset = AutonomousSchedule::build_subset(55, 7, 283);
        assert_eq!(subset.segments().iter().map(|s| s.mode).collect::<Vec<_>>(),
            vec![AutonomousMode::RampSteps, AutonomousMode::AluCompute, AutonomousMode::DramSweep]);
        assert_eq!(subset.segments().iter().map(|s| s.dwell_ms).collect::<Vec<_>>(),
            vec![15_000, 20_000, 20_000], "15/20/20 weights prorated over 55 s");
        assert_eq!(subset.seed(), 7);
    }

    #[test]
    fn ramp_staircase_is_monotonic_up_then_down_and_symmetric() {
        let expected = [(125u32, 8u32), (250, 4), (500, 2), (1000, 1), (500, 2), (250, 4)];
        for (step, &(permille, divisor)) in expected.iter().enumerate() {
            let (index, got_permille, got_divisor) = ramp_step_for_elapsed(step as u64 * 1000, 6000);
            assert_eq!((index, got_permille, got_divisor), (step, permille, divisor));
        }
        assert_eq!(ramp_step_for_elapsed(6000, 6000), (5, 250, 4), "past the end clamps to the last step");
        let full = TickWork::plan(283);
        let draws: Vec<usize> = (0..6).map(|step| {
            TickWork::for_mode_at(AutonomousMode::RampSteps, 283, step * 1000, 6000).sweep_draws
        }).collect();
        assert_eq!(draws[3], full.sweep_draws);
        assert!(draws[0] < draws[1] && draws[1] < draws[2] && draws[2] < draws[3]
            && draws[3] > draws[4] && draws[4] == draws[2] && draws[5] == draws[1],
            "symmetric up then down: {draws:?}");
        assert_eq!(TickWork::for_mode(AutonomousMode::RampSteps, 283).sweep_draws, 128 / 8);
    }

    #[test]
    fn autonomous_per_mode_tickwork_and_byte_accounting() {
        let soak = TickWork::plan(283);
        assert_eq!(TickWork::for_mode(AutonomousMode::DramSweep, 283), soak, "dram-sweep is today's soak plan");
        assert_eq!(TickWork::for_mode(AutonomousMode::ThermalSoak, 283), soak, "thermal-soak is the soak plan");
        assert_eq!(TickWork::for_mode(AutonomousMode::BurstGaming, 283), soak, "burst base work is the full plan");
        assert_eq!(soak.dram_bytes(), soak.blend_dram_bytes() + soak.sweep_dram_bytes());
        assert_eq!(soak.total_issued_bytes(), soak.dram_bytes(), "soak issued accounting is unchanged");

        let copy = TickWork::for_mode(AutonomousMode::CopyEngine, 283);
        assert_eq!(copy.draw_calls(), 0, "copy-engine issues no draws");
        assert!(copy.copies > 0);
        assert_eq!(copy.clears, 0, "copy-engine issues no D3D11 clears");
        assert_eq!(copy.dram_bytes(), 0);
        assert_eq!(copy.total_issued_bytes(), copy.copy_dram_bytes());
        assert_eq!(copy.unique_dram_bytes(283, 0), 4 * TEXTURE_BYTES,
            "the fixed four-buffer copy pool counts once per submission");
        assert!(copy.unique_dram_bytes(283, 0) <= copy.copy_dram_bytes());
        assert!(copy.planned_submission_period() > Duration::ZERO);

        let alu = TickWork::for_mode(AutonomousMode::AluCompute, 283);
        assert_eq!((alu.blend_draws, alu.sweep_draws, alu.copies), (0, 0, 0));
        assert!(alu.alu_draws > 0);
        assert_eq!(alu.alu_dram_bytes(), alu.alu_draws as u64 * TEXTURE_BYTES * ALU_DRAM_MULTIPLIER);
        assert!(alu.alu_shader_flops() > 0);
        assert!(alu.unique_dram_bytes(283, 0) > 0);
        assert!(alu.unique_dram_bytes(283, 0) <= alu.alu_dram_bytes());
        let period = alu.planned_submission_period();
        assert!(period > Duration::ZERO && period < Duration::from_secs(1), "bounded ALU period: {period:?}");
        assert!(alu.plan_unique_bytes_per_sec(283) > 0.0);
    }

    #[test]
    fn burst_gaps_are_seeded_bounded_and_at_least_50ms() {
        let schedule = AutonomousSchedule::build(60, 7, 283);
        let burst = schedule.segments().iter().find(|s| s.mode == AutonomousMode::BurstGaming).unwrap();
        let mut gate = BurstGate::new(burst.params.seed, burst.params.burst_ticks,
            burst.params.burst_gap_min_ms, burst.params.burst_gap_max_ms);
        let gaps: Vec<u64> = (0..20).map(|_| gate.next_gap_ms()).collect();
        assert!(gaps.iter().all(|g| *g >= BURST_MIN_GAP_MS && *g <= burst.params.burst_gap_max_ms));
        assert!(gaps.iter().all(|g| *g < PROBE_MAX_GAP_MS), "a burst gap never fabricates a probe gap");
        let mut replay = BurstGate::new(burst.params.seed, burst.params.burst_ticks,
            burst.params.burst_gap_min_ms, burst.params.burst_gap_max_ms);
        assert_eq!((0..20).map(|_| replay.next_gap_ms()).collect::<Vec<_>>(), gaps);
        let other = AutonomousSchedule::build(60, 8, 283);
        let other_burst = other.segments().iter().find(|s| s.mode == AutonomousMode::BurstGaming).unwrap();
        let mut other_gate = BurstGate::new(other_burst.params.seed, other_burst.params.burst_ticks,
            other_burst.params.burst_gap_min_ms, other_burst.params.burst_gap_max_ms);
        let other_gaps: Vec<u64> = (0..20).map(|_| other_gate.next_gap_ms()).collect();
        assert_ne!(other_gaps, gaps, "a different seed draws a different gap sequence");
    }

    #[test]
    fn autonomous_gate_expectations_are_plan_relative() {
        let schedule = AutonomousSchedule::build(60, 1, 283);
        for segment in schedule.segments() {
            let expectation = schedule.expectation_for(segment.mode);
            assert_eq!(expectation.dwell_ms, segment.dwell_ms);
            assert!(expectation.expected_ticks > 0, "{:?} issues ticks", segment.mode);
            assert!(expectation.expected_unique_bytes > 0, "{:?} moves unique bytes", segment.mode);
            assert!(expectation.expected_issued_bytes >= expectation.expected_unique_bytes);
            if segment.mode == AutonomousMode::CopyEngine {
                assert!(!expectation.probes_measured);
                assert_eq!(expectation.expected_checks, 0);
            } else {
                assert!(expectation.probes_measured);
                assert!(expectation.expected_checks > 0, "{:?} probes are measured", segment.mode);
            }
        }
        let totals = schedule.expected_totals();
        let summed_ticks: u64 = schedule.segments().iter().map(|s| schedule.expectation_for(s.mode).expected_ticks).sum();
        assert_eq!(totals.expected_ticks, summed_ticks);
        assert!(totals.expected_unique_bytes > 0 && totals.expected_checks > 0);
        assert!(schedule.plan_unique_bytes_per_sec() > 0.0);
        let copy = autonomous_segment_expectation(AutonomousMode::CopyEngine, 6000, 283);
        assert_eq!(copy.expected_checks, 0);
    }

    #[test]
    fn autonomous_status_publishes_mode_segment_and_seed() {
        let health = Arc::new(WorkloadHealth::new());
        let schedule = AutonomousSchedule::build(60, 42, 283);
        health.install_autonomous(schedule.clone(), Instant::now());
        health.observe_autonomous_segment(0, 100, 7, 1_000_000);
        health.record_artifact_check();
        health.record_artifact_check();
        let fields = health.autonomous_status_fields();
        assert_eq!(fields["mode"], json!("ramp-steps"));
        assert_eq!(fields["segmentIndex"], json!(0));
        assert!(fields["segmentElapsedMs"].as_u64().is_some());
        assert_eq!(fields["scheduleSeed"], json!(42));
        assert_eq!(fields["segmentDraws"], json!(100));
        assert_eq!(fields["segmentCopies"], json!(7));
        assert_eq!(fields["segmentUniqueBytes"], json!(1_000_000));
        assert_eq!(fields["segmentChecks"], json!(2));
        assert_eq!(fields["segmentErrors"], json!(0));
        assert_eq!(fields["workloadProfile"], json!("autonomous"));
        assert_eq!(fields["autonomousSchedule"].as_array().unwrap().len(), schedule.segments().len());
    }

    #[test]
    fn autonomous_segment_copies_is_null_while_the_current_segment_is_unobserved() {
        let health = Arc::new(WorkloadHealth::new());
        let schedule = AutonomousSchedule::build(60, 7, 283);
        health.install_autonomous(schedule.clone(), Instant::now() - Duration::from_millis(9_500));
        health.observe_autonomous_segment(0, 100, 7, 1_000_000);
        let fields = health.autonomous_status_fields();
        assert_eq!(fields["segmentIndex"], json!(1),
            "elapsed run time is in the second segment (first dwell 9000 ms)");
        assert_eq!(fields["mode"], json!("dram-sweep"));
        assert_eq!(fields["segmentCopies"], Value::Null,
            "only segment 0 was observed; copies must not leak across the boundary");
    }

    #[test]
    fn copy_engine_model_descriptors_rotation_pool_fit_and_schedule_gating_are_pure() {
        let (dimension, alignment, width, height, depth, mips, format, samples, quality,
            layout, flags, state) = d3d::copy_buffer_desc_fields();
        assert_eq!(dimension, windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_BUFFER);
        assert_eq!(alignment, 0);
        assert_eq!(width, TEXTURE_BYTES);
        assert_eq!(height, 1);
        assert_eq!(depth, 1);
        assert_eq!(mips, 1);
        assert_eq!(format, windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN);
        assert_eq!((samples, quality), (1, 0));
        assert_eq!(layout, windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_LAYOUT_ROW_MAJOR);
        assert_eq!(flags, windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_NONE);
        assert_eq!(state, windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COMMON);
        let (queue_type, priority, queue_flags, node_mask) = d3d::copy_queue_desc_fields();
        assert_eq!(queue_type, windows::Win32::Graphics::Direct3D12::D3D12_COMMAND_LIST_TYPE_COPY);
        assert_eq!(priority, 0);
        assert_eq!(queue_flags, windows::Win32::Graphics::Direct3D12::D3D12_COMMAND_QUEUE_FLAG_NONE);
        assert_eq!(node_mask, 0);

        assert_eq!(d3d::COPY_POOL_BUFFERS, 4);
        assert_eq!(d3d::COPY_POOL_BYTES, 4 * TEXTURE_BYTES);
        assert_eq!(d3d::COPY_POOL_BYTES, 144 * 1024 * 1024);
        assert_eq!(d3d::COPY_SOURCE_BUFFERS.len(), 2);
        assert_eq!(d3d::COPY_DEST_BUFFERS.len(), 2);
        assert!(d3d::COPY_SOURCE_BUFFERS.iter().all(|source| !d3d::COPY_DEST_BUFFERS.contains(source)));

        let mut per_destination = std::collections::HashMap::new();
        let mut per_destination_source = std::collections::HashMap::new();
        let mut previous = d3d::copy_pair_for(0);
        for index in 0..COPIES_PER_TICK {
            let pair = d3d::copy_pair_for(index);
            assert!(d3d::COPY_SOURCE_BUFFERS.contains(&pair.source));
            assert!(d3d::COPY_DEST_BUFFERS.contains(&pair.destination));
            assert_ne!(pair.source, pair.destination, "no self-copy");
            assert!(!d3d::COPY_DEST_BUFFERS.contains(&pair.source), "destination is never a source");
            assert!(!d3d::COPY_SOURCE_BUFFERS.contains(&pair.destination), "source is never a destination");
            if index > 0 {
                assert_ne!(pair, previous, "pairs rotate every copy");
            }
            previous = pair;
            *per_destination.entry(pair.destination).or_insert(0usize) += 1;
            *per_destination_source.entry((pair.destination, pair.source)).or_insert(0usize) += 1;
        }
        assert_eq!(COPIES_PER_TICK, 64);
        for destination in d3d::COPY_DEST_BUFFERS {
            assert_eq!(per_destination.get(&destination), Some(&32));
            for source in d3d::COPY_SOURCE_BUFFERS {
                assert_eq!(per_destination_source.get(&(destination, source)), Some(&16));
            }
        }

        assert!(d3d::copy_pool_fits(0), "unknown 4 GiB effective total fits the 144 MiB pool");
        assert!(d3d::copy_pool_fits(4 * GIB));
        assert!(d3d::copy_pool_fits(12 * GIB));
        assert!(!d3d::copy_pool_fits(2 * GIB), "one sixteenth of 2 GiB cannot fit 144 MiB");
        assert!(!d3d::copy_pool_fits(1 * GIB));

        let full = AutonomousSchedule::build(60, 1, 283);
        assert!(d3d::copy_engine_required(&Some(full)));
        let subset = AutonomousSchedule::build_with_modes(20, 1, 283, &AutonomousMode::AUTO_TUNING_SUBSET);
        assert!(!d3d::copy_engine_required(&Some(subset)), "20 s auto-tuning subset has no copy-engine");
        let custom = AutonomousSchedule::build_with_modes(60, 1, 283,
            &[AutonomousMode::RampSteps, AutonomousMode::DramSweep]);
        assert!(!d3d::copy_engine_required(&Some(custom)), "custom modes without copy-engine do not require it");
        let empty = AutonomousSchedule::build(1, 1, 283);
        assert!(empty.segments().is_empty());
        assert!(!d3d::copy_engine_required(&Some(empty)));
        assert!(!d3d::copy_engine_required(&None));
    }

    #[test]
    fn copy_engine_unique_bytes_is_fixed_pool_for_every_count_and_tick() {
        for count in [2usize, 12, 283, 512] {
            let work = TickWork::for_mode(AutonomousMode::CopyEngine, count);
            assert_eq!(work.copies, COPIES_PER_TICK);
            assert_eq!(work.clears, 0);
            assert_eq!(work.draw_calls(), 0);
            assert_eq!(work.copy_dram_bytes(), COPIES_PER_TICK as u64 * TEXTURE_BYTES * 2);
            assert_eq!(work.total_issued_bytes(), work.copy_dram_bytes());
            for tick in [0u64, 1, 7, 999] {
                assert_eq!(work.unique_dram_bytes(count, tick), 4 * TEXTURE_BYTES,
                    "count={count} tick={tick}");
                assert_eq!(work.unique_dram_bytes(count, tick), d3d::COPY_UNIQUE_BYTES);
            }
        }
        let zero = TickWork::for_mode(AutonomousMode::CopyEngine, 0);
        assert_eq!(zero.copies, 0);
        assert_eq!(zero.unique_dram_bytes(0, 0), 0);
    }

    #[test]
    fn copy_engine_segment_plan_uses_the_d3d12_batch_fields() {
        let schedule = AutonomousSchedule::build(60, 1, 283);
        let (_, plan, _) = schedule.segments().iter().enumerate()
            .find(|(_, segment)| segment.mode == AutonomousMode::CopyEngine)
            .map(|(index, segment)| (index, *segment, 0u64))
            .expect("full schedule contains copy-engine");
        let work = TickWork::for_segment(&plan, 283, 0);
        assert_eq!(work.copies, COPIES_PER_TICK);
        assert_eq!(work.clears, 0);
        assert_eq!(work.draw_calls(), 0);
        let batch = d3d::CopyBatch::for_work(&work, 283, 123);
        assert_eq!(batch.copies, COPIES_PER_TICK as u64);
        assert_eq!(batch.issued_bytes, work.copy_dram_bytes());
        assert_eq!(batch.issued_bytes, COPIES_PER_TICK as u64 * TEXTURE_BYTES * 2);
        assert_eq!(batch.unique_bytes, 4 * TEXTURE_BYTES);
        let expectation = autonomous_segment_expectation(AutonomousMode::CopyEngine, plan.dwell_ms, 283);
        assert!(!expectation.probes_measured);
        assert_eq!(expectation.expected_checks, 0);
        assert!(expectation.expected_unique_bytes > 0);
        assert!(expectation.expected_unique_bytes < expectation.expected_issued_bytes);
    }

    #[test]
    fn copy_ring_is_bounded_monotonic_and_retires_only_completed() {
        let mut ring = d3d::CopyRing::new();
        assert_eq!(ring.depth(), 0);
        assert_eq!(ring.next_fence_value(), 1);
        let mut fences = Vec::new();
        for index in 0..d3d::COPY_RING_DEPTH {
            let slot = ring.next_slot().expect("ring has a free slot");
            let fence = ring.next_fence_value();
            assert!(ring.push(slot, fence, 100 + index as u64, 10 + index as u64, 1));
            fences.push(fence);
        }
        assert_eq!(fences, vec![1, 2, 3, 4], "fence values strictly increase");
        assert!(ring.is_full());
        assert_eq!(ring.next_slot(), None);
        assert!(!ring.push(0, 5, 1, 1, 1), "a full ring refuses a push");
        assert!(!ring.push(0, 4, 1, 1, 1), "a non-increasing fence is refused");
        assert_eq!(ring.retired_issued_bytes(), 0, "nothing retires before its fence");
        assert_eq!(ring.retire_through(2), 2);
        assert_eq!(ring.depth(), 2);
        assert_eq!(ring.oldest().map(|slot| slot.fence_value), Some(3));
        assert_eq!(ring.retired_issued_bytes(), 100 + 101);
        assert_eq!(ring.retired_unique_bytes(), 10 + 11);
        assert_eq!(ring.retired_copies(), 2);
        assert_eq!(ring.retire_through(2), 0, "an incomplete oldest slot does not retire");
        assert_eq!(ring.retire_through(4), 2);
        assert_eq!(ring.depth(), 0);
        assert_eq!(ring.retired_issued_bytes(), 100 + 101 + 102 + 103);
        assert_eq!(ring.retired_unique_bytes(), 10 + 11 + 12 + 13);
        assert_eq!(ring.retired_copies(), 4);
        let slot = ring.next_slot().expect("retired slot is reusable");
        let fence = ring.next_fence_value();
        assert_eq!(fence, 5);
        assert!(ring.push(slot, fence, 200, 20, 1));
    }

    #[cfg(windows)]
    #[test]
    fn autonomous_alu_shader_is_generated_bounded_and_compiles_offline() {
        assert!(ALU_SHADER_ITERATIONS > 0 && ALU_SHADER_ITERATIONS <= 64, "bounded iteration count");
        let source = d3d::alu_fullscreen_shader_source();
        assert!(!source.trim().is_empty());
        assert!(source.contains(&format!("i < {ALU_SHADER_ITERATIONS};")),
            "the loop count must come from ALU_SHADER_ITERATIONS");
        assert!(source.contains("g_input.Load"), "the ALU pass samples its source");
        assert!(!source.contains(".Sample("), "minimal sampling is a plain Load");
        let code = d3d::compile(&source, "main", windows::core::s!("main"), windows::core::s!("ps_5_0"))
            .expect("the autonomous ALU shader must compile");
        assert!(!code.is_empty());
    }
}
