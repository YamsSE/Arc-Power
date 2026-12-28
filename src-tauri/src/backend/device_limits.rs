//! Per-device tuning limits (port of src/renderer/pure/device-limits.ts).
//! The table caps documented stock/advanced ceilings; driver ranges remain
//! the runtime authority and the apply gates consume these values pre-clamp.
use serde_json::Value;

pub const A770_PCI_DEVICE_ID: &str = "0x000056a0";
pub const A750_PCI_DEVICE_ID: &str = "0x000056a1";
pub const A380_PCI_DEVICE_ID: &str = "0x000056a5";
pub const A310_PCI_DEVICE_ID: &str = "0x000056a6";
pub const A580_PCI_DEVICE_ID: &str = "0x000056a2";
pub const STD_PL_MAX_W: f64 = 252.0;
pub const STD_TL_MAX_C: f64 = 90.0;
pub const EXTENDED_PL_MAX_W: f64 = 315.0;
pub const EXTENDED_TL_MAX_C: f64 = 115.0;

/// The Alchemist (DG2/A-series) negative voltage floor: -200 mV in BOTH the
/// stock and the advanced shape. A-series cards are unstable beyond it, so
/// the offered range must never go lower. This mirrors the renderer
/// authority (src/renderer/pure/device-limits.ts ALCHEMIST_VOLT_FLOOR_V) and
/// the independent write-path clamps (apply_gates, sysman_voltage); the
/// Battlemage -0.500/-0.800 floors belong to non-DG2 rows only.
pub const ALCHEMIST_VOLT_FLOOR_V: f64 = -0.200;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ControlLimit {
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub step: Option<f64>,
    /// Documentation marker; the finalize layer ignores it.
    pub unclamp: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DeviceLimits {
    pub listed: bool,
    pub power_limit_w: Option<ControlLimit>,
    pub temp_limit_c: Option<ControlLimit>,
    pub gpu_volt_offset_v: Option<ControlLimit>,
}

fn limit(max: Option<f64>) -> ControlLimit { ControlLimit { max, ..ControlLimit::default() } }

/// D-PTL held-write message, shared by every native tuning apply core: Panther
/// Lake laptop iGPUs report driver state for display, but their tuning
/// parameters cannot be changed, so no write is sent and the control answers
/// with this held (unsupported) refusal instead.
pub const PANTHER_LAKE_TUNING_HELD_MESSAGE: &str = "Tuning writes are not yet validated for Panther Lake: this laptop iGPU's parameters cannot be changed. Driver-reported readings are shown read-only.";

/// Panther Lake iGPU PCI device ids (8086:B080/B081/B082/B084/B090 - the
/// family Task 1 fixtures use), as normalized 4-hex-digit device ids.
pub const PANTHER_LAKE_PCI_DEVICE_IDS: [&str; 5] = ["b080", "b081", "b082", "b084", "b090"];

/// Normalize a PCI id rendering ("0x0000B080", "B080", 0xb080 as text) to its
/// last-4-hex-digit form; empty for anything that is not 1-8 hex digits.
fn normalize_pci_id(value: Option<&str>) -> String {
    let Some(value) = value else { return String::new() };
    let text = value.trim().to_ascii_lowercase();
    let text = text.strip_prefix("0x").unwrap_or(&text);
    if text.is_empty() || text.len() > 8 || !text.chars().all(|c| c.is_ascii_hexdigit()) {
        return String::new();
    }
    let padded = format!("{text:0>4}");
    padded[padded.len().saturating_sub(4)..].to_owned()
}

fn pci_id_of(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => normalize_pci_id(Some(text)),
        Some(Value::Number(number)) => number.as_u64().map(|n| normalize_pci_id(Some(&format!("{n:x}")))).unwrap_or_default(),
        _ => String::new(),
    }
}

