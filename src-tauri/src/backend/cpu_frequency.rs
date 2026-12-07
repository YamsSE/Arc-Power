//! CPU-frequency source chain for the native telemetry lane.
//!
//! Precedence, highest first:
//! 1. LHM's MSR core-clock average, when the composed sample already carries a
//!    positive `cpuFreqMhz` (handled by the caller in `telemetry.rs`);
//! 2. the PDH `% Processor Performance` estimate
//!    (`round(base × percent / 100)`, ports src/main/sys-stats.js:320-323);
//! 3. `NtPowerInformation(ProcessorInformation)`, a per-logical-processor
//!    clock that needs no MSR driver;
//! 4. the registry `~MHz` value as an explicitly labelled **base** clock.
//!
//! PDH is best-effort: on the target host the counter registry is broken
//! (`c0000bc4`), so a PDH failure of any status is a normal absence with one
//! debug log, never an error and never a retry loop. The chain always falls
//! through to a source that does not depend on PDH.

use super::cpu_power_info::{select_mhz, ProcessorPower};
#[cfg(windows)]
use super::cpu_power_info::NtProcessorPower;

#[cfg(windows)]
use windows_sys::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterValue,
    PdhOpenQueryW, PDH_FMT_COUNTERVALUE, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY,
};

/// `_Total` keeps the estimate one counter read instead of one per processor.
#[cfg(windows)]
const COUNTER_PATH: &str = r"\Processor Information(_Total)\% Processor Performance";

/// Which source produced a reading. Only host logs/diagnostics consume it; it
/// is not a telemetry wire key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuFreqSource {
    /// LHM's MSR core-clock average, already in the sample.
    LhmMsr,
    /// The PDH `% Processor Performance` estimate.
    PdhEstimate,
    /// `NtPowerInformation(ProcessorInformation)`.
    PowerInformation,
    /// `HKLM\HARDWARE\DESCRIPTION\System\CentralProcessor\0\~MHz` - a
    /// BASE clock, not the current clock.
    RegistryBase,
}

impl CpuFreqSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::LhmMsr => "lhm-msr",
            Self::PdhEstimate => "pdh-estimate",
            Self::PowerInformation => "power-information",
            Self::RegistryBase => "registry-base",
        }
    }
}

/// One reading and the source that produced it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CpuFreqReading {
    pub mhz: f64,
    pub source: CpuFreqSource,
}

/// The live input of the estimator: the formatted `% Processor Performance`.
pub trait PerformancePercent: Send {
    fn read_percent(&mut self) -> Option<f64>;
}

/// The non-MSR `cpuFreqMhz` chain for one telemetry lane. The registry base
/// clock is read once (it does not change), so a tick costs one PDH read plus,
/// only when PDH fails, one `NtPowerInformation` call.
pub struct CpuFrequency {
    /// Host base clock from the registry. Also scales the PDH estimate.
    max_clock_mhz: Option<u32>,
    percent: Option<Box<dyn PerformancePercent>>,
    power_info: Option<Box<dyn ProcessorPower>>,
}

impl CpuFrequency {
    pub fn new() -> Self {
        #[cfg(windows)]
        {
            Self::with_sources(
                max_clock_mhz(),
                PdhProcessorPerformance::open().map(|counter| Box::new(counter) as Box<dyn PerformancePercent>),
                Some(Box::new(NtProcessorPower::new())),
            )
        }
        #[cfg(not(windows))]
        { Self::with_sources(None, None, None) }
    }

    /// Construction seam kept for the existing lane tests: a base clock and a
    /// performance-counter source, no power-info source.
    pub fn with_percent(max_clock_mhz: Option<u32>, percent: Option<Box<dyn PerformancePercent>>) -> Self {
        Self::with_sources(max_clock_mhz, percent, None)
    }

    /// Full construction seam: every non-MSR source is injectable so the
    /// precedence chain is testable without a live call.
    pub fn with_sources(
        max_clock_mhz: Option<u32>,
        percent: Option<Box<dyn PerformancePercent>>,
        power_info: Option<Box<dyn ProcessorPower>>,
    ) -> Self {
        Self { max_clock_mhz, percent, power_info }
    }

    /// The first source that resolves, in precedence order. The registry base
    /// clock is the last resort and is labelled `registry-base`.
    pub fn sample_reading(&mut self) -> Option<CpuFreqReading> {
        // 1. PDH estimate. `estimate_mhz` needs both the percentage and the
        //    base clock, so a missing base also skips the estimate.
        let percent = self.percent.as_mut().and_then(|percent| percent.read_percent());
        if let Some(mhz) = estimate_mhz(percent, self.max_clock_mhz) {
            return Some(CpuFreqReading { mhz, source: CpuFreqSource::PdhEstimate });
        }
        // 2. NtPowerInformation(ProcessorInformation). Read only after PDH
        //    failed, so a healthy PDH host never pays for the extra call.
        if let Some(mhz) = self
            .power_info
            .as_mut()
            .and_then(|source| source.read())
            .and_then(|rows| select_mhz(&rows))
        {
            return Some(CpuFreqReading { mhz, source: CpuFreqSource::PowerInformation });
        }
        // 3. Registry `~MHz` is the BASE clock Windows records at boot, not the
        //    current clock. Only reachable when all three live sources failed;
        //    the label keeps that limitation visible to the log consumer.
        let base = self.max_clock_mhz.filter(|mhz| *mhz > 0)?;
        Some(CpuFreqReading { mhz: f64::from(base), source: CpuFreqSource::RegistryBase })
    }

