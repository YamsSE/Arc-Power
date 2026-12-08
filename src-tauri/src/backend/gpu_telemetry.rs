//! Pure source-parity normalization and delta state. This module invokes no
//! driver API, owns no native handles and does not synthesize sensor readings.
//! Sources: igcl-backend.js sampleRawTelemetry/_computeUtilPct and
//! telemetry/telemetry-service.js handleSample.
use super::igcl_runtime::{RawTelemetry, VramTempReading, VramTempStatus};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

pub const DEFAULT_POLL_MS: u64 = 400;
pub const MIN_POLL_MS: u64 = 50;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceTelemetryContext {
    #[serde(default)] pub integrated: bool,
    #[serde(default)] pub mobile: bool,
    pub graphics_clock_mhz: Option<f64>,
}
impl DeviceTelemetryContext {
    pub fn integrated_or_mobile(&self) -> bool { self.integrated || self.mobile }
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetrySample {
    #[serde(skip_serializing_if = "Option::is_none")] pub t: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")] pub gpu_clock_mhz: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")] pub mem_clock_mhz: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")] pub temp_c: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")] pub vram_temp_c: Option<f64>,
    /// Provenance of `vram_temp_c`: "igcl" when the power-telemetry struct
    /// carried it, "lhm" when the resolver fell back to the bridge's
    /// memory-junction sensor, null when neither source produced a value.
    #[serde(skip_serializing_if = "Option::is_none")] pub vram_temp_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub gpu_voltage_v: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")] pub gpu_energy_j: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")] pub vram_energy_j: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")] pub total_energy_j: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")] pub power_energy_j: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")] pub fan_rpm: Option<Vec<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")] pub util_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")] pub power_w: Option<f64>,
    pub throttle: BTreeMap<String, bool>,
}

#[derive(Clone, Copy)]
struct Activity { t: f64, counter: f64 }
#[derive(Clone, Copy)]
struct Energy { t: Option<f64>, counter: Option<f64>, selected_power_counter: bool }

/// The resolved VRAM temperature and where it came from. The resolver is
/// stateful per telemetry lane so a source that starts answering stays in
/// service instead of flapping between IGCL and LHM every poll.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedVramTemp {
    pub value: Option<f64>,
    pub source: Option<&'static str>,
    pub status: VramTempStatus,
    pub detail: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VramTempSource { Igcl, Lhm }
impl VramTempSource {
    fn as_str(self) -> &'static str { match self { Self::Igcl => "igcl", Self::Lhm => "lhm" } }
}

#[derive(Default)]
pub struct VramTempResolver { source: Option<VramTempSource> }
impl VramTempResolver {
    /// Prefer IGCL. Fall back to LHM only when IGCL has no value, and keep the
    /// established source while it keeps producing. An unestablished source
    /// prefers IGCL so the primary stays primary.
    pub fn resolve(&mut self, igcl: Option<&VramTempReading>, lhm: Option<f64>) -> ResolvedVramTemp {
        let igcl_value = igcl.and_then(|reading| reading.value).filter(|value| value.is_finite());
        let lhm_value = lhm.filter(|value| value.is_finite());
        let igcl_status = igcl.map(|reading| reading.status).unwrap_or(VramTempStatus::Unsupported);
        let detail = igcl.and_then(|reading| reading.detail.clone());
        let (value, source) = match self.source {
            Some(VramTempSource::Igcl) => match (igcl_value, lhm_value) {
                (Some(value), _) => (Some(value), Some(VramTempSource::Igcl)),
                (None, Some(value)) => { self.source = Some(VramTempSource::Lhm); (Some(value), Some(VramTempSource::Lhm)) }
                (None, None) => (None, None),
            },
            Some(VramTempSource::Lhm) => match (lhm_value, igcl_value) {
                (Some(value), _) => (Some(value), Some(VramTempSource::Lhm)),
                (None, Some(value)) => { self.source = Some(VramTempSource::Igcl); (Some(value), Some(VramTempSource::Igcl)) }
                (None, None) => (None, None),
            },
            None => match (igcl_value, lhm_value) {
                (Some(value), _) => { self.source = Some(VramTempSource::Igcl); (Some(value), Some(VramTempSource::Igcl)) }
                (None, Some(value)) => { self.source = Some(VramTempSource::Lhm); (Some(value), Some(VramTempSource::Lhm)) }
                (None, None) => (None, None),
            },
        };
        ResolvedVramTemp {
            value,
            source: source.map(VramTempSource::as_str),
            status: if value.is_some() { VramTempStatus::Available } else { igcl_status },
            detail,
        }
    }
}

/// State belongs to one runtime generation. Clear it whenever the runtime,
/// adapter identity or telemetry lane changes; indices alone are not physical
/// identity. Missing samples preserve activity state but reset energy state,
/// matching the two source owners' different update policies.
#[derive(Default)]
pub struct TelemetryNormalizer {
    activity: HashMap<usize, Activity>,
    energy: HashMap<usize, Energy>,
}
impl TelemetryNormalizer {
    pub fn clear(&mut self) { self.activity.clear(); self.energy.clear(); }
    pub fn clear_adapter(&mut self, index: usize) { self.activity.remove(&index); self.energy.remove(&index); }

