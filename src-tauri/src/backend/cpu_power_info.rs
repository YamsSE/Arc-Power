//! `NtPowerInformation(ProcessorInformation)` CPU-clock source.
//!
//! The third `cpuFreqMhz` source, for machines where LibreHardwareMonitor
//! cannot read the MSR core clock (no PawnIO/WinRing service) and PDH is
//! unreliable. It is a read-only, unprivileged call: `CallNtPowerInformation`
//! returns one `PROCESSOR_POWER_INFORMATION` per logical processor, so it
//! needs no elevation, no driver and no vendor SDK.
//!
//! `CurrentMhz` is the processor's maximum nominal clock multiplied by the
//! current throttle: a throttle-scaled nominal frequency, not an
//! instantaneous measured clock. `MaxMhz` is the maximum nominal clock. Some
//! systems leave `CurrentMhz` at 0 and only fill `MaxMhz`, which is why
//! [`select_mhz`] falls back to the maximum field. That fallback is still a
//! power-management reading, not the registry base clock, so the source label
//! stays `power-information`.

#[cfg(windows)]
use windows::Win32::System::Power::{
    CallNtPowerInformation, ProcessorInformation, PROCESSOR_POWER_INFORMATION,
};

/// One logical processor's clock row, reduced to what the chain needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessorMhz {
    pub number: u32,
    pub current_mhz: u32,
    pub max_mhz: u32,
}

/// The busiest logical CPU's current clock, else the maximum clock, else
/// nothing. A row is only used when its field is positive, so an all-zero
/// table degrades to `None` instead of a fabricated 0 MHz.
pub fn select_mhz(rows: &[ProcessorMhz]) -> Option<f64> {
    let current = rows.iter().map(|row| row.current_mhz).max().filter(|mhz| *mhz > 0);
    let maximum = || rows.iter().map(|row| row.max_mhz).max().filter(|mhz| *mhz > 0);
    current.or_else(maximum).map(f64::from)
}

/// Read-only processor clock source. Tests inject a fixed implementation so
/// the source chain can be exercised without touching the live API.
pub trait ProcessorPower: Send {
    fn read(&mut self) -> Option<Vec<ProcessorMhz>>;
}

/// `CallNtPowerInformation(ProcessorInformation)`: no elevation, no driver
/// install, readable from an ordinary session.
#[cfg(windows)]
pub struct NtProcessorPower {
    logical_cpus: u32,
}

#[cfg(windows)]
impl NtProcessorPower {
    pub fn new() -> Self {
        Self { logical_cpus: logical_cpu_count() }
    }
}

#[cfg(windows)]
impl Default for NtProcessorPower {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
impl ProcessorPower for NtProcessorPower {
    fn read(&mut self) -> Option<Vec<ProcessorMhz>> {
        let count = self.logical_cpus.max(1) as usize;
        let mut buffer = vec![PROCESSOR_POWER_INFORMATION::default(); count];
        let bytes = count
            .checked_mul(std::mem::size_of::<PROCESSOR_POWER_INFORMATION>())?;
        let bytes = u32::try_from(bytes).ok()?;
        // A negative NTSTATUS is a failure; anything >= 0 is success
        // (including the informational `STATUS_BUFFER_ALL_ZEROS`).
        let status = unsafe {
            CallNtPowerInformation(
                ProcessorInformation,
                None,
                0,
                Some(buffer.as_mut_ptr().cast()),
                bytes,
            )
        };
        if status.0 < 0 || buffer.is_empty() {
            return None;
        }
        Some(
            buffer
                .into_iter()
                .map(|row| ProcessorMhz {
                    number: row.Number,
                    current_mhz: row.CurrentMhz,
                    max_mhz: row.MaxMhz,
                })
                .collect(),
        )
    }
}

/// Every logical processor across all active groups, so the output buffer is
/// exactly the number of `PROCESSOR_POWER_INFORMATION` rows the API writes.
#[cfg(windows)]
fn logical_cpu_count() -> u32 {
    use windows_sys::Win32::System::Threading::{GetActiveProcessorCount, ALL_PROCESSOR_GROUPS};
    let count = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) };
    count.max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(number: u32, current_mhz: u32, max_mhz: u32) -> ProcessorMhz {
        ProcessorMhz { number, current_mhz, max_mhz }
    }

    #[test]
    fn select_mhz_prefers_the_busiest_logical_cpu() {
        let rows = [
            row(0, 800, 4200),
            row(1, 4200, 4200),
            row(2, 3000, 4200),
        ];
        assert_eq!(select_mhz(&rows), Some(4200.0), "the busiest logical CPU wins");
        let partial = [row(0, 1200, 4200), row(1, 3600, 4200)];
        assert_eq!(select_mhz(&partial), Some(3600.0));
    }

    #[test]
    fn select_mhz_falls_back_to_max_clock_when_current_is_zero() {
        let rows = [row(0, 0, 3400), row(1, 0, 4192)];
        assert_eq!(select_mhz(&rows), Some(4192.0));
    }

    #[test]
    fn select_mhz_is_none_without_a_positive_reading() {
        assert_eq!(select_mhz(&[]), None);
        assert_eq!(select_mhz(&[row(0, 0, 0), row(1, 0, 0)]), None);
    }

    /// Live, read-only proof that the API resolves on this host. Ignored by
    /// default like the other live checks:
    /// `cargo test --lib cpu_power_info -- --ignored`.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn cpu_power_info_live() {
        let mut source = NtProcessorPower::new();
        let rows = source.read().expect("CallNtPowerInformation(ProcessorInformation) must succeed");
        println!("{rows:#?}");
        assert!(!rows.is_empty(), "at least one logical processor row");
    }
}