    /// The reading's MHz without its source label.
    pub fn sample(&mut self) -> Option<f64> {
        self.sample_reading().map(|reading| reading.mhz)
    }
}

/// `round(MaxClockSpeed × "% Processor Performance" / 100)`. Null unless both
/// inputs are positive and finite, so an unavailable counter or base clock
/// degrades to no value instead of 0 MHz.
pub fn estimate_mhz(perf_pct: Option<f64>, max_clock_mhz: Option<u32>) -> Option<f64> {
    let percent = perf_pct.filter(|percent| percent.is_finite() && *percent > 0.0)?;
    let base = max_clock_mhz.filter(|mhz| *mhz > 0)?;
    let mhz = (percent * f64::from(base) / 100.0).round();
    (mhz > 0.0).then_some(mhz)
}

/// The static base clock the perf counter is scaled against. This is the value
/// WMI publishes as `Win32_Processor.MaxClockSpeed`; Windows records it in the
/// processor description key, so reading it there avoids a WMI/PowerShell
/// round trip and any new dependency. Read once by [`CpuFrequency::new`].
///
/// It is a BASE clock: the chain only publishes it, labelled `registry-base`,
/// after PDH and `NtPowerInformation` both failed.
#[cfg(windows)]
fn max_clock_mhz() -> Option<u32> {
    use winreg::{enums::HKEY_LOCAL_MACHINE, RegKey};
    let cpu = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0").ok()?;
    let mhz: u32 = cpu.get_value("~MHz").ok()?;
    (mhz > 0).then_some(mhz)
}

/// One debug log per process for a PDH failure. Any status, including
/// `c0000bc4` (a broken counter registry), is a normal absence: no error, no
/// retry loop, and the caller falls through to the next source.
#[cfg(windows)]
fn log_pdh_failure_once(status: u32) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "[telemetry] cpuFreqMhz PDH '% Processor Performance' unavailable (status 0x{status:08x}); using the next source"
        );
    }
}

#[cfg(windows)]
struct PdhProcessorPerformance {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
}

#[cfg(windows)]
impl PdhProcessorPerformance {
    /// Opens and primes the counter. `% Processor Performance` is
    /// PERF_AVERAGE_BULK (a delta between two collects), so the first
    /// formatted read needs an earlier collect to compare against.
    fn open() -> Option<Self> {
        let path: Vec<u16> = COUNTER_PATH.encode_utf16().chain(std::iter::once(0)).collect();
        let mut query = std::ptr::null_mut();
        let status = unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) };
        if status != 0 {
            log_pdh_failure_once(status as u32);
            return None;
        }
        let mut counter = std::ptr::null_mut();
        let status = unsafe { PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) };
        if status != 0 {
            log_pdh_failure_once(status as u32);
            unsafe { PdhCloseQuery(query); }
            return None;
        }
        let _ = unsafe { PdhCollectQueryData(query) };
        Some(Self { query, counter })
    }
}

#[cfg(windows)]
impl PerformancePercent for PdhProcessorPerformance {
    fn read_percent(&mut self) -> Option<f64> {
        let status = unsafe { PdhCollectQueryData(self.query) };
        if status != 0 {
            log_pdh_failure_once(status as u32);
            return None;
        }
        let mut value: PDH_FMT_COUNTERVALUE = unsafe { std::mem::zeroed() };
        let mut counter_type = 0u32;
        let status = unsafe { PdhGetFormattedCounterValue(self.counter, PDH_FMT_DOUBLE, &mut counter_type, &mut value) };
        if status != 0 || value.CStatus != 0 {
            log_pdh_failure_once(if status != 0 { status as u32 } else { value.CStatus });
            return None;
        }
        let percent = unsafe { value.Anonymous.doubleValue };
        (percent.is_finite() && percent > 0.0).then_some(percent)
    }
}

#[cfg(windows)]
impl Drop for PdhProcessorPerformance {
    fn drop(&mut self) { unsafe { PdhCloseQuery(self.query); } }
}
// PDH query handles are only touched through the owning lane thread.
#[cfg(windows)]
unsafe impl Send for PdhProcessorPerformance {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::cpu_power_info::ProcessorMhz;

    struct FixedPercent(Option<f64>);
    impl PerformancePercent for FixedPercent {
        fn read_percent(&mut self) -> Option<f64> { self.0 }
    }