    /// IGCL already reports seconds, joules, MHz, Celsius, volts and RPM here.
    /// The source applies no scaling based on the native unit tags. Optional
    /// `sensor_temperature_c` must be an actual successful sensor read supplied
    /// by the caller; None leaves the field honestly absent. The runtime
    /// foundation currently does not bind those sensor APIs.
    pub fn normalize(&mut self, raw: &RawTelemetry, device: &DeviceTelemetryContext, sensor_temperature_c: Option<f64>) -> TelemetrySample {
        let item = |key: &str| raw.items.get(key).and_then(|item| finite(item.value));
        let integrated = device.integrated_or_mobile();
        let current = item("gpuCurrentClockFrequency");
        let effective = item("gpuEffectiveClock");
        let gpu_energy = item("gpuEnergyCounter");
        let total_energy = item("totalCardEnergyCounter");
        let gpu_clock = if integrated { effective.or(current).or_else(|| positive_clock(device)) } else { current.or(effective) };
        // The raw struct's classified read is authoritative; the item map is
        // retained for fixture/source-parity callers that build RawTelemetry
        // directly. An absent item is unsupported, not a silent zero.
        let vram_temp = raw.vram_temp.value.or_else(|| item("vramCurrentTemperature"));
        let mut sample = TelemetrySample {
            t: item("timeStamp"), gpu_clock_mhz: gpu_clock,
            mem_clock_mhz: item("vramCurrentClockFrequency").or_else(|| item("vramCurrentEffectiveFrequency")),
            temp_c: item("gpuCurrentTemperature").or_else(|| finite(sensor_temperature_c)),
            vram_temp_c: vram_temp, vram_temp_source: vram_temp.map(|_| "igcl".to_owned()), gpu_voltage_v: item("gpuVoltage"),
            gpu_energy_j: gpu_energy, vram_energy_j: item("vramEnergyCounter"), total_energy_j: total_energy,
            power_energy_j: if integrated { total_energy.or(gpu_energy) } else { None },
            throttle: raw.throttle.clone(), ..TelemetrySample::default()
        };
        let fans: Vec<f64> = raw.fan_rpm.iter().filter_map(|item| finite(item.value)).collect();
        if !fans.is_empty() { sample.fan_rpm = Some(fans); }
        let activity = item("globalActivityCounter").or_else(|| item("renderComputeActivityCounter"));
        sample.util_pct = self.utilization(raw.adapter_index, sample.t, activity);
        self.derive_power(raw.adapter_index, &mut sample);
        sample
    }

    /// The source tolerates a missing/failing power-telemetry surface only for
    /// integrated/mobile devices. The caller supplies wall-clock seconds and
    /// an optional successful sensor read. It must propagate discrete-device
    /// errors rather than invoke this fallback for them.
    pub fn unavailable(&mut self, index: usize, device: &DeviceTelemetryContext, wall_time_seconds: f64, sensor_temperature_c: Option<f64>) -> Result<TelemetrySample, &'static str> {
        if !device.integrated_or_mobile() { return Err("power telemetry failures must remain visible for discrete adapters"); }
        if !wall_time_seconds.is_finite() { return Err("wall-clock timestamp must be finite"); }
        let mut sample = TelemetrySample { t: Some(wall_time_seconds), gpu_clock_mhz: positive_clock(device),
            temp_c: finite(sensor_temperature_c), ..TelemetrySample::default() };
        self.derive_power(index, &mut sample);
        Ok(sample)
    }

