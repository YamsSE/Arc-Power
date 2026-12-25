//! Private, mock-only identity diagnostic for the bundled legacy IGCL runtime.
//! It owns no power/range surface and has no product call site.
use super::gpu_apply_identity::ApplyIdentity;
use std::ffi::c_void;

pub(crate) const LEGACY_ADAPTER_PROPERTIES_SIZE: u32 = 320;
pub(crate) const LEGACY_PCI_PROPERTIES_SIZE: u32 = 64;
pub(crate) const LEGACY_PCI_ADDRESS_SIZE: u32 = 24;
const LUID_SENTINEL: [u8; 8] = [0xa5; 8];
const INTEL_VENDOR: u32 = 0x8086;
const A380_DEVICE: u32 = 0x56a5;
const MAX_LEGACY_HANDLES: usize = 4096;

/// Eight-byte-aligned Windows LUID storage. The documented `pDeviceID` is an
/// in/out OS device ID, so a byte array's alignment 1 is not sufficient.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub(crate) struct LegacyLuidBuffer(u64);

impl LegacyLuidBuffer {
    pub(crate) fn sentinel() -> Self { Self(u64::from_ne_bytes(LUID_SENTINEL)) }
    pub(crate) fn bytes(&self) -> [u8; 8] { self.0.to_ne_bytes() }
    fn as_mut_ptr(&mut self) -> *mut c_void { (&mut self.0 as *mut u64).cast() }
}

/// Exact Code_Ver1.0 `ctl_device_adapter_properties_t` (version 0).
/// Reserved bytes are private so callers cannot mistake them for a BDF.
/// `CTL_MAX_RESERVED_SIZE` is 124; the struct's align-8 tail padding brings
/// the total to the documented 320 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct LegacyAdapterPropertiesV0 {
    size: u32,
    version: u8,
    device_id: *mut c_void,
    device_id_size: u32,
    device_type: i32,
    supported_subfunction_flags: u32,
    driver_version: u64,
    firmware_version: [u64; 3],
    pci_vendor_id: u32,
    pci_device_id: u32,
    rev_id: u32,
    num_eus_per_sub_slice: u32,
    num_sub_slices_per_slice: u32,
    num_slices: u32,
    name: [u8; 100],
    graphics_adapter_properties: u32,
    reserved: [u8; 124],
}

impl LegacyAdapterPropertiesV0 {
    pub(crate) fn v0(luid: &mut LegacyLuidBuffer) -> Self {
        // Every field is an integer, byte array or pointer; null/zero is valid.
        let mut value: Self = unsafe { std::mem::zeroed() };
        value.size = LEGACY_ADAPTER_PROPERTIES_SIZE;
        value.version = 0;
        value.device_id = luid.as_mut_ptr();
        value.device_id_size = 8;
        value
    }