/// True for a Panther Lake adapter: PCI device id in the B080 family, keyed on
/// PCI only - the marketing name is never consulted (a "B390"-named device on
/// a Battlemage-shaped e2xx PCI id is NOT Panther Lake). A present vendor id
/// must be Intel (8086); caps rows carry the device id without a vendor
/// field, so an absent vendor is accepted.
pub fn is_panther_lake_pci(pci_vendor_id: Option<&str>, pci_device_id: Option<&str>) -> bool {
    if !PANTHER_LAKE_PCI_DEVICE_IDS.contains(&normalize_pci_id(pci_device_id).as_str()) {
        return false;
    }
    let vendor = normalize_pci_id(pci_vendor_id);
    vendor.is_empty() || vendor == "8086"
}

/// True for the A380 (DG2 PCI device 0x56a5), normalized through the same
/// PCI-id parsing every other device row uses.
pub fn is_a380_pci(pci_device_id: Option<&str>) -> bool {
    normalize_pci_id(pci_device_id) == "56a5"
}

/// True for the A580 (DG2 PCI device 0x56a2), normalized through the same
/// PCI-id parsing every other device row uses.
pub(crate) fn is_a580_pci(pci_device_id: Option<&str>) -> bool {
    normalize_pci_id(pci_device_id) == "56a2"
}

/// True for a DG2/Alchemist adapter (the A-series): PCI device id 0x56xx.
/// Mirrors isAlchemistDeviceId in src/renderer/pure/device-limits.ts so an
/// UNLISTED DG2/mobile/Pro row still keeps the -200 mV Alchemist floor while
/// the Battlemage default row stays -0.500/-0.800.
fn is_alchemist_device_id(pci_device_id: Option<&str>) -> bool {
    let pci = normalize_pci_id(pci_device_id);
    pci.starts_with("56")
}

/// The device-row/caps form of is_panther_lake_pci: reads pciDeviceId
/// (or deviceId) and pciVendorId from a device or caps JSON object.
pub fn is_panther_lake_device(device: &Value) -> bool {
    let mut device_id = pci_id_of(device.get("pciDeviceId"));
    if device_id.is_empty() {
        device_id = pci_id_of(device.get("deviceId"));
    }
    let vendor = pci_id_of(device.get("pciVendorId"));
    is_panther_lake_pci(Some(&vendor), Some(&device_id))
}

#[cfg(test)]
fn volt(min: f64, max: Option<f64>, step: f64, unclamp: bool) -> ControlLimit {
    ControlLimit { min: Some(min), max, step: Some(step), unclamp }
}

const A770_STOCK: DeviceLimits = DeviceLimits {
    listed: true,
    power_limit_w: None,
    temp_limit_c: Some(ControlLimit { min: None, max: Some(90.0), step: None, unclamp: false }),
    gpu_volt_offset_v: Some(ControlLimit { min: Some(ALCHEMIST_VOLT_FLOOR_V), max: Some(0.234), step: Some(0.001), unclamp: false }),
};

const A770_ADVANCED: DeviceLimits = DeviceLimits {
    listed: true,
    power_limit_w: Some(ControlLimit { min: None, max: Some(375.0), step: None, unclamp: false }),
    temp_limit_c: Some(ControlLimit { min: None, max: Some(115.0), step: None, unclamp: false }),
    gpu_volt_offset_v: Some(ControlLimit { min: Some(ALCHEMIST_VOLT_FLOOR_V), max: Some(0.234), step: Some(0.001), unclamp: false }),
};

const A750_STOCK: DeviceLimits = DeviceLimits {
    listed: true,
    power_limit_w: None,
    temp_limit_c: Some(ControlLimit { min: None, max: Some(90.0), step: None, unclamp: false }),
    gpu_volt_offset_v: Some(ControlLimit { min: Some(ALCHEMIST_VOLT_FLOOR_V), max: None, step: Some(0.001), unclamp: true }),
};