    struct FixedPower(Option<Vec<ProcessorMhz>>);
    impl ProcessorPower for FixedPower {
        fn read(&mut self) -> Option<Vec<ProcessorMhz>> { self.0.clone() }
    }

    fn rows() -> Vec<ProcessorMhz> {
        vec![
            ProcessorMhz { number: 0, current_mhz: 800, max_mhz: 4200 },
            ProcessorMhz { number: 1, current_mhz: 4200, max_mhz: 4200 },
        ]
    }

    #[test]
    fn estimate_scales_the_base_clock_by_the_performance_percentage() {
        // Electron's pinned example: round(3301 × 130 / 100) = 4291 MHz.
        assert_eq!(estimate_mhz(Some(130.0), Some(3301)), Some(4291.0));
        assert_eq!(estimate_mhz(Some(100.0), Some(3000)), Some(3000.0));
        // Half-up rounding: 101.85% of 3000 is 3055.5 MHz.
        assert_eq!(estimate_mhz(Some(101.85), Some(3000)), Some(3056.0));
    }

    #[test]
    fn estimate_degrades_to_none_instead_of_zero() {
        assert_eq!(estimate_mhz(None, Some(3301)), None, "missing counter");
        assert_eq!(estimate_mhz(Some(130.0), None), None, "missing MaxClockSpeed");
        assert_eq!(estimate_mhz(Some(130.0), Some(0)), None, "zero MaxClockSpeed");
        assert_eq!(estimate_mhz(Some(0.0), Some(3301)), None, "an MSR-less zero reading is not a clock");
        assert_eq!(estimate_mhz(Some(-5.0), Some(3301)), None);
        assert_eq!(estimate_mhz(Some(f64::NAN), Some(3301)), None);
        assert_eq!(estimate_mhz(Some(f64::INFINITY), Some(3301)), None);
    }

    #[test]
    fn lane_estimate_uses_the_counter_and_never_publishes_zero() {
        let counter = || Some(Box::new(FixedPercent(Some(130.0))) as Box<dyn PerformancePercent>);
        assert_eq!(CpuFrequency::with_percent(Some(3301), counter()).sample(), Some(4291.0));
        // Without a counter the registry base is the labelled last resort.
        let mut registry = CpuFrequency::with_percent(Some(3301), Some(Box::new(FixedPercent(None))));
        assert_eq!(registry.sample_reading(),
            Some(CpuFreqReading { mhz: 3301.0, source: CpuFreqSource::RegistryBase }));
        assert_eq!(CpuFrequency::with_percent(None, counter()).sample(), None);
        assert_eq!(CpuFrequency::with_percent(Some(3301), None).sample(),
            Some(3301.0), "registry base is the fallback, not a zero");
    }

    #[test]
    fn the_chain_prefers_pdh_then_power_information_then_registry_base() {
        // PDH wins when both PDH and power-info resolve.
        let mut freq = CpuFrequency::with_sources(
            Some(4192),
            Some(Box::new(FixedPercent(Some(100.0)))),
            Some(Box::new(FixedPower(Some(rows())))),
        );
        assert_eq!(freq.sample_reading(),
            Some(CpuFreqReading { mhz: 4192.0, source: CpuFreqSource::PdhEstimate }));

        // PDH absent -> NtPowerInformation picks the busiest logical CPU.
        let mut freq = CpuFrequency::with_sources(
            Some(4192),
            Some(Box::new(FixedPercent(None))),
            Some(Box::new(FixedPower(Some(rows())))),
        );
        assert_eq!(freq.sample_reading(),
            Some(CpuFreqReading { mhz: 4200.0, source: CpuFreqSource::PowerInformation }));

        // PDH and power-info absent -> the base clock, explicitly labelled.
        let mut freq = CpuFrequency::with_sources(
            Some(4192),
            Some(Box::new(FixedPercent(None))),
            Some(Box::new(FixedPower(None))),
        );
        assert_eq!(freq.sample_reading(),
            Some(CpuFreqReading { mhz: 4192.0, source: CpuFreqSource::RegistryBase }));

        // Everything absent -> no reading at all.
        let mut freq = CpuFrequency::with_sources(None, None, None);
        assert_eq!(freq.sample_reading(), None);
    }

    /// Live, read-only proof that the counter path and the base clock resolve
    /// on this host (no MSR, no driver, no GPU access). Ignored by default like
    /// the other live checks: `cargo test --lib cpu_frequency -- --ignored`.
    #[test]
    #[ignore]
    fn live_host_reports_a_clock_estimate() {
        let base = max_clock_mhz().expect("HKLM processor description publishes ~MHz");
        assert!(base >= 100, "implausible base clock {base}");
        let mut frequency = CpuFrequency::new();
        std::thread::sleep(std::time::Duration::from_millis(250));
        let reading = frequency.sample_reading().expect("at least one source resolves");
        assert!((500.0..=15_000.0).contains(&reading.mhz),
            "implausible estimate {} from source {}", reading.mhz, reading.source.label());
    }
}