    /// Only documented scalar outputs leave this module. The old reserved
    /// region is deliberately not exposed as adapter BDF.
    pub(crate) fn observation(&self, luid: [u8; 8]) -> LegacyDeviceObservation {
        LegacyDeviceObservation { size: self.size, version: self.version,
            vendor_id: self.pci_vendor_id, device_id: self.pci_device_id,
            device_id_size: self.device_id_size, luid }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LegacyPciAddress { pub domain: u32, pub bus: u32, pub device: u32, pub function: u32 }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LegacyDeviceObservation {
    pub size: u32, pub version: u8, pub vendor_id: u32, pub device_id: u32,
    pub device_id_size: u32, pub luid: [u8; 8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LegacyPciObservation {
    pub size: u32, pub version: u8, pub address_size: u32, pub address_version: u8,
    pub address: LegacyPciAddress,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LegacyQueryError {
    InvalidHandle,
    MissingExport(&'static str),
    CallFailed(&'static str, u32),
}

/// Handles are opaque, session-local tokens. Implementations must query both
/// properties through the same token and must not retry through another path.
pub(crate) trait LegacyIdentityProvider {
    fn handles(&mut self) -> Result<Vec<usize>, LegacyQueryError>;
    fn device_properties(&mut self, handle: usize) -> Result<LegacyDeviceObservation, LegacyQueryError>;
    fn pci_properties(&mut self, handle: usize) -> Result<LegacyPciObservation, LegacyQueryError>;
}

/// Agreement between the selected handle and the unique enumeration handle.
/// `ApplyIdentity.luid` is advisory and is not compared; LUID never selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LuidEvidence { CrossQueryEqual, Unavailable }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LegacyIdentityReason {
    InvalidHandle,
    MissingExport(&'static str),
    CallFailed(&'static str, u32),
    IncompatibleAdapterLayout,
    IncompatiblePciLayout,
    InvalidDeviceIdSize,
    VendorDeviceMismatch,
    BdfMismatch,
    InvalidPciAddress,
    EnumerationIncomplete,
    TargetNotEnumerated,
    DuplicateBdf,
    LuidConflict,
}

/// Identity-only result. It intentionally carries no power, range or capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LegacyIdentityOutcome {
    Matched { address: LegacyPciAddress, luid: LuidEvidence },
    Ambiguous(LegacyIdentityReason),
    Unavailable(LegacyIdentityReason),
}

fn validate_device(device: &LegacyDeviceObservation) -> Result<(), LegacyIdentityReason> {
    if device.size != LEGACY_ADAPTER_PROPERTIES_SIZE || device.version != 0 {
        return Err(LegacyIdentityReason::IncompatibleAdapterLayout);
    }
    if device.device_id_size > 8 { return Err(LegacyIdentityReason::InvalidDeviceIdSize); }
    Ok(())
}

fn validate_pci(pci: &LegacyPciObservation) -> Result<(), LegacyIdentityReason> {
    if pci.size != LEGACY_PCI_PROPERTIES_SIZE || pci.version != 0
        || pci.address_size != LEGACY_PCI_ADDRESS_SIZE || pci.address_version != 0 {
        return Err(LegacyIdentityReason::IncompatiblePciLayout);
    }
    let a = pci.address;
    if a.domain > 0xffff || a.bus > 255 || a.device > 31 || a.function > 7 {
        return Err(LegacyIdentityReason::InvalidPciAddress);
    }
    Ok(())
}

fn populated_luid(device: &LegacyDeviceObservation) -> Option<[u8; 8]> {
    // A sentinel is only a conservative unwritten-buffer check; LUID stays
    // corroboration and is never used to select or disambiguate a handle.
    (device.device_id_size == 8 && device.luid != LUID_SENTINEL && device.luid.iter().any(|b| *b != 0))
        .then_some(device.luid)
}

fn target_query_reason(error: LegacyQueryError) -> LegacyIdentityReason {
    match error {
        LegacyQueryError::InvalidHandle => LegacyIdentityReason::InvalidHandle,
        LegacyQueryError::MissingExport(name) => LegacyIdentityReason::MissingExport(name),
        LegacyQueryError::CallFailed(operation, status) => LegacyIdentityReason::CallFailed(operation, status),
    }
}

/// Explicitly invoked, read-only resolver. It never writes and never falls back
/// to model names, ordinals or the old reserved adapter bytes.
pub(crate) fn resolve_legacy_identity(
    selected: usize,
    expected: &ApplyIdentity,
    provider: &mut impl LegacyIdentityProvider,
) -> LegacyIdentityOutcome {
    let target_device = match provider.device_properties(selected) {
        Ok(value) => value,
        Err(error) => return LegacyIdentityOutcome::Unavailable(target_query_reason(error)),
    };
    let target_pci = match provider.pci_properties(selected) {
        Ok(value) => value,
        Err(error) => return LegacyIdentityOutcome::Unavailable(target_query_reason(error)),
    };
    if let Err(reason) = validate_device(&target_device) { return LegacyIdentityOutcome::Unavailable(reason); }
    if let Err(reason) = validate_pci(&target_pci) { return LegacyIdentityOutcome::Unavailable(reason); }
    if expected.vendor != INTEL_VENDOR || expected.device != A380_DEVICE
        || target_device.vendor_id != expected.vendor || target_device.device_id != expected.device {
        return LegacyIdentityOutcome::Unavailable(LegacyIdentityReason::VendorDeviceMismatch);
    }
    let target_address = target_pci.address;
    if target_address.bus != expected.bus || target_address.device != expected.slot
        || target_address.function != expected.function {
        return LegacyIdentityOutcome::Unavailable(LegacyIdentityReason::BdfMismatch);
    }
    let target_luid = populated_luid(&target_device);

    let handles = match provider.handles() {
        Ok(handles) if handles.len() <= MAX_LEGACY_HANDLES => handles,
        _ => return LegacyIdentityOutcome::Unavailable(LegacyIdentityReason::EnumerationIncomplete),
    };
    let mut matches = Vec::new();
    for handle in handles {
        let device = match provider.device_properties(handle) {
            Ok(value) => value,
            Err(_) => return LegacyIdentityOutcome::Unavailable(LegacyIdentityReason::EnumerationIncomplete),
        };
        let pci = match provider.pci_properties(handle) {
            Ok(value) => value,
            Err(_) => return LegacyIdentityOutcome::Unavailable(LegacyIdentityReason::EnumerationIncomplete),
        };
        if validate_device(&device).is_err() || validate_pci(&pci).is_err() {
            return LegacyIdentityOutcome::Unavailable(LegacyIdentityReason::EnumerationIncomplete);
        }
        if pci.address == target_address { matches.push((handle, populated_luid(&device))); }
    }
    if matches.len() > 1 { return LegacyIdentityOutcome::Ambiguous(LegacyIdentityReason::DuplicateBdf); }
    let Some((matched_handle, matched_luid)) = matches.first().copied() else {
        return LegacyIdentityOutcome::Unavailable(LegacyIdentityReason::TargetNotEnumerated);
    };
    if matched_handle != selected {
        return LegacyIdentityOutcome::Unavailable(LegacyIdentityReason::TargetNotEnumerated);
    }
    match (target_luid, matched_luid) {
        (Some(a), Some(b)) if a != b => LegacyIdentityOutcome::Unavailable(LegacyIdentityReason::LuidConflict),
        (Some(_), Some(_)) => LegacyIdentityOutcome::Matched { address: target_address, luid: LuidEvidence::CrossQueryEqual },
        _ => LegacyIdentityOutcome::Matched { address: target_address, luid: LuidEvidence::Unavailable },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const _: () = assert!(std::mem::size_of::<LegacyAdapterPropertiesV0>() == 320);
    const _: () = assert!(std::mem::align_of::<LegacyAdapterPropertiesV0>() == 8);
    const _: () = assert!(std::mem::size_of::<crate::backend::igcl_raw::ctl_pci_properties_t>() == 64);
    const _: () = assert!(std::mem::align_of::<crate::backend::igcl_raw::ctl_pci_properties_t>() == 8);
    use crate::backend::gpu_apply_identity::ApplyIdentity;
    use std::collections::{BTreeMap, VecDeque};

    const INTEL: u32 = 0x8086;
    const A380: u32 = 0x56a5;

    fn expected() -> ApplyIdentity {
        ApplyIdentity { device_key: "pci:0x00008086:0x000056a5@3:0.0".into(), vendor: INTEL,
            device: A380, bus: 3, slot: 0, function: 0, luid: Some("inventory-luid".into()) }
    }

    #[derive(Clone)]
    struct FakeAdapter {
        vendor_id: u32, device_id: u32, luid: [u8; 8], device_id_size: u32,
        adapter_size: u32, adapter_version: u8,
        address: LegacyPciAddress,
        pci_size: u32, pci_version: u8, address_size: u32, address_version: u8,
    }
    impl FakeAdapter {
        fn a380(domain: u32) -> Self {
            Self { vendor_id: INTEL, device_id: A380, luid: [1, 2, 3, 4, 5, 6, 7, 8],
                device_id_size: 8, adapter_size: 320, adapter_version: 0,
                address: LegacyPciAddress { domain, bus: 3, device: 0, function: 0 },
                pci_size: 64, pci_version: 0, address_size: 24, address_version: 0 }
        }
        fn device(&self) -> LegacyDeviceObservation {
            LegacyDeviceObservation { size: self.adapter_size, version: self.adapter_version,
                vendor_id: self.vendor_id, device_id: self.device_id,
                device_id_size: self.device_id_size, luid: self.luid }
        }
        fn pci(&self) -> LegacyPciObservation {
            LegacyPciObservation { size: self.pci_size, version: self.pci_version,
                address_size: self.address_size, address_version: self.address_version,
                address: self.address }
        }
    }

    struct Fake {
        handles: Result<Vec<usize>, LegacyQueryError>,
        adapters: BTreeMap<usize, FakeAdapter>,
        device_errors: BTreeMap<usize, LegacyQueryError>,
        pci_errors: BTreeMap<usize, LegacyQueryError>,
        device_sequence: BTreeMap<usize, VecDeque<LegacyDeviceObservation>>,
    }
    impl Fake {
        fn positive(domain: u32) -> Self {
            Self { handles: Ok(vec![0]), adapters: BTreeMap::from([(0, FakeAdapter::a380(domain))]),
                device_errors: BTreeMap::new(), pci_errors: BTreeMap::new(),
                device_sequence: BTreeMap::new() }
        }
    }
    impl LegacyIdentityProvider for Fake {
        fn handles(&mut self) -> Result<Vec<usize>, LegacyQueryError> { self.handles.clone() }
        fn device_properties(&mut self, handle: usize) -> Result<LegacyDeviceObservation, LegacyQueryError> {
            if let Some(error) = self.device_errors.get(&handle) { return Err(*error); }
            if let Some(next) = self.device_sequence.get_mut(&handle).and_then(VecDeque::pop_front) { return Ok(next); }
            self.adapters.get(&handle).map(FakeAdapter::device).ok_or(LegacyQueryError::InvalidHandle)
        }
        fn pci_properties(&mut self, handle: usize) -> Result<LegacyPciObservation, LegacyQueryError> {
            if let Some(error) = self.pci_errors.get(&handle) { return Err(*error); }
            self.adapters.get(&handle).map(FakeAdapter::pci).ok_or(LegacyQueryError::InvalidHandle)
        }
    }

    fn run(fake: &mut Fake) -> LegacyIdentityOutcome {
        // The provider trait exposes no power operation, so the resolver
        // cannot issue a power getter or setter.
        let outcome = resolve_legacy_identity(0, &expected(), fake);
        let debug = format!("{outcome:?}").to_ascii_lowercase();
        for forbidden in ["powerlimit", "power_limit", "range", "max"] {
            assert!(!debug.contains(forbidden), "identity report leaked {forbidden}: {outcome:?}");
        }
        outcome
    }

    #[test]
    fn nonzero_domain_unique_match_keeps_observed_domain_and_ignores_other_intel_adapters() {
        let mut fake = Fake::positive(1);
        fake.handles = Ok(vec![0, 1]);
        let mut other = FakeAdapter::a380(1);
        other.address.bus = 4; other.device_id = 0xe20b; other.luid = [9; 8];
        fake.adapters.insert(1, other);
        assert_eq!(run(&mut fake), LegacyIdentityOutcome::Matched {
            address: LegacyPciAddress { domain: 1, bus: 3, device: 0, function: 0 },
            luid: LuidEvidence::CrossQueryEqual,
        });
    }

    #[test]
    fn luid_is_corroboration_only_and_unavailable_without_proof_of_population() {
        let mut sentinel = Fake::positive(1);
        sentinel.adapters.get_mut(&0).unwrap().luid = [0xa5; 8];
        assert_eq!(run(&mut sentinel), LegacyIdentityOutcome::Matched {
            address: LegacyPciAddress { domain: 1, bus: 3, device: 0, function: 0 },
            luid: LuidEvidence::Unavailable,
        });

        let mut short = Fake::positive(1);
        short.adapters.get_mut(&0).unwrap().device_id_size = 4;
        assert!(matches!(run(&mut short), LegacyIdentityOutcome::Matched { luid: LuidEvidence::Unavailable, .. }));

        let mut zero = Fake::positive(1);
        zero.adapters.get_mut(&0).unwrap().luid = [0; 8];
        assert!(matches!(run(&mut zero), LegacyIdentityOutcome::Matched { luid: LuidEvidence::Unavailable, .. }));

        let mut oversized = Fake::positive(1);
        oversized.adapters.get_mut(&0).unwrap().device_id_size = 9;
        assert_eq!(run(&mut oversized), LegacyIdentityOutcome::Unavailable(LegacyIdentityReason::InvalidDeviceIdSize));
    }

    #[test]
    fn luid_conflict_is_unavailable_but_never_used_to_select_a_handle() {
        let mut fake = Fake::positive(1);
        let first = fake.adapters[&0].device();
        let mut second = first;
        second.luid = [8, 7, 6, 5, 4, 3, 2, 1];
        fake.device_sequence.insert(0, VecDeque::from(vec![first, second]));
        assert_eq!(run(&mut fake), LegacyIdentityOutcome::Unavailable(LegacyIdentityReason::LuidConflict));
    }

    #[test]
    fn duplicate_full_bdf_is_ambiguous_even_with_different_luids() {
        let mut fake = Fake::positive(1);
        fake.handles = Ok(vec![0, 1]);
        let mut duplicate = fake.adapters[&0].clone();
        duplicate.luid = [9; 8];
        fake.adapters.insert(1, duplicate);
        assert_eq!(run(&mut fake), LegacyIdentityOutcome::Ambiguous(LegacyIdentityReason::DuplicateBdf));
    }

    #[test]
    fn target_vendor_device_and_bdf_mismatches_fail_closed() {
        let mut wrong_bdf = Fake::positive(1);
        wrong_bdf.adapters.get_mut(&0).unwrap().address.bus = 4;
        assert_eq!(run(&mut wrong_bdf), LegacyIdentityOutcome::Unavailable(LegacyIdentityReason::BdfMismatch));

        let mut wrong_vendor = Fake::positive(1);
        wrong_vendor.adapters.get_mut(&0).unwrap().vendor_id = 0x1002;
        assert_eq!(run(&mut wrong_vendor), LegacyIdentityOutcome::Unavailable(LegacyIdentityReason::VendorDeviceMismatch));

        let mut wrong_device = Fake::positive(1);
        wrong_device.adapters.get_mut(&0).unwrap().device_id = 0x56a0;
        assert_eq!(run(&mut wrong_device), LegacyIdentityOutcome::Unavailable(LegacyIdentityReason::VendorDeviceMismatch));
    }

    #[test]
    fn missing_exports_call_failures_and_stale_target_handles_are_unavailable_without_retry() {
        let mut missing = Fake::positive(1);
        missing.device_errors.insert(0, LegacyQueryError::MissingExport("ctlGetDeviceProperties"));
        assert_eq!(run(&mut missing), LegacyIdentityOutcome::Unavailable(
            LegacyIdentityReason::MissingExport("ctlGetDeviceProperties")));

        let mut failed = Fake::positive(1);
        failed.pci_errors.insert(0, LegacyQueryError::CallFailed("ctlPciGetProperties", 0x4000_0006));
        assert_eq!(run(&mut failed), LegacyIdentityOutcome::Unavailable(
            LegacyIdentityReason::CallFailed("ctlPciGetProperties", 0x4000_0006)));

        let mut stale = Fake::positive(1);
        stale.pci_errors.insert(0, LegacyQueryError::InvalidHandle);
        assert_eq!(run(&mut stale), LegacyIdentityOutcome::Unavailable(LegacyIdentityReason::InvalidHandle));
    }

    #[test]
    fn incompatible_sizes_versions_and_addresses_fail_closed() {
        let cases: [(fn(&mut FakeAdapter), LegacyIdentityReason); 6] = [
            (|a| a.adapter_size = 319, LegacyIdentityReason::IncompatibleAdapterLayout),
            (|a| a.adapter_version = 1, LegacyIdentityReason::IncompatibleAdapterLayout),
            (|a| a.pci_size = 63, LegacyIdentityReason::IncompatiblePciLayout),
            (|a| a.address_size = 20, LegacyIdentityReason::IncompatiblePciLayout),
            (|a| a.address.domain = 0x10000, LegacyIdentityReason::InvalidPciAddress),
            (|a| a.address.domain = u32::MAX, LegacyIdentityReason::InvalidPciAddress),
        ];
        for (change, reason) in cases {
            let mut fake = Fake::positive(1);
            change(fake.adapters.get_mut(&0).unwrap());
            assert_eq!(run(&mut fake), LegacyIdentityOutcome::Unavailable(reason));
        }
    }

    #[test]
    fn enumeration_must_be_complete_and_contain_the_selected_handle() {
        let mut failed = Fake::positive(1);
        failed.handles = Ok(vec![0, 1]);
        failed.adapters.insert(1, FakeAdapter::a380(1));
        failed.pci_errors.insert(1, LegacyQueryError::CallFailed("ctlPciGetProperties", 6));
        assert_eq!(run(&mut failed), LegacyIdentityOutcome::Unavailable(LegacyIdentityReason::EnumerationIncomplete));

        let mut handles_failed = Fake::positive(1);
        handles_failed.handles = Err(LegacyQueryError::CallFailed("ctlEnumerateDevices", 6));
        assert_eq!(run(&mut handles_failed), LegacyIdentityOutcome::Unavailable(LegacyIdentityReason::EnumerationIncomplete));

        let mut absent = Fake::positive(1);
        absent.handles = Ok(vec![1]);
        absent.adapters.insert(1, FakeAdapter::a380(1));
        assert_eq!(run(&mut absent), LegacyIdentityOutcome::Unavailable(LegacyIdentityReason::TargetNotEnumerated));
    }

    #[test]
    fn old_abi_layouts_are_exactly_320_and_64_bytes() {
        assert_eq!(std::mem::size_of::<LegacyAdapterPropertiesV0>(), 320);
        assert_eq!(std::mem::align_of::<LegacyAdapterPropertiesV0>(), 8);
        assert_eq!(std::mem::offset_of!(LegacyAdapterPropertiesV0, device_id), 8);
        assert_eq!(std::mem::offset_of!(LegacyAdapterPropertiesV0, device_id_size), 16);
        assert_eq!(std::mem::offset_of!(LegacyAdapterPropertiesV0, pci_vendor_id), 64);
        assert_eq!(std::mem::offset_of!(LegacyAdapterPropertiesV0, pci_device_id), 68);
        assert_eq!(std::mem::offset_of!(LegacyAdapterPropertiesV0, reserved), 192);
        let mut luid = LegacyLuidBuffer::sentinel();
        assert_eq!(std::mem::align_of::<LegacyLuidBuffer>(), 8);
        assert_eq!(luid.bytes(), LUID_SENTINEL);
        let properties = LegacyAdapterPropertiesV0::v0(&mut luid);
        assert_eq!((properties.size, properties.version, properties.device_id_size), (320, 0, 8));
        assert_eq!(properties.device_id as usize % 8, 0, "the OS LUID buffer must be 8-byte aligned");
        assert_eq!(properties.reserved.len(), 124, "CTL_MAX_RESERVED_SIZE");
        unsafe { std::ptr::copy_nonoverlapping([1u8, 2, 3, 4, 5, 6, 7, 8].as_ptr(), luid.as_mut_ptr().cast::<u8>(), 8); }
        assert_eq!(luid.bytes(), [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(std::mem::size_of::<crate::backend::igcl_raw::ctl_pci_properties_t>(), 64);
        assert_eq!(std::mem::align_of::<crate::backend::igcl_raw::ctl_pci_properties_t>(), 8);
    }

    #[test]
    fn diagnostic_leaves_capability_and_range_outputs_unchanged() {
        use crate::backend::apply_gates::{extended_ranges_for, oc_mode_refusal, LimitsKey, OC_MODE_ADVANCED, OC_MODE_STOCK};
        use serde_json::json;
        let cases = [
            ("0x000056a5", OC_MODE_STOCK, 66),
            ("0x000056a5", OC_MODE_ADVANCED, 76),
            ("0x0000e20b", OC_MODE_STOCK, 200),
        ];
        for (pci, mode, watts) in cases {
            let caps = json!({ "pciDeviceId": pci, "ranges": {
                "powerLimitW": { "units": "W", "min": 1, "max": 43, "step": 1 },
                "tempLimitC": { "units": "C", "min": 50, "max": 90, "step": 1 }
            }});
            let key = LimitsKey { pci_device_id: Some(pci), aib_vendor: None };
            let before_ranges = extended_ranges_for(&caps);
            let before_refusal = oc_mode_refusal(mode, &json!({ "powerLimitW": watts }), Some(&caps["ranges"]), Some(key));
            let mut fake = Fake::positive(1);
            assert!(matches!(run(&mut fake), LegacyIdentityOutcome::Matched { .. }));
            assert_eq!(extended_ranges_for(&caps), before_ranges);
            assert_eq!(oc_mode_refusal(mode, &json!({ "powerLimitW": watts }), Some(&caps["ranges"]), Some(key)), before_refusal);
        }
    }
}
