//! Read-only, opt-in ABI seam for a power domain the caller has already
//! identified. It performs no discovery or selection and maps no domain to an
//! IGCL power control.
//! Level Zero Sysman 1.21.26: power properties and power extension headers.
//! Legacy property bounds are domain observations, not descriptor bounds.
//! Phase 2 has fake-only providers; hardware support and control mapping are
//! unknown, and nothing invokes this seam automatically.

use std::ffi::c_void;
use std::ptr;

pub(super) type Handle = *mut c_void;
pub(super) type GetProperties = unsafe extern "C" fn(Handle, *mut PowerProperties) -> u32;
pub(super) type GetLimitsExt = unsafe extern "C" fn(Handle, *mut u32, *mut PowerLimitDescriptor) -> u32;
const MAX_DESCRIPTORS: u32 = 64;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PowerProperties {
    stype: u32,
    next: *mut c_void,
    pub on_subdevice: u8,
    pub subdevice_id: u32,
    pub can_control: u8,
    pub energy_threshold_supported: u8,
    pub default_limit: i32,
    pub min_limit: i32,
    pub max_limit: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PowerLimitDescriptor {
    stype: u32,
    next: *const c_void,
    pub level: u32,
    pub source: u32,
    pub limit_unit: u32,
    pub enabled_state_locked: u8,
    enabled: u8,
    pub interval_value_locked: u8,
    interval: i32,
    pub limit_value_locked: u8,
    limit: i32,
}

impl PowerLimitDescriptor {
    // These are in/out ABI fields initialized to zero. A returned zero may
    // either have been populated by the driver or left untouched; no value
    // may be reported as known in that case.
    pub(super) fn enabled_observed(&self) -> Option<bool> { (self.enabled == 1).then_some(true) }
    pub(super) fn interval_observed(&self) -> Option<i32> { (self.interval != 0).then_some(self.interval) }
    pub(super) fn limit_observed(&self) -> Option<i32> { (self.limit != 0).then_some(self.limit) }
}

/// zes_power_ext_properties_t, chained to zes_power_properties_t. A null
/// default descriptor requests no factory-default descriptor.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct PowerExtendedProperties {
    stype: u32,
    next: *mut c_void,
    domain: u32,
    default_limit: *mut PowerLimitDescriptor,
}

/// Query the domain label without selecting a domain or relating it to IGCL.
/// A driver that ignores the extension leaves the sentinel as unavailable.
/// Safety requirements are identical to `observe`.
pub(super) unsafe fn read_domain_properties(domain: Handle, getter: Option<GetProperties>)
    -> Result<(PowerProperties, Option<u32>), ObserveError> {
    if domain.is_null() { return Err(ObserveError::NullDomain); }
    let getter = getter.ok_or(ObserveError::MissingExport("zesPowerGetProperties"))?;
    let mut ext = PowerExtendedProperties { stype: 0x28, domain: u32::MAX, ..Default::default() };
    let mut props = PowerProperties { stype: 0xd, next: (&mut ext as *mut PowerExtendedProperties).cast(),
        on_subdevice: u8::MAX, subdevice_id: u32::MAX, can_control: u8::MAX,
        energy_threshold_supported: u8::MAX, default_limit: -1, min_limit: -1, max_limit: -1 };
    let status = unsafe { getter(domain, &mut props) };
    if status != 0 { return Err(ObserveError::Status("zesPowerGetProperties", status)); }
    props.next = ptr::null_mut(); // Do not return a pointer to the stack extension.
    Ok((props, (ext.domain != u32::MAX).then_some(ext.domain)))
}

#[derive(Debug)]
pub(super) struct Observation {
    pub properties: PowerProperties,
    pub descriptors: Vec<PowerLimitDescriptor>,
}

