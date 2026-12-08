//! Read-only, system-wide used-VRAM fallback for WDDM adapters.
//!
//! Fills `gpuMemUsedBytes` only when LHM and the vendor lane did not publish
//! one. The value is the adapter's **resident** bytes in its LOCAL memory
//! segments, from
//! `D3DKMTQueryStatistics(D3DKMT_QUERYSTATISTICS_SEGMENT)`:
//! `D3DKMT_QUERYSTATISTICS_SEGMENT_INFORMATION.BytesResident` summed over
//! those segments.
//!
//! That is the quantity the other lanes publish under the same key: Task
//! Manager's "Dedicated GPU memory usage" is PDH
//! `\GPU Adapter Memory(*)\Dedicated Usage`; LHM exposes a live sensor named
//! `GPU Memory Used`, which `lhm_bridge.rs` selects by the name substrings
//! `gpu memory used`, `memory used` and `vram used`; the Electron lane reads
//! `DedicatedUsage` for discrete adapters (integrated/mobile prefer
//! `SharedUsage`) (`src/main/sys-stats.js`). NVML `memory.used` is the
//! NVIDIA lane's own analogue; its exact comparability with the WDDM
//! dedicated-usage counter is **not verified**, so no cross-vendor equality
//! is claimed here.
//!
//! Commit charge (`BytesCommitted`) and DXGI's
//! `IDXGIAdapter3::QueryVideoMemoryInfo.CurrentUsage` are deliberately **not**
//! used. Commit charge is a different quantity (measured 35-46% below resident
//! across samples on the reference B580), and DXGI's value is the calling
//! process's usage, not the adapter's. Publishing either under this key would
//! contradict the other lanes on the same machine.
//!
//! The source is D3DKMT rather than PDH so the reading has no performance-
//! counter registry dependency at all. On the target machine PDH was
//! unreliable at diagnosis time - the `Processor Information` counter set
//! failed with `c0000bc4` - and this VRAM source was chosen so the lane does
//! not depend on a perf counter. That says nothing about the GPU counters
//! themselves; it is only why this reading does not use them.
//!
//! The module is vendor-neutral on purpose. D3DKMT segment bytes are
//! vendor-independent, and the fill rule (only when LHM/NVML left the field
//! absent or null) means an Intel row that already has a real reading is never
//! touched; an Intel row missing its LHM sensor gets a correct system-wide
//! value instead. A missing LUID, a failing query, or a zero total is an
//! honest absence, never a fabricated 0.
use serde_json::{json, Value};

use super::d3dkmt_util::Luid;

/// The read seam. The live implementation calls D3DKMT; tests inject a fixed
/// query so no GPU is touched.
pub trait VideoMemoryQuery {
    /// System-wide resident bytes in the adapter's local memory segments.
    fn current_usage(&mut self, luid: Luid) -> Option<u64>;
}

/// The row's adapter identity, as the utilization path already reads it.
pub fn luid_from_target(target: &Value) -> Option<Luid> {
    super::pdh_gpu_engine::luid_from_target(target)
}

/// Fill only when LHM and the vendor merge left the field absent or null.
pub fn needs_used_vram(sample: &Value) -> bool {
    sample.get("gpuMemUsedBytes").is_none_or(Value::is_null)
}

/// The bytes to publish, or `None` when the field must stay as it is.
///
/// A zero is treated as absence: a false "0 bytes in use" is worse than an
/// omitted field, so the Monitoring tile renders `-` instead.
pub fn resolve_used_bytes(
    sample: &Value,
    target: Option<&Value>,
    reader: &mut dyn VideoMemoryQuery,
) -> Option<u64> {
    if !needs_used_vram(sample) {
        return None;
    }
    let target = target?;
    let luid = luid_from_target(target)?;
    reader.current_usage(luid).filter(|bytes| *bytes > 0)
}

/// Write the resolved value into the sample, leaving an existing LHM/NVML
/// value and a LUID-less row untouched.
pub fn apply_gpu_memory(
    sample: &mut Value,
    target: Option<&Value>,
    reader: &mut dyn VideoMemoryQuery,
) {
    let Some(bytes) = resolve_used_bytes(sample, target, reader) else { return; };
    if let Some(object) = sample.as_object_mut() {
        object.insert("gpuMemUsedBytes".into(), json!(bytes));
    }
}

/// Live reader backed by D3DKMT segment statistics.
///
/// Unlike the old DXGI query this needs no adapter enumeration: the kernel call
/// takes the adapter LUID directly, reads one adapter query (`NbSegments`) and
/// one query per segment. Those are cheap statistics calls of the same class
/// the utilization lane already makes every tick, so there is no COM object to
/// cache.
#[cfg(windows)]
pub struct D3dkmtVideoMemory;