const A750_ADVANCED: DeviceLimits = DeviceLimits {
    listed: true,
    power_limit_w: Some(ControlLimit { min: None, max: Some(270.0), step: None, unclamp: false }),
    temp_limit_c: Some(ControlLimit { min: None, max: Some(115.0), step: None, unclamp: false }),
    gpu_volt_offset_v: Some(ControlLimit { min: Some(ALCHEMIST_VOLT_FLOOR_V), max: None, step: Some(0.001), unclamp: true }),
};

const A380_STOCK: DeviceLimits = DeviceLimits {
    listed: true,
    power_limit_w: Some(ControlLimit { min: None, max: Some(66.0), step: None, unclamp: false }),
    temp_limit_c: Some(ControlLimit { min: None, max: Some(90.0), step: None, unclamp: false }),
    gpu_volt_offset_v: Some(ControlLimit { min: Some(ALCHEMIST_VOLT_FLOOR_V), max: None, step: Some(0.001), unclamp: false }),
};

const A380_ADVANCED: DeviceLimits = DeviceLimits {
    listed: true,
    power_limit_w: Some(ControlLimit { min: None, max: Some(225.0), step: None, unclamp: false }),
    temp_limit_c: Some(ControlLimit { min: None, max: Some(90.0), step: None, unclamp: false }),
    gpu_volt_offset_v: Some(ControlLimit { min: Some(ALCHEMIST_VOLT_FLOOR_V), max: None, step: Some(0.001), unclamp: false }),
};

const A310_ROW: DeviceLimits = DeviceLimits {
    listed: true,
    power_limit_w: Some(ControlLimit { min: None, max: Some(75.0), step: None, unclamp: false }),
    temp_limit_c: Some(ControlLimit { min: None, max: Some(90.0), step: None, unclamp: false }),
    gpu_volt_offset_v: Some(ControlLimit { min: Some(ALCHEMIST_VOLT_FLOOR_V), max: None, step: Some(0.001), unclamp: false }),
};

const A580_STOCK: DeviceLimits = DeviceLimits {
    listed: true,
    power_limit_w: Some(ControlLimit { min: None, max: Some(180.0), step: None, unclamp: false }),
    temp_limit_c: Some(ControlLimit { min: None, max: Some(90.0), step: None, unclamp: false }),
    gpu_volt_offset_v: Some(ControlLimit { min: Some(ALCHEMIST_VOLT_FLOOR_V), max: None, step: Some(0.001), unclamp: false }),
};

const A580_ADVANCED: DeviceLimits = DeviceLimits {
    listed: true,
    power_limit_w: Some(ControlLimit { min: None, max: Some(300.0), step: None, unclamp: false }),
    temp_limit_c: Some(ControlLimit { min: None, max: Some(90.0), step: None, unclamp: false }),
    gpu_volt_offset_v: Some(ControlLimit { min: Some(ALCHEMIST_VOLT_FLOOR_V), max: None, step: Some(0.001), unclamp: false }),
};

fn a770_pl_max(vendor: Option<&str>) -> Option<f64> {
    (vendor == Some("Intel (Limited Edition)")).then_some(228.0)
}

fn a750_pl_max(vendor: Option<&str>) -> Option<f64> {
    match vendor {
        Some("Intel (Limited Edition)") => Some(228.0),
        Some("ASRock" | "Acer") => Some(216.0),
        _ => None,
    }
}