    fn utilization(&mut self, index: usize, t: Option<f64>, counter: Option<f64>) -> Option<f64> {
        let (Some(t), Some(counter)) = (t, counter) else { return None; };
        let previous = self.activity.insert(index, Activity { t, counter })?;
        let dt = t - previous.t;
        let dc = counter - previous.counter;
        if !dt.is_finite() || !dc.is_finite() || dt <= 0.0 || dc < 0.0 { return None; }
        let util = dc / dt * 100.0;
        util.is_finite().then(|| util.clamp(0.0, 100.0))
    }
    fn derive_power(&mut self, index: usize, sample: &mut TelemetrySample) {
        let selected_power_counter = sample.power_energy_j.is_some();
        let counter = if selected_power_counter { sample.power_energy_j } else { sample.gpu_energy_j };
        let current = Energy { t: sample.t, counter, selected_power_counter };
        if let Some(previous) = self.energy.insert(index, current) {
            if previous.selected_power_counter != selected_power_counter { return; }
            if let (Some(t), Some(previous_t), Some(energy), Some(previous_energy)) = (current.t, previous.t, counter, previous.counter) {
                let dt = t - previous_t; let de = energy - previous_energy;
                if dt.is_finite() && de.is_finite() && dt > 0.0 && de >= 0.0 { sample.power_w = Some(de / dt); }
            }
        }
    }
}
fn finite(value: Option<f64>) -> Option<f64> { value.filter(|value| value.is_finite()) }
fn positive_clock(device: &DeviceTelemetryContext) -> Option<f64> { finite(device.graphics_clock_mhz).filter(|clock| *clock > 0.0) }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::igcl_runtime::TelemetryItem;
    use std::collections::BTreeMap;

    fn raw(vram_temp: VramTempReading) -> RawTelemetry {
        RawTelemetry { adapter_index: 0, api: "fixture", items: BTreeMap::new(),
            fan_rpm: Vec::new(), throttle: BTreeMap::new(), vram_temp }
    }

    #[test]
    fn normalize_surfaces_the_classified_igcl_vram_reading_with_its_source() {
        let context = DeviceTelemetryContext::default();
        let reading = VramTempReading::available(57.0, "ctlPowerTelemetryGetV2", 1016, 1);
        let sample = TelemetryNormalizer::default().normalize(&raw(reading), &context, None);
        assert_eq!(sample.vram_temp_c, Some(57.0));
        assert_eq!(sample.vram_temp_source.as_deref(), Some("igcl"));
    }

    #[test]
    fn normalize_keeps_an_unsupported_vram_item_null_and_sourceless() {
        let context = DeviceTelemetryContext::default();
        let reading = VramTempReading::unsupported("ctlPowerTelemetryGetV2", 1016, 1,
            "the driver marked vramCurrentTemperature unsupported");
        let sample = TelemetryNormalizer::default().normalize(&raw(reading), &context, None);
        assert_eq!(sample.vram_temp_c, None);
        assert_eq!(sample.vram_temp_source, None);
    }

    #[test]
    fn normalize_still_reads_a_fixture_item_map() {
        let mut raw = raw(VramTempReading::default());
        raw.items.insert("vramCurrentTemperature".into(), TelemetryItem {
            units: 0, data_type: 9, value: Some(61.0), exact_integer: None });
        let sample = TelemetryNormalizer::default().normalize(&raw, &DeviceTelemetryContext::default(), None);
        assert_eq!(sample.vram_temp_c, Some(61.0));
        assert_eq!(sample.vram_temp_source.as_deref(), Some("igcl"));
    }

    #[test]
    fn vram_resolver_prefers_igcl_falls_back_and_sticks() {
        let igcl = VramTempReading::available(57.0, "ctlPowerTelemetryGetV2", 1016, 1);
        let unsupported = VramTempReading::unsupported("ctlPowerTelemetryGetV2", 1016, 1, "unsupported");
        let mut resolver = VramTempResolver::default();
        // IGCL wins even when LHM also has a value.
        assert_eq!(resolver.resolve(Some(&igcl), Some(60.0)).source, Some("igcl"));
        assert_eq!(resolver.resolve(Some(&igcl), Some(60.0)).value, Some(57.0));
        // IGCL stops producing -> fall back to LHM.
        let resolved = resolver.resolve(Some(&unsupported), Some(60.0));
        assert_eq!(resolved.source, Some("lhm"));
        assert_eq!(resolved.value, Some(60.0));
        // LHM keeps producing -> do not flap back to IGCL.
        assert_eq!(resolver.resolve(Some(&igcl), Some(61.0)).source, Some("lhm"));
        // LHM stops producing -> switch back to the recovering IGCL read.
        let resolved = resolver.resolve(Some(&igcl), None);
        assert_eq!(resolved.source, Some("igcl"));
        assert_eq!(resolved.value, Some(57.0));
    }

    #[test]
    fn vram_resolver_reports_explicit_unsupported_and_read_failure_when_both_are_empty() {
        let unsupported = VramTempReading::unsupported("ctlPowerTelemetryGetV2", 1016, 1, "unsupported");
        let mut resolver = VramTempResolver::default();
        let resolved = resolver.resolve(Some(&unsupported), None);
        assert_eq!(resolved.value, None);
        assert_eq!(resolved.source, None);
        assert_eq!(resolved.status, VramTempStatus::Unsupported);
        assert!(resolved.detail.as_deref().unwrap_or_default().contains("unsupported"));

        let read_failed = VramTempReading::read_failed("ctlPowerTelemetryGetV2", 1016, 1, "short struct");
        let resolved = VramTempResolver::default().resolve(Some(&read_failed), None);
        assert_eq!(resolved.status, VramTempStatus::ReadFailed);
        assert_eq!(resolved.source, None);
    }

    #[test]
    fn unavailable_discrete_adapter_is_not_a_successful_empty_sample() {
        assert!(TelemetryNormalizer::default().unavailable(0, &DeviceTelemetryContext::default(), 1.0, None).is_err());
    }
    #[test]
    fn state_is_isolated_and_explicitly_resettable() {
        let mut state = TelemetryNormalizer::default();
        assert!(state.utilization(0, Some(1.0), Some(1.0)).is_none());
        assert!(state.utilization(1, Some(2.0), Some(2.0)).is_none());
        assert_eq!(state.utilization(0, Some(2.0), Some(1.5)), Some(50.0));
        state.clear_adapter(0); assert!(state.utilization(0, Some(3.0), Some(2.0)).is_none());
        state.clear(); assert!(state.utilization(1, Some(3.0), Some(3.0)).is_none());
    }
}