#[cfg(windows)]
impl D3dkmtVideoMemory {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(windows)]
impl Default for D3dkmtVideoMemory {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
impl VideoMemoryQuery for D3dkmtVideoMemory {
    fn current_usage(&mut self, luid: Luid) -> Option<u64> {
        super::d3dkmt_util::local_resident_bytes(luid)
    }
}

#[cfg(not(windows))]
pub struct D3dkmtVideoMemory;

#[cfg(not(windows))]
impl D3dkmtVideoMemory {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(not(windows))]
impl VideoMemoryQuery for D3dkmtVideoMemory {
    fn current_usage(&mut self, _luid: Luid) -> Option<u64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeQuery {
        value: Option<u64>,
        calls: usize,
        last: Option<Luid>,
    }

    impl FakeQuery {
        fn new(value: Option<u64>) -> Self {
            Self { value, calls: 0, last: None }
        }
    }

    impl VideoMemoryQuery for FakeQuery {
        fn current_usage(&mut self, luid: Luid) -> Option<u64> {
            self.calls += 1;
            self.last = Some(luid);
            self.value
        }
    }

    fn target() -> Value {
        json!({
            "integrated": false,
            "luid": "0x00000000:0x0000adfb",
        })
    }

    #[test]
    fn the_row_luid_is_queried_and_the_system_wide_result_written() {
        let mut sample = json!({"t": 1.0});
        let mut reader = FakeQuery::new(Some(2048));
        apply_gpu_memory(&mut sample, Some(&target()), &mut reader);
        assert_eq!(sample["gpuMemUsedBytes"], 2048);
        assert_eq!(reader.last, Some(Luid { high: 0, low: 0xadfb }));
    }

    #[test]
    fn a_failed_query_yields_none_and_no_write() {
        let mut sample = json!({"t": 1.0});
        let mut reader = FakeQuery::new(None);
        assert_eq!(resolve_used_bytes(&sample, Some(&target()), &mut reader), None);
        apply_gpu_memory(&mut sample, Some(&target()), &mut reader);
        assert!(sample.get("gpuMemUsedBytes").is_none(), "a failed query never fabricates a value");
    }

    #[test]
    fn an_existing_lhm_or_nvml_value_is_never_overwritten() {
        let mut sample = json!({"gpuMemUsedBytes": 4096});
        let mut reader = FakeQuery::new(Some(9999));
        apply_gpu_memory(&mut sample, Some(&target()), &mut reader);
        assert_eq!(sample["gpuMemUsedBytes"], 4096);
        assert_eq!(reader.calls, 0, "the query is not even attempted");

        // An explicit null is absence and may be filled.
        let mut nulled = json!({"gpuMemUsedBytes": null});
        let mut reader = FakeQuery::new(Some(9999));
        apply_gpu_memory(&mut nulled, Some(&target()), &mut reader);
        assert_eq!(nulled["gpuMemUsedBytes"], 9999);
        assert_eq!(reader.calls, 1);
    }

    #[test]
    fn no_luid_means_no_write_and_no_zero() {
        for target in [
            None,
            Some(json!({})),
            Some(json!({"luid": null, "utilizationLuid": null})),
        ] {
            let mut sample = json!({"t": 1.0});
            let mut reader = FakeQuery::new(Some(1234));
            apply_gpu_memory(&mut sample, target.as_ref(), &mut reader);
            assert!(sample.get("gpuMemUsedBytes").is_none(), "no LUID never writes, even 0");
            assert_eq!(reader.calls, 0);
        }
    }

    #[test]
    fn a_zero_reading_is_absence_not_a_false_zero() {
        let mut sample = json!({"t": 1.0});
        let mut reader = FakeQuery::new(Some(0));
        assert_eq!(resolve_used_bytes(&sample, Some(&target()), &mut reader), None);
        apply_gpu_memory(&mut sample, Some(&target()), &mut reader);
        assert!(sample.get("gpuMemUsedBytes").is_none(), "0 must render as -, not 0 bytes used");
    }

    #[test]
    fn the_utilization_luid_is_accepted_for_os_only_rows() {
        let mut sample = json!({});
        let mut reader = FakeQuery::new(Some(77));
        apply_gpu_memory(
            &mut sample,
            Some(&json!({"utilizationLuid": "0x00000001:0x00000002"})),
            &mut reader,
        );
        assert_eq!(sample["gpuMemUsedBytes"], 77);
        assert_eq!(reader.last, Some(Luid { high: 1, low: 2 }));
    }
}