/// Per-device row; an unlisted/missing PCI id keeps the default stock or
/// advanced shape. The JS null-input defensive path is not representable
/// because every native caller has a device identity.
pub fn device_limits_of(pci_device_id: Option<&str>, aib_vendor: Option<&str>, advanced: bool) -> DeviceLimits {
    let pci = pci_device_id.map(str::to_ascii_lowercase).unwrap_or_default();
    match pci.as_str() {
        A770_PCI_DEVICE_ID if advanced => A770_ADVANCED,
        A770_PCI_DEVICE_ID => DeviceLimits {
            power_limit_w: a770_pl_max(aib_vendor).map(|max| limit(Some(max))),
            ..A770_STOCK
        },
        A750_PCI_DEVICE_ID if advanced => A750_ADVANCED,
        A750_PCI_DEVICE_ID => DeviceLimits {
            power_limit_w: a750_pl_max(aib_vendor).map(|max| limit(Some(max))),
            ..A750_STOCK
        },
        A380_PCI_DEVICE_ID if advanced => A380_ADVANCED,
        A380_PCI_DEVICE_ID => A380_STOCK,
        A310_PCI_DEVICE_ID => A310_ROW,
        A580_PCI_DEVICE_ID if advanced => A580_ADVANCED,
        A580_PCI_DEVICE_ID => A580_STOCK,
        // D-PTL: Panther Lake laptop iGPUs get NO tuning row - never the
        // Battlemage default (PL/TL ceilings, -0.500/-0.800 V floor). The
        // 0 V volt min offers no negative offset; listed stays false so no
        // legacy/extended path opens, and every apply core holds PTL writes.
        _ if is_panther_lake_pci(None, pci_device_id) => DeviceLimits {
            listed: false,
            power_limit_w: None,
            temp_limit_c: None,
            gpu_volt_offset_v: Some(ControlLimit { min: Some(0.0), max: None, step: Some(0.001), unclamp: false }),
        },
        // Any DG2/A-series card, including an unlisted mobile/Pro row, keeps
        // the Alchemist -200 mV floor in BOTH shapes (the renderer authority
        // applies the same fallback). Only non-DG2 cards get the Battlemage
        // default row.
        _ if is_alchemist_device_id(pci_device_id) => {
            let mut limits = default_limits_of(advanced);
            if let Some(volt) = limits.gpu_volt_offset_v.as_mut() {
                volt.min = Some(ALCHEMIST_VOLT_FLOOR_V);
            }
            limits
        }
        _ => default_limits_of(advanced),
    }
}

pub fn default_limits_of(advanced: bool) -> DeviceLimits {
    DeviceLimits {
        listed: false,
        power_limit_w: Some(limit(Some(if advanced { EXTENDED_PL_MAX_W } else { STD_PL_MAX_W }))),
        temp_limit_c: Some(limit(Some(if advanced { EXTENDED_TL_MAX_C } else { STD_TL_MAX_C }))),
        gpu_volt_offset_v: Some(if advanced {
            ControlLimit { min: Some(-0.800), max: None, step: Some(0.001), unclamp: false }
        } else {
            ControlLimit { min: Some(-0.500), max: None, step: Some(0.001), unclamp: false }
        }),
    }
}

