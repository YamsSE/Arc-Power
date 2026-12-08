//! Read-only DXGI adapter identity for OS-only inventory rows.
//!
//! The synthetic OS rows carry PCI ids but no LUID, which blocks the
//! D3DKMT/PDH utilization path. DXGI is the documented place to map a PCI
//! identity to a Windows adapter LUID, so this module enumerates the DXGI
//! adapters (read-only, no device creation) and exposes a pure selector.
//!
//! Selection fails closed: a row resolves only when exactly one adapter
//! matches. Two identical adapters, or a vendor/device-only match with more
//! than one candidate, stay unresolved instead of guessing by ordinal.
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::d3dkmt_util::Luid;

/// A DXGI adapter reduced to the fields the OS inventory can match on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DxgiAdapter {
    pub vendor_id: u16,
    pub device_id: u16,
    pub subsys_id: u16,
    pub subsys_vendor_id: u16,
    pub luid: Luid,
}

/// The process-wide DXGI cache lifetime. Telemetry may ask for the inventory
/// every tick; the enumeration itself must not run that often.
const CACHE_TTL: Duration = Duration::from_secs(5);

static CACHE: Mutex<Option<(Instant, Vec<DxgiAdapter>)>> = Mutex::new(None);

/// Format a LUID the way the renderer and PDH instance names spell it.
pub fn format_luid(luid: Luid) -> String {
    format!("0x{:08x}:0x{:08x}", luid.high, luid.low)
}

/// Split the packed `DXGI_ADAPTER_DESC1.SubSysId` value: the high 16 bits
/// are the subsystem DEVICE id, the low 16 bits are the subsystem VENDOR id.
/// For `SUBSYS_88111EAE` this is `(0x8811, 0x1EAE)`.
pub fn split_dxgi_subsys(value: u32) -> (u16, u16) {
    ((value >> 16) as u16, value as u16)
}

/// Convert a DXGI descriptor identity to the OS-inventory pair, dropping
/// software adapters and values that cannot fit the PCI id width.
fn adapter_identity(
    vendor_id: u32,
    device_id: u32,
    subsys: u32,
    software: bool,
) -> Option<(u16, u16, u16, u16)> {
    if software || vendor_id > u16::MAX as u32 || device_id > u16::MAX as u32 {
        return None;
    }
    let (subsys_id, subsys_vendor_id) = split_dxgi_subsys(subsys);
    Some((vendor_id as u16, device_id as u16, subsys_id, subsys_vendor_id))
}

/// Pick a LUID only on a unique match.
///
/// With a usable subsystem pair (device + vendor, both non-zero), the match
/// must be exact on vendor, device, subsystem device and subsystem vendor.
/// Without a usable pair, a single vendor/device candidate is enough; zero or
/// multiple candidates return `None`.
pub fn select_luid(
    vendor_id: u16,
    device_id: u16,
    subsys_id: Option<u16>,
    subsys_vendor_id: Option<u16>,
    adapters: &[DxgiAdapter],
) -> Option<Luid> {
    let candidates: Vec<&DxgiAdapter> = adapters
        .iter()
        .filter(|adapter| adapter.vendor_id == vendor_id && adapter.device_id == device_id)
        .collect();
    if candidates.is_empty() {
        return None;
    }
    match (
        subsys_id.filter(|value| *value != 0),
        subsys_vendor_id.filter(|value| *value != 0),
    ) {
        (Some(subsys_id), Some(subsys_vendor_id)) => {
            let mut matching = candidates.iter().filter(|adapter| {
                adapter.subsys_id == subsys_id && adapter.subsys_vendor_id == subsys_vendor_id
            });
            let first = matching.next()?;
            if matching.next().is_some() {
                return None;
            }
            Some(first.luid)
        }
        _ if candidates.len() == 1 => Some(candidates[0].luid),
        _ => None,
    }
}

/// A snapshot of the DXGI adapters, refreshed at most once per `CACHE_TTL`.
/// A poisoned lock degrades to a direct enumeration rather than a panic.
pub fn adapters_snapshot() -> Vec<DxgiAdapter> {
    let now = Instant::now();
    if let Ok(mut cache) = CACHE.lock() {
        if let Some((at, adapters)) = cache.as_ref() {
            if now.duration_since(*at) < CACHE_TTL {
                return adapters.clone();
            }
        }
        let adapters = enumerate();
        *cache = Some((now, adapters.clone()));
        return adapters;
    }
    enumerate()
}