#[derive(Debug)]
pub(super) enum ObserveError {
    NullDomain,
    MissingExport(&'static str),
    Status(&'static str, u32),
    DescriptorCount(u32),
    UnstableEnumeration,
}

/// No loading, discovery, writes, or fallback to legacy getters occurs here.
/// Raw enum, boolean, limit and bound values are retained without interpretation.
///
/// # Safety
/// The caller must provide a live, independently identified power-domain handle
/// and correct functions from the same loaded Level Zero library. That library
/// and domain must remain valid for the duration of this call.
pub(super) unsafe fn observe(
    domain: Handle,
    properties: Option<GetProperties>,
    limits: Option<GetLimitsExt>,
) -> Result<Observation, ObserveError> {
    if domain.is_null() { return Err(ObserveError::NullDomain); }
    let properties = properties.ok_or(ObserveError::MissingExport("zesPowerGetProperties"))?;
    let limits = limits.ok_or(ObserveError::MissingExport("zesPowerGetLimitsExt"))?;
    let mut props = PowerProperties {
        stype: 0xd, on_subdevice: u8::MAX, subdevice_id: u32::MAX, can_control: u8::MAX,
        energy_threshold_supported: u8::MAX, default_limit: -1, min_limit: -1, max_limit: -1,
        ..Default::default()
    };
    let status = unsafe { properties(domain, &mut props) };
    if status != 0 { return Err(ObserveError::Status("zesPowerGetProperties", status)); }
    // A filled count equal to capacity does not establish completeness: a
    // growing collection can be silently truncated. Require two identical
    // bounded reads with equal count-only queries around and between them.
    let get_count = || -> Result<u32, ObserveError> {
        let mut count = 0;
        let status = unsafe { limits(domain, &mut count, ptr::null_mut()) };
        if status != 0 { return Err(ObserveError::Status("zesPowerGetLimitsExt count", status)); }
        if count > MAX_DESCRIPTORS { return Err(ObserveError::DescriptorCount(count)); }
        Ok(count)
    };
    let get_descriptors = |capacity: u32| -> Result<Vec<PowerLimitDescriptor>, ObserveError> {
        let mut descriptors = vec![PowerLimitDescriptor { stype: 0x27, source: u32::MAX,
            limit_unit: u32::MAX, enabled_state_locked: u8::MAX,
            interval_value_locked: u8::MAX, limit_value_locked: u8::MAX,
            ..Default::default() }; capacity as usize];
        if capacity != 0 {
            let mut count = capacity;
            let status = unsafe { limits(domain, &mut count, descriptors.as_mut_ptr()) };
            if status != 0 { return Err(ObserveError::Status("zesPowerGetLimitsExt", status)); }
            if count > capacity { return Err(ObserveError::DescriptorCount(count)); }
            descriptors.truncate(count as usize);
        }
        Ok(descriptors)
    };
    for _ in 0..3 {
        let count = get_count()?;
        let first = get_descriptors(count)?;
        if first.len() != count as usize || get_count()? != count { continue; }
        let second = get_descriptors(count)?;
        if second.len() != count as usize || get_count()? != count || first != second { continue; }
        return Ok(Observation { properties: props, descriptors: second });
    }
    Err(ObserveError::UnstableEnumeration)
}

/// A full PCI address. No component, including the domain, is inferred.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PciAddress { pub domain: u32, pub bus: u32, pub device: u32, pub function: u32 }

#[repr(C)]
#[derive(Default)]
struct CtlPciAddress { size: u32, version: u8, domain: u32, bus: u32, device: u32, function: u32 }
#[repr(C)]
#[derive(Default)]
struct CtlPciSpeed { size: u32, version: u8, generation: i32, width: i32, max_bandwidth: i64 }
#[repr(C)]
#[derive(Default)]
pub(super) struct CtlPciProperties { size: u32, version: u8, address: CtlPciAddress, speed: CtlPciSpeed,
    resizable_bar_supported: u8, resizable_bar_enabled: u8 }
pub(super) type CtlPciGetProperties = unsafe extern "C" fn(Handle, *mut CtlPciProperties) -> u32;

/// A fresh read only, callable by a session-bound provider after the stored
/// mode/adapter gates. The sentinel prevents a success with omitted output
/// from being interpreted as domain zero. No DLL is loaded by this helper.
///
/// # Safety
/// `adapter` and `getter` must be valid and belong to the same live IGCL session.
pub(super) unsafe fn read_igcl_pci(adapter: Handle, getter: Option<CtlPciGetProperties>) -> Result<PciAddress, DiagnosticError> {
    if adapter.is_null() { return Err(DiagnosticError::Identity); }
    let getter = getter.ok_or(DiagnosticError::Unavailable)?;
    let mut p = CtlPciProperties { size: std::mem::size_of::<CtlPciProperties>() as u32,
        address: CtlPciAddress { size: std::mem::size_of::<CtlPciAddress>() as u32,
            domain: u32::MAX, bus: u32::MAX, device: u32::MAX, function: u32::MAX, ..Default::default() },
        speed: CtlPciSpeed { size: std::mem::size_of::<CtlPciSpeed>() as u32, ..Default::default() },
        ..Default::default() };
    let status = unsafe { getter(adapter, &mut p) };
    if status != 0 { return Err(DiagnosticError::ReadFailure(status)); }
    let a = p.address;
    if a.domain > 0xffff || a.bus > 255 || a.device > 31 || a.function > 7 {
        return Err(DiagnosticError::Identity);
    }
    Ok(PciAddress { domain: a.domain, bus: a.bus, device: a.device, function: a.function })
}

#[derive(Clone, Debug)]
pub(super) struct DiagnosticTarget { pub key: String, pub luid: String, pub vendor: u32, pub device: u32, pub address: PciAddress }

#[derive(Clone, Debug)]
pub(super) struct AdapterIdentity { pub key: String, pub luid: Option<String>, pub vendor: u32, pub device: u32, pub bus: u32, pub slot: u32, pub function: u32 }

/// Results are raw observations, not a mapping to the IGCL control.
#[derive(Clone, Debug)]
pub(super) struct DomainReport {
    pub domain_type: Option<u32>,
    pub on_subdevice: Option<u8>,
    pub subdevice_id: Option<u32>,
    pub properties: Result<PowerProperties, DiagnosticError>,
    pub descriptors: Result<Vec<PowerLimitDescriptor>, DiagnosticError>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DiagnosticError { Ineligible, Identity, Unavailable, MissingExport(&'static str), Unsupported, ReadFailure(u32), Excessive }

#[derive(Debug)]
pub(super) struct DiagnosticReport { pub address: PciAddress, pub domains: Vec<DomainReport>, pub mapping: MappingEvidence }

#[derive(Debug, PartialEq, Eq)]
pub(super) enum MappingEvidence { InsufficientUnmapped }

#[derive(Debug)]
pub(super) struct DomainAssessment {
    pub unknown_domain: bool,
    pub unknown_subdevice: bool,
    pub ambiguous_descriptors: bool,
    pub unknown_descriptor_fields: bool,
    pub apparent_unmapped_discrepancy: bool,
    pub sufficient_for_mapping: bool,
}

/// An apparent difference is only an observation across unmapped APIs. It is
/// not a conflict, a descriptor bound, a support decision, or an IGCL ceiling.
pub(super) fn assess_domain(domain: &DomainReport, igcl_max_mw: Option<u32>) -> DomainAssessment {
    let subdevice_known = match domain.on_subdevice {
        Some(0) => true,
        Some(1) => domain.subdevice_id.is_some_and(|id| id != u32::MAX),
        _ => false,
    };
    let mut assessment = DomainAssessment { unknown_domain: !matches!(domain.domain_type, Some(1..=5)),
        unknown_subdevice: !subdevice_known,
        ambiguous_descriptors: false, unknown_descriptor_fields: false,
        apparent_unmapped_discrepancy: false, sufficient_for_mapping: false };
    let Ok(items) = &domain.descriptors else { assessment.unknown_descriptor_fields = true; return assessment; };
    if items.is_empty() { assessment.unknown_descriptor_fields = true; }
    for (i, d) in items.iter().enumerate() {
        if !(1..=4).contains(&d.level) || d.source > 2 || !(1..=2).contains(&d.limit_unit)
            || d.enabled_state_locked > 1 || d.enabled_observed().is_none() || d.interval_observed().is_none()
            || d.limit_observed().is_none() || d.interval_value_locked > 1 || d.limit_value_locked > 1 {
            assessment.unknown_descriptor_fields = true;
        }
        if items[..i].iter().any(|other| other.level == d.level &&
            (other.source == d.source || other.source == 0 || d.source == 0)) {
            assessment.ambiguous_descriptors = true;
        }
        if d.limit_unit == 2 && d.limit_observed().is_some_and(|limit|
            limit > 0 && igcl_max_mw.is_some_and(|max| limit as u32 > max)) {
            assessment.apparent_unmapped_discrepancy = true;
        }
    }
    assessment
}

/// An implementation must own one current session. Indices below are opaque
/// session-local tokens, not persistent device identity. `fresh_pci` must call
/// ctlPciGetProperties on the resolved current adapter, returning all four
/// fields; failures or stale handles must not be substituted. `sysman_devices`
/// must fail if any device address cannot be read, so uniqueness is provable.
/// `domains` must enumerate all domains for that same Sysman session/device,
/// retaining unavailable fields and raw values. Providers must bound counts
/// before allocation, fail on incomplete enumeration, and retain every error.
/// No setters are in this seam.
/// There is deliberately no production provider implementation in this phase.
pub(super) trait DiagnosticProvider {
    fn adapters(&mut self) -> Result<Vec<AdapterIdentity>, DiagnosticError>;
    fn fresh_pci(&mut self, adapter: usize) -> Result<PciAddress, DiagnosticError>;
    fn sysman_devices(&mut self) -> Result<Vec<PciAddress>, DiagnosticError>;
    fn domains(&mut self, device: usize) -> Result<Vec<DomainReport>, DiagnosticError>;
}

/// Explicit opt-in only. Reads the actual native settings store, not a profile
/// override or a renderer-provided effective mode. The settings resolution
/// mirrors oc-mode-get: valid per-device value, then valid saved scalar.
pub(super) fn diagnose(
    store: &super::native_store::NativeStore,
    target: &DiagnosticTarget,
    provider: &mut impl DiagnosticProvider,
) -> Result<DiagnosticReport, DiagnosticError> {
    if target.vendor != 0x8086 || target.device != 0x56a5 { return Err(DiagnosticError::Ineligible); }
    let settings = store.settings_store().load_persisted_read_only().map_err(|_| DiagnosticError::Unavailable)?;
    let advanced = settings.as_ref().is_some_and(|settings| stored_is_advanced(
        settings["ocModes"].get(target.key.as_str()).and_then(|v| v.as_str()), settings["ocMode"].as_str()));
    diagnose_with_stored(target, advanced, provider)
}

fn stored_is_advanced(per_device: Option<&str>, scalar: Option<&str>) -> bool {
    fn valid(mode: Option<&str>) -> Option<&str> { mode.filter(|value| matches!(*value, "stock" | "advanced")) }
    valid(per_device).or_else(|| valid(scalar)).unwrap_or("stock") == "advanced"
}

fn diagnose_with_stored(
    target: &DiagnosticTarget, stored_advanced: bool, provider: &mut impl DiagnosticProvider,
) -> Result<DiagnosticReport, DiagnosticError> {
    if !stored_advanced || target.vendor != 0x8086 || target.device != 0x56a5 { return Err(DiagnosticError::Ineligible); }
    let a = target.address;
    if a.domain > 0xffff || a.bus > 255 || a.device > 31 || a.function > 7 || (a.bus, a.device, a.function) == (0, 0, 0) {
        return Err(DiagnosticError::Identity);
    }
    let expected_key = format!("pci:0x{:08x}:0x{:08x}@{}:{}.{}", target.vendor, target.device, a.bus, a.device, a.function);
    if target.key != expected_key || target.luid.is_empty() { return Err(DiagnosticError::Identity); }
    let adapters = provider.adapters()?;
    if adapters.len() > 256 { return Err(DiagnosticError::Excessive); }
    let mut matched = adapters.iter().enumerate().filter(|(_, row)|
        (row.bus, row.slot, row.function) == (a.bus, a.device, a.function));
    let (index, row) = matched.next().ok_or(DiagnosticError::Identity)?;
    if matched.next().is_some() || row.key != target.key || row.luid.as_deref() != Some(target.luid.as_str())
        || (row.vendor, row.device, row.bus, row.slot, row.function)
        != (target.vendor, target.device, a.bus, a.device, a.function) { return Err(DiagnosticError::Identity); }
    if provider.fresh_pci(index)? != a { return Err(DiagnosticError::Identity); }
    let devices = provider.sysman_devices()?;
    if devices.len() > 256 { return Err(DiagnosticError::Excessive); }
    if devices.iter().any(|a| a.domain > 0xffff || a.bus > 255 || a.device > 31 || a.function > 7) {
        return Err(DiagnosticError::Identity);
    }
    let mut matched = devices.iter().enumerate().filter(|(_, address)| **address == a);
    let (index, _) = matched.next().ok_or(DiagnosticError::Identity)?;
    if matched.next().is_some() { return Err(DiagnosticError::Identity); }
    let domains = provider.domains(index)?;
    if domains.len() > 64 || domains.iter().any(|d| d.descriptors.as_ref().is_ok_and(|v| v.len() > MAX_DESCRIPTORS as usize)) {
        return Err(DiagnosticError::Excessive);
    }
    Ok(DiagnosticReport { address: a, domains, mapping: MappingEvidence::InsufficientUnmapped })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, offset_of, size_of};

    fn target() -> DiagnosticTarget {
        DiagnosticTarget { key: "pci:0x00008086:0x000056a5@3:0.0".into(), luid: "fixture-luid".into(), vendor: 0x8086,
            device: 0x56a5, address: PciAddress { domain: 7, bus: 3, device: 0, function: 0 } }
    }
    struct FakeProvider { calls: usize, setter_calls: usize, identity: Vec<AdapterIdentity>, pci: Result<PciAddress, DiagnosticError>,
        devices: Result<Vec<PciAddress>, DiagnosticError>, domains: Result<Vec<DomainReport>, DiagnosticError> }
    impl DiagnosticProvider for FakeProvider {
        fn adapters(&mut self) -> Result<Vec<AdapterIdentity>, DiagnosticError> { self.calls += 1; Ok(self.identity.clone()) }
        fn fresh_pci(&mut self, _: usize) -> Result<PciAddress, DiagnosticError> { self.calls += 1; self.pci.clone() }
        fn sysman_devices(&mut self) -> Result<Vec<PciAddress>, DiagnosticError> { self.calls += 1; self.devices.clone() }
        fn domains(&mut self, _: usize) -> Result<Vec<DomainReport>, DiagnosticError> { self.calls += 1; self.domains.clone() }
    }
    fn fake() -> FakeProvider {
        let t = target(); FakeProvider { calls: 0, setter_calls: 0, identity: vec![AdapterIdentity { key: t.key.clone(), luid: Some(t.luid.clone()), vendor: t.vendor,
            device: t.device, bus: t.address.bus, slot: t.address.device, function: t.address.function }],
            pci: Ok(t.address), devices: Ok(vec![t.address]), domains: Ok(vec![]) }
    }
    #[test]
    fn stored_gate_and_non_a380_never_call_the_provider() {
        let mut p = fake();
        // A hypothetical profile override is deliberately not an input here.
        assert!(!stored_is_advanced(Some("stock"), Some("advanced")));
        assert!(stored_is_advanced(None, Some("advanced")));
        assert!(!stored_is_advanced(None, Some("stock")));
        assert!(matches!(diagnose_with_stored(&target(), stored_is_advanced(Some("stock"), Some("advanced")), &mut p), Err(DiagnosticError::Ineligible)));
        let mut other = target(); other.device = 0x56a0;
        assert!(matches!(diagnose_with_stored(&other, true, &mut p), Err(DiagnosticError::Ineligible)));
        assert_eq!(p.calls, 0);
        assert_eq!(p.setter_calls, 0);
    }
    #[test]
    fn real_store_gate_requires_explicit_persisted_mode_without_writes() {
        use super::super::native_store::NativeStore;
        use serde_json::json;
        let root = std::env::temp_dir().join(format!("arc-a380-store-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&root).unwrap();
        let store = NativeStore::new(root.clone(), "advanced").unwrap();
        let target = target();
        let mut p = fake();
        assert!(matches!(diagnose(&store, &target, &mut p), Err(DiagnosticError::Ineligible)));
        assert!(!root.join("settings.json").exists());
        for value in [json!({"schemaVersion":3}), json!({"schemaVersion":3,"ocMode":"bad"}),
            json!({"schemaVersion":3,"ocModes":{(target.key.clone()):"bad"}}),
            json!({"schemaVersion":0,"ocMode":"advanced"}),
            json!({"schemaVersion":3,"ocMode":"advanced","ocModes":{(target.key.clone()):"stock"}})] {
            let bytes = serde_json::to_vec(&value).unwrap();
            std::fs::write(root.join("settings.json"), &bytes).unwrap();
            assert!(matches!(diagnose(&store, &target, &mut p), Err(DiagnosticError::Ineligible)));
            assert_eq!(std::fs::read(root.join("settings.json")).unwrap(), bytes);
        }
        assert_eq!(p.calls, 0);
        for value in [json!({"schemaVersion":3,"ocMode":"advanced"}),
            json!({"schemaVersion":1,"ocMode":"advanced"}),
            json!({"schemaVersion":3,"ocMode":"advanced","ocModes":{(target.key.clone()):"bad"}}),
            json!({"schemaVersion":3,"ocMode":"stock","ocModes":{(target.key.clone()):"advanced"}})] {
            let bytes = serde_json::to_vec(&value).unwrap();
            std::fs::write(root.join("settings.json"), &bytes).unwrap();
            assert!(diagnose(&store, &target, &mut p).is_ok());
            assert_eq!(std::fs::read(root.join("settings.json")).unwrap(), bytes);
        }
        drop(store);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn full_pci_identity_is_revalidated_and_ambiguous_or_stale_matches_fail() {
        let mut p = fake(); p.pci = Ok(PciAddress { domain: 0, ..target().address });
        assert!(matches!(diagnose_with_stored(&target(), true, &mut p), Err(DiagnosticError::Identity)));
        let mut p = fake(); p.devices = Ok(vec![target().address, target().address]);
        assert!(matches!(diagnose_with_stored(&target(), true, &mut p), Err(DiagnosticError::Identity)));
        let mut p = fake(); p.identity.push(p.identity[0].clone());
        assert!(matches!(diagnose_with_stored(&target(), true, &mut p), Err(DiagnosticError::Identity)));
        let mut p = fake(); p.identity[0].luid = Some("stale-luid".into());
        assert!(matches!(diagnose_with_stored(&target(), true, &mut p), Err(DiagnosticError::Identity)));
        let mut p = fake(); p.devices = Ok(vec![PciAddress { bus: 4, ..target().address }]);
        assert!(matches!(diagnose_with_stored(&target(), true, &mut p), Err(DiagnosticError::Identity)));
        let mut p = fake(); p.devices = Ok(vec![]);
        assert!(matches!(diagnose_with_stored(&target(), true, &mut p), Err(DiagnosticError::Identity)));
        let mut p = fake(); p.pci = Err(DiagnosticError::Unavailable);
        assert!(matches!(diagnose_with_stored(&target(), true, &mut p), Err(DiagnosticError::Unavailable)));
        let mut p = fake(); let mut invalid = target(); invalid.address.domain = 0x10000;
        assert!(matches!(diagnose_with_stored(&invalid, true, &mut p), Err(DiagnosticError::Identity)));
        assert_eq!(p.calls, 0);
        let mut p = fake(); p.devices = Ok(vec![target().address, invalid.address]);
        assert!(matches!(diagnose_with_stored(&target(), true, &mut p), Err(DiagnosticError::Identity)));
        let mut p = fake(); assert_eq!(diagnose_with_stored(&target(), true, &mut p).unwrap().address.domain, 7);
        assert_eq!(p.setter_calls, 0);
    }
    #[test]
    fn domain_observations_preserve_raw_unknowns_and_do_not_map_controls() {
        let mut p = fake();
        let mut descriptor = PowerLimitDescriptor::default();
        descriptor.level = 1; descriptor.source = 0; descriptor.limit_unit = 2;
        descriptor.limit = 75_000; descriptor.enabled = 0; descriptor.limit_value_locked = 1;
        let mut other = descriptor; other.limit_unit = 1; other.limit = 1200;
        p.domains = Ok(vec![DomainReport { domain_type: None, on_subdevice: Some(1), subdevice_id: Some(2),
            properties: Err(DiagnosticError::Unsupported), descriptors: Ok(vec![descriptor, descriptor, other]) },
            DomainReport { domain_type: Some(999), on_subdevice: None, subdevice_id: None,
                properties: Err(DiagnosticError::MissingExport("zesPowerGetProperties")), descriptors: Err(DiagnosticError::ReadFailure(42)) }]);
        let report = diagnose_with_stored(&target(), true, &mut p).unwrap();
        assert_eq!(report.mapping, MappingEvidence::InsufficientUnmapped);
        assert_eq!(report.domains.len(), 2);
        let d = report.domains[0].descriptors.as_ref().unwrap();
        assert_eq!((d[0].limit, d[0].limit_unit, d[0].enabled, d[0].limit_value_locked), (75000, 2, 0, 1));
        assert_eq!((d[2].limit, d[2].limit_unit), (1200, 1));
        assert!(matches!(report.domains[1].descriptors, Err(DiagnosticError::ReadFailure(42))));
        assert!(matches!(report.domains[1].properties, Err(DiagnosticError::MissingExport("zesPowerGetProperties"))));
        let assessment = assess_domain(&report.domains[0], Some(43_000));
        assert!(assessment.ambiguous_descriptors);
        assert!(assessment.unknown_domain);
        assert!(assessment.apparent_unmapped_discrepancy);
        assert!(!assessment.sufficient_for_mapping);
    }
    #[test]
    fn unknown_descriptor_fields_and_overlapping_sources_are_not_sufficient() {
        let mut any = PowerLimitDescriptor::default();
        any.level = 1; any.source = 0; any.limit_unit = 1; any.limit = 75_000;
        let mut mains = any; mains.source = 1; mains.enabled = 2;
        let domain = DomainReport { domain_type: Some(1), on_subdevice: Some(0), subdevice_id: Some(0),
            properties: Err(DiagnosticError::Unsupported), descriptors: Ok(vec![any, mains]) };
        let assessment = assess_domain(&domain, Some(43_000));
        assert!(assessment.ambiguous_descriptors && assessment.unknown_descriptor_fields);
        assert!(!assessment.apparent_unmapped_discrepancy, "mA is not mW");
        assert!(!assessment.sufficient_for_mapping);
        let mut unknown_fields = any;
        unknown_fields.level = 0; unknown_fields.source = 999; unknown_fields.limit_unit = 0;
        unknown_fields.enabled_state_locked = u8::MAX; unknown_fields.interval_value_locked = u8::MAX;
        unknown_fields.limit_value_locked = u8::MAX;
        let unknown_domain = DomainReport { domain_type: Some(999), on_subdevice: Some(u8::MAX), subdevice_id: None,
            properties: Err(DiagnosticError::Unavailable), descriptors: Ok(vec![unknown_fields]) };
        let unknown_assessment = assess_domain(&unknown_domain, Some(43_000));
        assert!(unknown_assessment.unknown_domain && unknown_assessment.unknown_subdevice && unknown_assessment.unknown_descriptor_fields);
        assert!(!unknown_assessment.apparent_unmapped_discrepancy);
        let unknown = DomainReport { domain_type: None, on_subdevice: None, subdevice_id: None,
            properties: Err(DiagnosticError::Unavailable), descriptors: Err(DiagnosticError::Unsupported) };
        assert!(assess_domain(&unknown, Some(43_000)).unknown_descriptor_fields);
    }

    unsafe extern "C" fn properties(_: Handle, p: *mut PowerProperties) -> u32 {
        assert_eq!((*p).stype, 0xd);
        (*p).default_limit = 43000;
        (*p).min_limit = -1;
        (*p).max_limit = -1;
        (*p).can_control = 1;
        0
    }
    unsafe extern "C" fn domain_properties(_: Handle, p: *mut PowerProperties) -> u32 {
        assert_eq!((*p).stype, 0xd);
        let ext = (*p).next.cast::<PowerExtendedProperties>();
        assert_eq!((*ext).stype, 0x28);
        assert!((*ext).next.is_null() && (*ext).default_limit.is_null());
        (*ext).domain = 999;
        (*p).on_subdevice = 1; (*p).subdevice_id = 4;
        0
    }
    #[test]
    fn extension_getter_initializes_chain_and_keeps_unrecognized_domain() {
        unsafe {
            let (p, domain) = read_domain_properties(1usize as Handle, Some(domain_properties)).unwrap();
            assert_eq!(domain, Some(999));
            assert_eq!((p.on_subdevice, p.subdevice_id, p.min_limit), (1, 4, -1));
            assert!(p.next.is_null());
            let (_, ignored) = read_domain_properties(1usize as Handle, Some(empty_properties)).unwrap();
            assert_eq!(ignored, None);
            assert!(matches!(read_domain_properties(1usize as Handle, None), Err(ObserveError::MissingExport(_))));
        }
    }
    unsafe extern "C" fn limits(_: Handle, count: *mut u32, p: *mut PowerLimitDescriptor) -> u32 {
        if p.is_null() { *count = 2; return 0; }
        assert_eq!(*count, 2);
        assert_eq!((*p).stype, 0x27);
        assert_eq!((*p.add(1)).stype, 0x27);
        (*p).level = 1; (*p).source = 2; (*p).limit_unit = 1;
        (*p).limit = 75000; (*p).limit_value_locked = 1;
        (*p.add(1)).level = 3; (*p.add(1)).source = 1;
        (*p.add(1)).limit_unit = 2; (*p.add(1)).limit = 1200;
        0
    }
    #[test]
    fn x64_abi_layout_matches_c() {
        assert_eq!(size_of::<PowerProperties>(), 40);
        assert_eq!(align_of::<PowerProperties>(), 8);
        assert_eq!(offset_of!(PowerProperties, on_subdevice), 16);
        assert_eq!(offset_of!(PowerProperties, default_limit), 28);
        assert_eq!(size_of::<PowerLimitDescriptor>(), 48);
        assert_eq!(align_of::<PowerLimitDescriptor>(), 8);
        assert_eq!(offset_of!(PowerLimitDescriptor, level), 16);
        assert_eq!(offset_of!(PowerLimitDescriptor, interval), 32);
        assert_eq!(offset_of!(PowerLimitDescriptor, limit), 40);
        assert_eq!(size_of::<PowerExtendedProperties>(), 32);
        assert_eq!(align_of::<PowerExtendedProperties>(), 8);
        assert_eq!(offset_of!(PowerExtendedProperties, domain), 16);
        assert_eq!(offset_of!(PowerExtendedProperties, default_limit), 24);
        assert_eq!(size_of::<CtlPciProperties>(), 64);
        assert_eq!(offset_of!(CtlPciProperties, address), 8);
        assert_eq!(offset_of!(CtlPciAddress, domain), 8);
        assert_eq!(offset_of!(CtlPciProperties, speed), 32);
    }
    unsafe extern "C" fn fake_pci(_: Handle, p: *mut CtlPciProperties) -> u32 {
        assert_eq!((*p).size, 64);
        (*p).address.domain = 7; (*p).address.bus = 3;
        (*p).address.device = 0; (*p).address.function = 0; 0
    }
    unsafe extern "C" fn fake_incomplete_pci(_: Handle, _: *mut CtlPciProperties) -> u32 { 0 }
    unsafe extern "C" fn fake_invalid_domain(_: Handle, p: *mut CtlPciProperties) -> u32 {
        (*p).address.domain = 0x10000; (*p).address.bus = 3; (*p).address.device = 0; (*p).address.function = 0; 0
    }
    #[test]
    fn fresh_igcl_pci_getter_does_not_invent_missing_domain() {
        unsafe {
            assert_eq!(read_igcl_pci(1usize as Handle, Some(fake_pci)).unwrap(), target().address);
            assert!(matches!(read_igcl_pci(1usize as Handle, Some(fake_incomplete_pci)), Err(DiagnosticError::Identity)));
            assert!(matches!(read_igcl_pci(1usize as Handle, Some(fake_invalid_domain)), Err(DiagnosticError::Identity)));
            assert!(matches!(read_igcl_pci(1usize as Handle, None), Err(DiagnosticError::Unavailable)));
        }
    }
    #[test]
    fn fake_observation_preserves_unknown_bounds_and_raw_descriptors() {
        let observed = unsafe { observe(1usize as Handle, Some(properties), Some(limits)) }.unwrap();
        assert_eq!((observed.properties.default_limit, observed.properties.min_limit, observed.properties.max_limit), (43000, -1, -1));
        assert_eq!(observed.descriptors.len(), 2);
        let d = &observed.descriptors[0];
        assert_eq!((d.level, d.source, d.limit_unit, d.limit, d.limit_value_locked), (1, 2, 1, 75000, 1));
        let d = &observed.descriptors[1];
        assert_eq!((d.level, d.source, d.limit_unit, d.limit), (3, 1, 2, 1200));
    }
    unsafe extern "C" fn excessive(_: Handle, count: *mut u32, _: *mut PowerLimitDescriptor) -> u32 { *count = MAX_DESCRIPTORS + 1; 0 }
    unsafe extern "C" fn failing(_: Handle, _: *mut PowerProperties) -> u32 { 42 }
    unsafe extern "C" fn empty_properties(_: Handle, _: *mut PowerProperties) -> u32 { 0 }
    unsafe extern "C" fn zero_limits(_: Handle, count: *mut u32, p: *mut PowerLimitDescriptor) -> u32 {
        assert!(p.is_null()); *count = 0; 0
    }
    unsafe extern "C" fn growing_limits(_: Handle, count: *mut u32, p: *mut PowerLimitDescriptor) -> u32 {
        *count = if p.is_null() { 1 } else { 2 }; 0
    }
    unsafe extern "C" fn incomplete_limits(_: Handle, count: *mut u32, _: *mut PowerLimitDescriptor) -> u32 { *count = 1; 0 }
    unsafe extern "C" fn partially_populated(_: Handle, count: *mut u32, p: *mut PowerLimitDescriptor) -> u32 {
        if p.is_null() { *count = 1; } else { (*p).level = 1; (*p).source = 0; (*p).limit_unit = 2;
            (*p).enabled_state_locked = 0; (*p).interval_value_locked = 0; (*p).limit_value_locked = 0; }
        0
    }
    #[test]
    fn partial_success_never_invents_zero_inout_values() {
        let observation = unsafe { observe(1usize as Handle, Some(properties), Some(partially_populated)) }.unwrap();
        let d = &observation.descriptors[0];
        assert_eq!((d.enabled_observed(), d.interval_observed(), d.limit_observed()), (None, None, None));
        let report = DomainReport { domain_type: Some(1), on_subdevice: Some(0), subdevice_id: None,
            properties: Ok(observation.properties), descriptors: Ok(observation.descriptors) };
        assert!(assess_domain(&report, Some(43000)).unknown_descriptor_fields);
    }
    static TRUNCATED_CALLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    static UNSTABLE_COUNTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    unsafe extern "C" fn truncated_growth(_: Handle, count: *mut u32, p: *mut PowerLimitDescriptor) -> u32 {
        let n = TRUNCATED_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let total = if n == 0 { 1 } else { 2 };
        if p.is_null() { *count = total; } else {
            let returned = (*count).min(total); // documented truncation: count stays at requested capacity
            for i in 0..returned { (*p.add(i as usize)).level = i + 1; }
            *count = returned;
        }
        0
    }
    #[test]
    fn rechecks_count_after_documented_truncation_and_returns_complete_snapshot() {
        TRUNCATED_CALLS.store(0, std::sync::atomic::Ordering::SeqCst);
        let observation = unsafe { observe(1usize as Handle, Some(properties), Some(truncated_growth)) }.unwrap();
        assert_eq!(observation.descriptors.len(), 2);
    }
    unsafe extern "C" fn continually_growing(_: Handle, count: *mut u32, p: *mut PowerLimitDescriptor) -> u32 {
        if p.is_null() {
            *count = 1 + (UNSTABLE_COUNTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) % 2);
        } else {
            // Return at most the requested capacity, as the real API may.
            for i in 0..*count { (*p.add(i as usize)).level = i + 1; }
        }
        0
    }
    #[test]
    fn unstable_enumeration_is_never_reported_complete() {
        UNSTABLE_COUNTS.store(0, std::sync::atomic::Ordering::SeqCst);
        assert!(matches!(unsafe { observe(1usize as Handle, Some(properties), Some(continually_growing)) },
            Err(ObserveError::UnstableEnumeration)));
    }
    #[test]
    fn empty_observations_do_not_invent_known_bounds_and_count_growth_fails() {
        unsafe {
            let result = observe(1usize as Handle, Some(empty_properties), Some(zero_limits)).unwrap();
            assert_eq!((result.properties.default_limit, result.properties.min_limit, result.properties.max_limit), (-1, -1, -1));
            assert_eq!(result.properties.on_subdevice, u8::MAX);
            assert!(result.descriptors.is_empty());
            let result = observe(1usize as Handle, Some(empty_properties), Some(incomplete_limits)).unwrap();
            assert_eq!((result.descriptors[0].level, result.descriptors[0].source, result.descriptors[0].enabled), (0, u32::MAX, 0));
            assert!(matches!(observe(1usize as Handle, Some(properties), Some(growing_limits)), Err(ObserveError::DescriptorCount(2))));
        }
    }
    #[test]
    fn missing_exports_errors_and_unbounded_counts_fail_closed() {
        unsafe {
            assert!(matches!(observe(1usize as Handle, None, Some(limits)), Err(ObserveError::MissingExport(_))));
            assert!(matches!(observe(1usize as Handle, Some(properties), None), Err(ObserveError::MissingExport(_))));
            assert!(matches!(observe(std::ptr::null_mut(), Some(properties), Some(limits)), Err(ObserveError::NullDomain)));
            assert!(matches!(observe(1usize as Handle, Some(failing), Some(limits)), Err(ObserveError::Status(_, 42))));
            assert!(matches!(observe(1usize as Handle, Some(properties), Some(excessive)), Err(ObserveError::DescriptorCount(_))));
        }
    }
}