/// Identity fields from a caps/device JSON object, mirroring the JS keys.
pub fn identity_of(device: &Value) -> (Option<String>, Option<String>) {
    let text = |key: &str| device.get(key).and_then(Value::as_str).map(str::to_owned);
    (text("pciDeviceId"), text("aibVendor"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pl(limits: &DeviceLimits) -> Option<f64> { limits.power_limit_w.and_then(|value| value.max) }
    fn tl(limits: &DeviceLimits) -> Option<f64> { limits.temp_limit_c.and_then(|value| value.max) }

    #[test]
    fn a770_rows_match_electron() {
        let stock = device_limits_of(Some(A770_PCI_DEVICE_ID), None, false);
        assert!(stock.listed); assert_eq!(pl(&stock), None); assert_eq!(tl(&stock), Some(90.0));
        assert_eq!(stock.gpu_volt_offset_v, Some(volt(ALCHEMIST_VOLT_FLOOR_V, Some(0.234), 0.001, false)));
        assert_eq!(pl(&device_limits_of(Some(A770_PCI_DEVICE_ID), Some("Intel (Limited Edition)"), false)), Some(228.0));
        assert_eq!(pl(&device_limits_of(Some(A770_PCI_DEVICE_ID), Some("ASRock"), false)), None);
        let advanced = device_limits_of(Some(A770_PCI_DEVICE_ID), None, true);
        assert_eq!((pl(&advanced), tl(&advanced)), (Some(375.0), Some(115.0)));
        assert_eq!(advanced.gpu_volt_offset_v, Some(volt(ALCHEMIST_VOLT_FLOOR_V, Some(0.234), 0.001, false)));
    }

    #[test]
    fn a750_rows_are_per_aib_and_keep_the_volt_unclamp() {
        let stock = device_limits_of(Some(A750_PCI_DEVICE_ID), Some("ASRock"), false);
        assert_eq!(pl(&stock), Some(216.0)); assert_eq!(tl(&stock), Some(90.0));
        assert_eq!(stock.gpu_volt_offset_v, Some(volt(ALCHEMIST_VOLT_FLOOR_V, None, 0.001, true)));
        assert_eq!(pl(&device_limits_of(Some(A750_PCI_DEVICE_ID), Some("Acer"), false)), Some(216.0));
        assert_eq!(pl(&device_limits_of(Some(A750_PCI_DEVICE_ID), Some("Intel (Limited Edition)"), false)), Some(228.0));
        assert_eq!(pl(&device_limits_of(Some(A750_PCI_DEVICE_ID), Some("Unknown"), false)), None);
        let advanced = device_limits_of(Some(A750_PCI_DEVICE_ID), Some("ASRock"), true);
        assert_eq!((pl(&advanced), tl(&advanced)), (Some(270.0), Some(115.0)));
        assert_eq!(advanced.gpu_volt_offset_v, Some(volt(ALCHEMIST_VOLT_FLOOR_V, None, 0.001, true)));
    }

    #[test]
    fn a380_a310_and_a580_rows_match_electron() {
        let a380 = device_limits_of(Some(A380_PCI_DEVICE_ID), None, false);
        assert_eq!((pl(&a380), tl(&a380)), (Some(66.0), Some(90.0)));
        assert_eq!(a380.gpu_volt_offset_v, Some(volt(ALCHEMIST_VOLT_FLOOR_V, None, 0.001, false)));
        let a380a = device_limits_of(Some(A380_PCI_DEVICE_ID), None, true);
        assert_eq!((pl(&a380a), tl(&a380a)), (Some(225.0), Some(90.0)));
        assert_eq!(a380a.gpu_volt_offset_v, Some(volt(ALCHEMIST_VOLT_FLOOR_V, None, 0.001, false)));
        for advanced in [false, true] {
            let a310 = device_limits_of(Some(A310_PCI_DEVICE_ID), None, advanced);
            assert_eq!((pl(&a310), tl(&a310)), (Some(75.0), Some(90.0)));
            assert_eq!(a310.gpu_volt_offset_v, Some(volt(ALCHEMIST_VOLT_FLOOR_V, None, 0.001, false)));
        }
        assert_eq!(pl(&device_limits_of(Some(A580_PCI_DEVICE_ID), None, false)), Some(180.0));
        assert_eq!(pl(&device_limits_of(Some(A580_PCI_DEVICE_ID), None, true)), Some(300.0));
    }

    #[test]
    fn every_alchemist_row_reports_the_200_mv_floor_in_both_shapes() {
        for pci in [
            A770_PCI_DEVICE_ID,
            A750_PCI_DEVICE_ID,
            A380_PCI_DEVICE_ID,
            A310_PCI_DEVICE_ID,
            A580_PCI_DEVICE_ID,
        ] {
            for advanced in [false, true] {
                let limits = device_limits_of(Some(pci), Some("ASRock"), advanced);
                assert_eq!(
                    limits.gpu_volt_offset_v.and_then(|volt| volt.min),
                    Some(ALCHEMIST_VOLT_FLOOR_V),
                    "{pci} advanced={advanced}: A-series floor is -200 mV",
                );
            }
        }
        // An unlisted DG2 row keeps the same floor; a Battlemage id keeps the
        // documented -0.500/-0.800 default.
        assert_eq!(
            device_limits_of(Some("0x000056b0"), None, false).gpu_volt_offset_v.and_then(|volt| volt.min),
            Some(ALCHEMIST_VOLT_FLOOR_V),
        );
        assert_eq!(
            device_limits_of(Some("0x000056b0"), None, true).gpu_volt_offset_v.and_then(|volt| volt.min),
            Some(ALCHEMIST_VOLT_FLOOR_V),
        );
        assert_eq!(
            device_limits_of(Some("0x0000e20b"), None, false).gpu_volt_offset_v.and_then(|volt| volt.min),
            Some(-0.5),
        );
        assert_eq!(
            device_limits_of(Some("0x0000e20b"), None, true).gpu_volt_offset_v.and_then(|volt| volt.min),
            Some(-0.8),
        );
    }

    #[test]
    fn unlisted_cards_keep_the_default_rows() {
        let stock = device_limits_of(Some("0x0000e20b"), Some("ASRock"), false);
        assert!(!stock.listed);
        assert_eq!((pl(&stock), tl(&stock)), (Some(252.0), Some(90.0)));
        assert_eq!(stock.gpu_volt_offset_v, Some(volt(-0.5, None, 0.001, false)));
        let advanced = default_limits_of(true);
        assert_eq!((pl(&advanced), tl(&advanced)), (Some(315.0), Some(115.0)));
        assert_eq!(advanced.gpu_volt_offset_v, Some(volt(-0.8, None, 0.001, false)));
    }

    #[test]
    fn panther_lake_rows_never_take_the_battlemage_default() {
        for pci in ["0x0000b080", "0x0000b082", "0x0000b081", "0x0000b084", "0x0000b090"] {
            for advanced in [false, true] {
                let limits = device_limits_of(Some(pci), None, advanced);
                assert!(!limits.listed, "{pci} advanced={advanced}");
                assert_eq!(limits.power_limit_w, None, "{pci}: no Battlemage PL ceiling");
                assert_eq!(limits.temp_limit_c, None, "{pci}: no Battlemage TL ceiling");
                assert_eq!(
                    limits.gpu_volt_offset_v,
                    Some(ControlLimit { min: Some(0.0), max: None, step: Some(0.001), unclamp: false }),
                    "{pci}: no negative volt offset offered",
                );
            }
        }
        // Detection is PCI-keyed: family ids match, Battlemage e2xx and a
        // non-Intel vendor never do, whatever the marketing name says.
        for id in PANTHER_LAKE_PCI_DEVICE_IDS {
            assert!(is_panther_lake_pci(Some("0x00008086"), Some(&format!("0x0000{id}"))), "{id}");
            assert!(is_panther_lake_pci(None, Some(id)), "{id} without vendor (caps row)");
        }
        assert!(!is_panther_lake_pci(Some("0x00008086"), Some("0x0000e20b")), "B390 name on e20b PCI is not PTL");
        assert!(!is_panther_lake_pci(Some("0x000010de"), Some("0x0000b080")), "non-Intel vendor");
        assert!(is_panther_lake_device(&json!({"pciDeviceId": "0x0000b080", "pciVendorId": "0x00008086"})));
        assert!(!is_panther_lake_device(&json!({"pciDeviceId": "0x0000e20b", "pciVendorId": "0x00008086"})));
        // B580 keeps its default row byte-identically (pinned above too).
        let b580 = device_limits_of(Some("0x0000e20b"), None, false);
        assert_eq!((pl(&b580), tl(&b580)), (Some(252.0), Some(90.0)));
    }

    #[test]
    fn a580_pci_helper_normalizes_only_device_56a2() {
        for id in [Some("0x000056a2"), Some("0x56a2"), Some("56A2"), Some(" 0x000056A2 ")] {
            assert!(is_a580_pci(id), "{id:?}");
        }
        for id in [None, Some(""), Some("not-a-pci"), Some("0x123456789"), Some("0x0000e20b"), Some("0x000056a0"), Some("0x000056a1"), Some("0x000056a5"), Some("0x000056a6")] {
            assert!(!is_a580_pci(id), "{id:?}");
        }
    }
}