#[cfg(windows)]
fn enumerate() -> Vec<DxgiAdapter> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_NOT_FOUND,
    };

    let factory: IDXGIFactory1 = match unsafe { CreateDXGIFactory1() } {
        Ok(factory) => factory,
        Err(_) => return Vec::new(),
    };
    let mut adapters = Vec::new();
    for index in 0..32u32 {
        match unsafe { factory.EnumAdapters1(index) } {
            Ok(adapter) => match unsafe { adapter.GetDesc1() } {
                Ok(description) => {
                    let software =
                        (description.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0;
                    let Some((vendor_id, device_id, subsys_id, subsys_vendor_id)) =
                        adapter_identity(
                            description.VendorId,
                            description.DeviceId,
                            description.SubSysId,
                            software,
                        )
                    else {
                        continue;
                    };
                    adapters.push(DxgiAdapter {
                        vendor_id,
                        device_id,
                        subsys_id,
                        subsys_vendor_id,
                        luid: Luid {
                            high: description.AdapterLuid.HighPart as u32,
                            low: description.AdapterLuid.LowPart,
                        },
                    });
                }
                Err(_) => { /* skip an adapter without a description */ }
            },
            Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(_) => continue,
        }
    }
    adapters
}

#[cfg(not(windows))]
fn enumerate() -> Vec<DxgiAdapter> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(
        vendor_id: u16,
        device_id: u16,
        subsys_id: u16,
        subsys_vendor_id: u16,
        high: u32,
        low: u32,
    ) -> DxgiAdapter {
        DxgiAdapter {
            vendor_id,
            device_id,
            subsys_id,
            subsys_vendor_id,
            luid: Luid { high, low },
        }
    }

    fn adapter_from_dxgi_pair(
        vendor_id: u16,
        device_id: u16,
        pair: u32,
        high: u32,
        low: u32,
    ) -> DxgiAdapter {
        let (subsys_id, subsys_vendor_id) = split_dxgi_subsys(pair);
        adapter(vendor_id, device_id, subsys_id, subsys_vendor_id, high, low)
    }

    #[test]
    fn dxgi_subsystem_id_splits_device_high_vendor_low() {
        assert_eq!(split_dxgi_subsys(0x8811_1EAE), (0x8811, 0x1EAE));
        assert_eq!(split_dxgi_subsys(0x6001_1849), (0x6001, 0x1849));
    }

    #[test]
    fn a_unique_vendor_device_match_resolves_with_or_without_the_pair() {
        let adapters = [adapter_from_dxgi_pair(0x1002, 0x7550, 0x8811_1EAE, 0, 0xadfb)];
        assert_eq!(
            select_luid(0x1002, 0x7550, None, None, &adapters),
            Some(Luid { high: 0, low: 0xadfb }),
        );
        assert_eq!(
            select_luid(0x1002, 0x7550, Some(0x8811), Some(0x1EAE), &adapters),
            Some(Luid { high: 0, low: 0xadfb }),
        );
    }

    #[test]
    fn the_real_subsystem_pair_must_match_both_halves() {
        let adapters = [adapter_from_dxgi_pair(0x1002, 0x7550, 0x8811_1EAE, 0, 0xadfb)];
        assert_eq!(
            select_luid(0x1002, 0x7550, Some(0x1EAE), Some(0x8811), &adapters),
            None,
            "swapping device and vendor halves must not resolve",
        );
        assert_eq!(
            select_luid(0x1002, 0x7550, Some(0x8811), Some(0x1458), &adapters),
            None,
            "the vendor half must match too",
        );
    }

    #[test]
    fn a_distinguishing_subsystem_pair_selects_between_identical_models() {
        let adapters = [
            adapter_from_dxgi_pair(0x1002, 0x7550, 0x8811_1EAE, 0, 0x11),
            adapter_from_dxgi_pair(0x1002, 0x7550, 0x8812_1EAE, 0, 0x22),
        ];
        assert_eq!(
            select_luid(0x1002, 0x7550, Some(0x8811), Some(0x1EAE), &adapters),
            Some(Luid { high: 0, low: 0x11 }),
        );
        assert_eq!(
            select_luid(0x1002, 0x7550, Some(0x8812), Some(0x1EAE), &adapters),
            Some(Luid { high: 0, low: 0x22 }),
        );
    }

    #[test]
    fn two_identical_subsystem_pairs_fail_closed() {
        let adapters = [
            adapter_from_dxgi_pair(0x1002, 0x7550, 0x8811_1EAE, 0, 0x11),
            adapter_from_dxgi_pair(0x1002, 0x7550, 0x8811_1EAE, 0, 0x22),
        ];
        assert_eq!(select_luid(0x1002, 0x7550, Some(0x8811), Some(0x1EAE), &adapters), None);
        assert_eq!(select_luid(0x1002, 0x7550, None, None, &adapters), None);
    }

    #[test]
    fn a_vendor_device_only_match_with_multiple_candidates_fails_closed() {
        let adapters = [
            adapter_from_dxgi_pair(0x1002, 0x7550, 0x8811_1EAE, 0, 0x11),
            adapter_from_dxgi_pair(0x1002, 0x7550, 0x8812_1EAE, 0, 0x22),
        ];
        assert_eq!(select_luid(0x1002, 0x7550, None, None, &adapters), None);
    }

    #[test]
    fn a_missing_device_or_unknown_subsystem_pair_does_not_resolve() {
        let adapters = [adapter_from_dxgi_pair(0x1002, 0x7550, 0x8811_1EAE, 0, 0x11)];
        assert_eq!(select_luid(0x10de, 0x2684, None, None, &adapters), None);
        assert_eq!(select_luid(0x1002, 0x7550, Some(0x9999), Some(0x1EAE), &adapters), None);
        assert_eq!(
            select_luid(0x1002, 0x7550, Some(0), Some(0), &adapters),
            Some(Luid { high: 0, low: 0x11 }),
            "a zero subsystem pair is treated as absent",
        );
    }

    #[test]
    fn an_igpu_and_a_dgpu_each_resolve_to_their_own_luid() {
        let adapters = [
            adapter_from_dxgi_pair(0x8086, 0x4680, 0, 0, 0x33),
            adapter_from_dxgi_pair(0x1002, 0x7550, 0x8811_1EAE, 1, 0x44),
        ];
        assert_eq!(select_luid(0x8086, 0x4680, None, None, &adapters), Some(Luid { high: 0, low: 0x33 }));
        assert_eq!(
            select_luid(0x1002, 0x7550, Some(0x8811), Some(0x1EAE), &adapters),
            Some(Luid { high: 1, low: 0x44 }),
        );
    }

    #[test]
    fn software_and_wide_pci_identities_are_not_candidates() {
        let software = adapter_identity(0x1002, 0x7550, 0x8811_1EAE, true);
        assert_eq!(software, None, "a software adapter must not shadow the real card");
        let real = adapter_identity(0x1002, 0x7550, 0x8811_1EAE, false)
            .expect("the real descriptor is usable");
        let adapter = DxgiAdapter {
            vendor_id: real.0,
            device_id: real.1,
            subsys_id: real.2,
            subsys_vendor_id: real.3,
            luid: Luid { high: 0, low: 0xadfb },
        };
        assert_eq!(
            select_luid(0x1002, 0x7550, Some(0x8811), Some(0x1EAE), &[adapter]),
            Some(Luid { high: 0, low: 0xadfb }),
        );
        assert_eq!(adapter_identity(0x1_0000, 0x7550, 0x8811_1EAE, false), None);
        assert_eq!(adapter_identity(0x1002, 0x1_0000, 0x8811_1EAE, false), None);
    }

    #[test]
    fn an_empty_enumeration_resolves_nothing() {
        assert_eq!(select_luid(0x1002, 0x7550, Some(0x8811), Some(0x1EAE), &[]), None);
    }

    #[test]
    fn the_luid_string_is_the_high_then_low_spelling() {
        assert_eq!(format_luid(Luid { high: 0, low: 0xadfb }), "0x00000000:0x0000adfb");
        assert_eq!(format_luid(Luid { high: 0x00000001, low: 0x00000002 }), "0x00000001:0x00000002");
    }
}
