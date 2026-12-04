//! Session provenance for the Alchemist GPU voltage offset.
//!
//! This authority answers one narrow question: **what was the last effective
//! voltage offset target that Arc Power itself verified through a direct,
//! manual, single-control scalar setter in this process?**
//!
//! It is deliberately NOT:
//! - a hardware read-back (a driver value is never evidence of a user request);
//! - an authorization mechanism (nothing here permits or refuses a write);
//! - tamper-resistant proof of human origin (the origin is an informational
//!   classification hint; a compromised renderer can forge it).
//!
//! Every admission rule fails closed. Ambiguous identity, absent/unknown
//! origin, automation, profile/lock/VF/reset routes, unverified or partial
//! outcomes, non-finite values and stale or replayed sequences all leave the
//! record `Unknown`; none of them fabricate a zero.
//!
//! The record is process-local and memory-only. It must never be persisted and
//! must never be displayed as a hardware reading.

use std::collections::HashMap;

/// The only control this authority records.
pub const VOLTAGE_CONTROL: &str = "gpuVoltOffsetV";

/// Informational classification of who asked for an apply. Never an
/// authorization input and never a security boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// A direct interactive apply from the tuning surface.
    Manual,
    /// Auto Tuning / stability automation.
    Automation,
    /// Absent, legacy, malformed or otherwise ambiguous.
    Unknown,
}

/// Validate the origin hint at the boundary. Only the two exact lowercase
/// tokens are recognised; everything else is `Unknown`.
pub fn classify_origin(hint: Option<&str>) -> Origin {
    match hint {
        Some("manual") => Origin::Manual,
        Some("automation") => Origin::Automation,
        _ => Origin::Unknown,
    }
}

/// The route's own verdict for the scalar setter. Only `Verified` may record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    /// The existing setter succeeded and its read-back verified equality.
    Verified,
    /// The setter or its verification failed before/at the hardware.
    Failed,
    /// The outcome is unknown, partial, or not attributable.
    Unknown,
}

/// One backend-produced evidence packet. The caller (the native host or the
/// standalone broker) fills this from the route's own result; no field may be
/// taken from a renderer claim about success or effective target.
#[derive(Clone, Debug, PartialEq)]
pub struct VoltageEvidence {
    /// Proven physical identity key (`pci:<ven>:<dev>@<bus>:<slot>.<fn>`).
    pub identity: String,
    /// The active apply-transaction lease sequence this evidence belongs to.
    pub sequence: u64,
    pub origin: Origin,
    pub admission: Admission,
    /// True only for a direct single-control scalar route with no lock, VF
    /// curve, profile apply, reset or automation involved.
    pub exact_route: bool,
    /// The backend's own post-clamp / post-native-rounding effective target.
    pub effective_v: Option<f64>,
}

/// Why a publish did not become a record. Informational only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejected {
    Closed,
    BadIdentity,
    MissingSequence,
    StaleSequence,
    NotManual,
    NotVerified,
    MixedRoute,
    BadValue,
}

/// What a publish did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishVerdict {
    Recorded,
    Cleared(Rejected),
}

/// The public read shape. `Unknown` is a real answer, never a zero.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VoltageSnapshot {
    Known { value: f64 },
    Unknown,
}

/// The evidence packet as produced by a route, before it is bound to the
/// apply-transaction lease that carried it. The sequence is never supplied by
/// the caller: the coordinator injects the lease's own sequence, so evidence
/// cannot be replayed against a different transaction.
#[derive(Clone, Debug, PartialEq)]
pub struct EvidenceDraft {
    pub identity: String,
    pub origin: Origin,
    pub admission: Admission,
    pub exact_route: bool,
    pub effective_v: Option<f64>,
}

impl EvidenceDraft {
    /// Bind this draft to the sequence of the lease that carried it.
    ///
    /// Crate-private on purpose. Only
    /// `ApplyTransactionCoordinator::finish_with_evidence` may bind a packet,
    /// and it passes the live lease's own sequence while the FIFO lock is still
    /// held. A caller able to call this could name the sequence it publishes
    /// under and bypass the coordinator's ordering.
    pub(crate) fn into_evidence(self, sequence: u64) -> VoltageEvidence {
        VoltageEvidence {
            identity: self.identity,
            sequence,
            origin: self.origin,
            admission: self.admission,
            exact_route: self.exact_route,
            effective_v: self.effective_v,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Record {
    value: f64,
    sequence: u64,
}

/// Process-local record store. One instance per host process.
#[derive(Debug, Default)]
pub struct SessionProvenance {
    records: HashMap<String, Record>,
    /// Highest sequence consumed per identity. Advancing it for every
    /// transaction is the ordering barrier: a replayed or overtaken publish can
    /// never resurrect an older record.
    floor: HashMap<String, u64>,
    closed: bool,
}

impl SessionProvenance {
    pub fn new() -> Self { Self::default() }

    /// Drop the record for `identity` without touching the ordering barrier.
    /// Call this *before* dispatching any transaction that could change the
    /// voltage offset, so a crash mid-write cannot leave stale evidence.
    pub fn invalidate(&mut self, identity: &str) {
        self.records.remove(identity);
    }

    /// Publish one evidence packet from the apply coordinator.
    ///
    /// Crate-private on purpose: the **sole publisher** is
    /// `ApplyTransactionCoordinator::finish_with_evidence`, which stamps the
    /// packet with the live lease's sequence before releasing the FIFO. Nothing
    /// else may invent a sequence and publish.
    ///
    /// Admission is all-or-nothing for a packet at a newer sequence: it either
    /// records or clears the identity, so a newer rejected publish still
    /// invalidates everything older. A packet at or below the ordering barrier
    /// is a replay or an overtaken publish and is refused without touching the
    /// barrier *or* the newer record.
    pub(crate) fn publish(&mut self, evidence: &VoltageEvidence) -> PublishVerdict {
        if self.closed { return PublishVerdict::Cleared(Rejected::Closed); }
        if !is_proven_identity(&evidence.identity) {
            // An unusable key cannot even be invalidated reliably; drop nothing
            // and record nothing.
            return PublishVerdict::Cleared(Rejected::BadIdentity);
        }
        if evidence.sequence == 0 { return PublishVerdict::Cleared(Rejected::MissingSequence); }

        let identity = evidence.identity.clone();
        if self.floor.get(&identity).is_some_and(|floor| evidence.sequence <= *floor) {
            // Replay or an overtaken publish: refuse without touching the
            // barrier so a genuine later sequence is still admitted, and
            // without clearing the record a newer sequence already published.
            return PublishVerdict::Cleared(Rejected::StaleSequence);
        }
        self.floor.insert(identity.clone(), evidence.sequence);

        let rejection = if evidence.origin != Origin::Manual {
            Some(Rejected::NotManual)
        } else if evidence.admission != Admission::Verified {
            Some(Rejected::NotVerified)
        } else if !evidence.exact_route {
            Some(Rejected::MixedRoute)
        } else {
            match evidence.effective_v {
                Some(value) if value.is_finite() => None,
                _ => Some(Rejected::BadValue),
            }
        };

        match rejection {
            Some(reason) => {
                self.records.remove(&identity);
                PublishVerdict::Cleared(reason)
            }
            None => {
                let value = evidence.effective_v.expect("checked finite above");
                self.records.insert(identity, Record { value, sequence: evidence.sequence });
                PublishVerdict::Recorded
            }
        }
    }

    /// Read the current record. `Unknown` covers closed, never-recorded and
    /// invalidated states alike.
    pub fn read(&self, identity: &str) -> VoltageSnapshot {
        if self.closed { return VoltageSnapshot::Unknown; }
        match self.records.get(identity) {
            Some(record) if record.value.is_finite() => VoltageSnapshot::Known { value: record.value },
            _ => VoltageSnapshot::Unknown,
        }
    }

    /// Shutdown path: forget everything and refuse further publishes.
    pub fn close(&mut self) {
        self.records.clear();
        self.floor.clear();
        self.closed = true;
    }

    pub fn is_closed(&self) -> bool { self.closed }
}

/// Everything the apply seam knows about the route besides its own result.
/// These are *classification* facts, never authorization inputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RouteFacts<'a> {
    pub identity: &'a str,
    /// Validated origin hint from the renderer/worker request, if any.
    pub origin_hint: Option<&'a str>,
    pub profile_apply: bool,
    pub has_lock: bool,
    pub has_vf_curve: bool,
    pub is_reset: bool,
}

const VOLT_EPSILON: f64 = 0.0005;

/// The only unit this authority can record in. A percent-shaped adapter
/// (IGCL unit 11) reports a percentage, never a voltage.
const VOLT_UNITS: &str = "V";

/// True only for a volts-shaped voltage-offset range. A missing or
/// percent-shaped unit means there is no voltage target to record: the scalar
/// core would store a percentage, and a negative request is rewritten to the
/// Sysman -0.2 V clamp, so any derived "target" would be a fabricated volt
/// value.
fn voltage_units_are_volts(caps: &serde_json::Value) -> bool {
    caps.get("ranges")
        .and_then(|ranges| ranges.get(VOLTAGE_CONTROL))
        .and_then(|range| range.get("units"))
        .and_then(serde_json::Value::as_str)
        == Some(VOLT_UNITS)
}

/// The Sysman writer's own success shape. A successful negative/zero Alchemist
/// write answers with a flat `{ok: true, targetV, offsetV}` and no
/// `readBackEqual` (see `sysman_voltage::apply_voltage_offset`): the writer
/// re-read the driver itself, so its `offsetV` is the post-native-rounding
/// effective target for this route.
fn sysman_effective_target(per: &serde_json::Value) -> Option<f64> {
    if per.get("ok") != Some(&serde_json::Value::Bool(true))
        || per.get("stateMayHaveChanged") == Some(&serde_json::Value::Bool(true))
    {
        return None;
    }
    // Both fields are required: `targetV` proves this is the writer's own
    // post-write read-back rather than an arbitrary `{ok: true}` packet.
    per.get("targetV")
        .and_then(serde_json::Value::as_f64)
        .filter(|value| value.is_finite())?;
    per.get("offsetV")
        .and_then(serde_json::Value::as_f64)
        .filter(|value| value.is_finite())
}

/// Mirrors `applyStateMayHaveChanged` in `src/main/apply-routing.js`: the
/// global flag *or* any per-control flag makes the whole run's driver state
/// uncertain, so no control of it is an exact route.
fn state_may_have_changed(result: &serde_json::Value) -> bool {
    let flagged = |value: &serde_json::Value| {
        value.get("stateMayHaveChanged") == Some(&serde_json::Value::Bool(true))
    };
    flagged(result)
        || result
            .get("perControl")
            .and_then(serde_json::Value::as_object)
            .is_some_and(|controls| controls.values().any(flagged))
}

/// Derive the evidence packet for one completed apply from the backend's own
/// request, capability and result shapes.
///
/// Nothing is derived unless the capability range is volts-shaped: a percent
/// unit (or a missing one) is `Unknown` with no target, because the recorded
/// value would not be a voltage.
///
/// The recorded target is the backend's post-clamp effective value, never the
/// caller's raw input:
/// - a Sysman success reports its own post-native-rounding `offsetV`, which
///   wins over every derived value;
/// - otherwise a negative Alchemist offset is clamped by the Sysman writer to
///   `ALCHEMIST_NEGATIVE_VOLT_OFFSET_MIN_V`;
/// - any other value is clamped/snapped by the scalar core's own range.
///
/// The packet is only `Verified` when the route itself reported `ok` with a
/// matching read-back (or with the Sysman writer's own target/offset pair) and
/// no silent no-op; a failed setter is `Failed` only when the route also says
/// state may not have changed; everything else is `Unknown`. Lock, VF,
/// profile, reset and state-may-have-changed routes are never `exact_route`.
pub fn derive_voltage_draft(
    facts: &RouteFacts<'_>,
    settings: &serde_json::Value,
    caps: &serde_json::Value,
    result: &serde_json::Value,
) -> EvidenceDraft {
    let origin = classify_origin(facts.origin_hint);
    let draft = |admission, exact_route, effective_v| EvidenceDraft {
        identity: facts.identity.to_owned(),
        origin,
        admission,
        exact_route,
        effective_v,
    };

    if !voltage_units_are_volts(caps) {
        return draft(Admission::Unknown, false, None);
    }

    let request = settings
        .get(VOLTAGE_CONTROL)
        .and_then(serde_json::Value::as_f64)
        .filter(|value| value.is_finite());

    let per = result.get("perControl").and_then(|per| per.get(VOLTAGE_CONTROL));
    let sysman_target = per.and_then(sysman_effective_target);

    let admission = match per {
        // The Sysman writer verified its own write by re-reading the driver and
        // reporting the resulting target; that shape has no `readBackEqual`.
        Some(_) if sysman_target.is_some() => Admission::Verified,
        Some(per) if per.get("ok") == Some(&serde_json::Value::Bool(true))
            && per.get("readBackEqual") == Some(&serde_json::Value::Bool(true))
            && per.get("silentNoop") != Some(&serde_json::Value::Bool(true)) => Admission::Verified,
        Some(per) if per.get("ok") == Some(&serde_json::Value::Bool(false))
            && per.get("stateMayHaveChanged") != Some(&serde_json::Value::Bool(true)) => Admission::Failed,
        _ => Admission::Unknown,
    };

    let effective_v = sysman_target.or_else(|| request.map(|value| {
        if value < -VOLT_EPSILON {
            value.max(super::sysman_voltage::ALCHEMIST_NEGATIVE_VOLT_OFFSET_MIN_V)
        } else {
            super::gpu_apply::clamped_scalar(settings, caps, super::gpu_apply::ScalarControl::GpuVoltOffset, true)
                .unwrap_or(f64::NAN)
        }
    }).filter(|value| value.is_finite()));

    let exact_route = !facts.profile_apply
        && !facts.has_lock
        && !facts.has_vf_curve
        && !facts.is_reset
        && !state_may_have_changed(result);

    draft(admission, exact_route, effective_v)
}

/// A proven identity is the native canonical PCI key. Anything shorter,
/// synthetic, alias-based or empty is refused: the authority never guesses
/// which physical adapter a record belongs to.
pub fn is_proven_identity(identity: &str) -> bool {
    let Some(rest) = identity.strip_prefix("pci:") else { return false };
    let Some((vendor, tail)) = rest.split_once(':') else { return false };
    let Some((device, address)) = tail.split_once('@') else { return false };
    let Some((bus_slot, function)) = address.rsplit_once('.') else { return false };
    let Some((bus, slot)) = bus_slot.split_once(':') else { return false };
    // The renderer and the native identity helper both use exactly
    // `0x` + eight hex digits; anything shorter cannot match a real row.
    let hex4 = |value: &str| {
        value.len() == 10 && value.starts_with("0x")
            && value[2..].bytes().all(|byte| byte.is_ascii_hexdigit())
    };
    // Address fields are compared numerically, never textually: `00` and `0`
    // are the same address, so padding must not smuggle an unusable `0:0.0`
    // key past the zero check. The digit bounds and the `0`-rejection match
    // `isProvenIdentity` in `src/main/session-provenance.js`.
    let digits = |value: &str, max_digits: usize| -> Option<u32> {
        if value.is_empty() || value.len() > max_digits
            || !value.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        value.parse::<u32>().ok()
    };
    let (Some(bus), Some(slot), Some(function)) =
        (digits(bus, 3), digits(slot, 2), digits(function, 1))
    else {
        return false;
    };
    hex4(vendor) && hex4(device)
        && bus <= 255 && slot <= 31 && function <= 7
        && !(bus == 0 && slot == 0 && function == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "pci:0x00008086:0x000056a0@3:0.0";
    const OTHER: &str = "pci:0x00008086:0x000056a0@4:0.0";

    fn evidence(sequence: u64, value: Option<f64>) -> VoltageEvidence {
        VoltageEvidence {
            identity: ID.to_string(),
            sequence,
            origin: Origin::Manual,
            admission: Admission::Verified,
            exact_route: true,
            effective_v: value,
        }
    }

    #[test]
    fn only_exact_origin_tokens_classify() {
        assert_eq!(classify_origin(Some("manual")), Origin::Manual);
        assert_eq!(classify_origin(Some("automation")), Origin::Automation);
        for hint in [None, Some(""), Some("Manual"), Some(" manual"), Some("profile"), Some("reset")] {
            assert_eq!(classify_origin(hint), Origin::Unknown, "hint {hint:?}");
        }
    }

    #[test]
    fn only_a_verified_direct_manual_target_is_recorded() {
        let mut authority = SessionProvenance::new();
        assert_eq!(authority.read(ID), VoltageSnapshot::Unknown);
        assert_eq!(authority.publish(&evidence(1, Some(-0.100))), PublishVerdict::Recorded);
        assert_eq!(authority.read(ID), VoltageSnapshot::Known { value: -0.100 });
        assert_eq!(authority.read(OTHER), VoltageSnapshot::Unknown);
    }

    #[test]
    fn an_unverified_or_ambiguous_outcome_clears_and_never_fabricates_zero() {
        for (origin, admission, exact_route, value) in [
            (Origin::Manual, Admission::Failed, true, Some(-0.1)),
            (Origin::Manual, Admission::Unknown, true, Some(-0.1)),
            (Origin::Manual, Admission::Verified, false, Some(-0.1)),
            (Origin::Automation, Admission::Verified, true, Some(-0.1)),
            (Origin::Unknown, Admission::Verified, true, Some(-0.1)),
            (Origin::Manual, Admission::Verified, true, None),
            (Origin::Manual, Admission::Verified, true, Some(f64::NAN)),
        ] {
            let mut authority = SessionProvenance::new();
            authority.publish(&evidence(1, Some(-0.100)));
            let packet = VoltageEvidence { origin, admission, exact_route, ..evidence(2, value) };
            assert!(matches!(authority.publish(&packet), PublishVerdict::Cleared(_)));
            assert_eq!(authority.read(ID), VoltageSnapshot::Unknown, "{packet:?}");
        }
    }

    #[test]
    fn an_explicit_verified_zero_is_recorded_as_zero() {
        let mut authority = SessionProvenance::new();
        authority.publish(&evidence(1, Some(-0.100)));
        assert_eq!(authority.publish(&evidence(2, Some(0.0))), PublishVerdict::Recorded);
        assert_eq!(authority.read(ID), VoltageSnapshot::Known { value: 0.0 });
    }

    #[test]
    fn replay_and_overtaken_sequences_are_refused_without_rewriting_the_record() {
        let mut authority = SessionProvenance::new();
        assert_eq!(authority.publish(&evidence(5, Some(-0.1))), PublishVerdict::Recorded);
        // A replay of the accepted sequence may not rewrite the record.
        assert_eq!(authority.publish(&evidence(5, Some(-0.2))), PublishVerdict::Cleared(Rejected::StaleSequence));
        assert_eq!(authority.read(ID), VoltageSnapshot::Known { value: -0.1 });
        assert_eq!(authority.publish(&evidence(4, Some(-0.3))), PublishVerdict::Cleared(Rejected::StaleSequence));
        assert_eq!(authority.read(ID), VoltageSnapshot::Known { value: -0.1 });
        // A genuinely newer sequence still wins.
        assert_eq!(authority.publish(&evidence(6, Some(-0.4))), PublishVerdict::Recorded);
        assert_eq!(authority.read(ID), VoltageSnapshot::Known { value: -0.4 });
    }

    #[test]
    fn a_stale_publish_never_clears_a_newer_record() {
        let mut authority = SessionProvenance::new();
        assert_eq!(authority.publish(&evidence(10, Some(-0.150))), PublishVerdict::Recorded);
        // An out-of-order older packet must not erase what a newer transaction
        // already published.
        assert_eq!(authority.publish(&evidence(9, Some(-0.300))), PublishVerdict::Cleared(Rejected::StaleSequence));
        assert_eq!(authority.read(ID), VoltageSnapshot::Known { value: -0.150 });
        // A newer packet still governs admission, so a newer unverified outcome
        // clears the record it overtook.
        assert_eq!(authority.publish(&evidence(11, None)), PublishVerdict::Cleared(Rejected::BadValue));
        assert_eq!(authority.read(ID), VoltageSnapshot::Unknown);
    }

    #[test]
    fn invalidation_before_a_transaction_fails_closed_until_a_newer_success() {
        let mut authority = SessionProvenance::new();
        authority.publish(&evidence(1, Some(-0.1)));
        authority.invalidate(ID);
        assert_eq!(authority.read(ID), VoltageSnapshot::Unknown);
        // The interrupted transaction's own sequence cannot restore the record.
        assert_eq!(authority.publish(&evidence(1, Some(-0.1))), PublishVerdict::Cleared(Rejected::StaleSequence));
        assert_eq!(authority.read(ID), VoltageSnapshot::Unknown);
        assert_eq!(authority.publish(&evidence(2, Some(-0.1))), PublishVerdict::Recorded);
        assert_eq!(authority.read(ID), VoltageSnapshot::Known { value: -0.1 });
    }

    #[test]
    fn an_unproven_identity_is_refused_and_isolated() {
        let mut authority = SessionProvenance::new();
        for identity in [
            "", "pci:", r"pnp:PCI\VEN_8086", "pci:0x00008086:0x000056a0", "pci:0x00008086:0x000056a0@0:0.0",
            // The zero address is rejected numerically, so padding cannot
            // smuggle it past the check.
            "pci:0x00008086:0x000056a0@000:00.0", "pci:0x00008086:0x000056a0@00:0.0",
            // Field width matches the renderer's validator.
            "pci:0x00008086:0x000056a0@3:0.00", "pci:0x00008086:0x000056a0@3:000.0",
            "pci:0x00008086:0x000056a0@256:0.0", "pci:0x00008086:0x000056a0@3:32.0",
            "pci:0x00008086:0x000056a0@3:0.8", "token:abc", "pci:8086:56a0@3:0.0",
        ] {
            let packet = VoltageEvidence { identity: identity.to_string(), ..evidence(1, Some(-0.1)) };
            assert_eq!(authority.publish(&packet), PublishVerdict::Cleared(Rejected::BadIdentity), "{identity}");
        }
        assert_eq!(authority.read(ID), VoltageSnapshot::Unknown);
    }

    #[test]
    fn a_sequence_of_zero_is_never_admitted() {
        let mut authority = SessionProvenance::new();
        assert_eq!(authority.publish(&evidence(0, Some(-0.1))), PublishVerdict::Cleared(Rejected::MissingSequence));
        assert_eq!(authority.read(ID), VoltageSnapshot::Unknown);
    }

    #[test]
    fn one_identity_never_leaks_into_another() {
        let mut authority = SessionProvenance::new();
        authority.publish(&evidence(1, Some(-0.1)));
        let other = VoltageEvidence { identity: OTHER.to_string(), ..evidence(2, None) };
        authority.publish(&other);
        assert_eq!(authority.read(ID), VoltageSnapshot::Known { value: -0.1 });
        assert_eq!(authority.read(OTHER), VoltageSnapshot::Unknown);
    }

    // Fixtures are parsed from JSON text rather than built with nested
    // `json!` macros: the macro's expansion depth trips the recursion limit at
    // this nesting and the fixtures stay readable as literal wire shapes.
    fn value(text: &str) -> serde_json::Value {
        serde_json::from_str(text).expect("fixture JSON")
    }

    fn caps() -> serde_json::Value {
        value(r#"{"ranges":{"gpuVoltOffsetV":{"min":-0.5,"max":0.0,"step":0.0,"units":"V"}}}"#)
    }

    fn settings_volts(volts: f64) -> serde_json::Value {
        serde_json::json!({ "gpuVoltOffsetV": volts })
    }

    fn verified() -> serde_json::Value {
        value(r#"{"perControl":{"gpuVoltOffsetV":{"ok":true,"readBackEqual":true}}}"#)
    }

    /// A Battlemage-style adapter whose voltage offset is a percentage
    /// (gpu_capabilities maps IGCL unit 11 to `%`).
    fn caps_percent() -> serde_json::Value {
        value(r#"{"ranges":{"gpuVoltOffsetV":{"min":-10,"max":10,"step":1,"units":"%"}}}"#)
    }

    fn caps_without_units() -> serde_json::Value {
        value(r#"{"ranges":{"gpuVoltOffsetV":{"min":-0.5,"max":0.5,"step":0.001}}}"#)
    }

    /// The Sysman writer's real success shape (sysman_voltage.rs): flat
    /// `{ok, targetV, offsetV}` with no `readBackEqual`.
    fn sysman_verified() -> serde_json::Value {
        value(r#"{"perControl":{"gpuVoltOffsetV":{"ok":true,"targetV":0.883,"offsetV":-0.1}}}"#)
    }

    fn facts<'a>(origin_hint: Option<&'a str>) -> RouteFacts<'a> {
        RouteFacts {
            identity: ID, origin_hint,
            profile_apply: false, has_lock: false, has_vf_curve: false, is_reset: false,
        }
    }

    #[test]
    fn derived_target_is_the_backend_clamp_not_the_raw_request() {
        // A negative offset is owned by the Sysman writer, which clamps to its
        // own -200 mV floor; the record must hold that effective target.
        let packet = derive_voltage_draft(&facts(Some("manual")), &settings_volts(-0.300), &caps(), &verified());
        assert_eq!(packet.effective_v, Some(-0.200));
        assert_eq!(packet.admission, Admission::Verified);

        // A positive request is clamped by the scalar range itself.
        let packet = derive_voltage_draft(&facts(Some("manual")), &settings_volts(0.050), &caps(), &verified());
        assert_eq!(packet.effective_v, Some(0.0));

        // A value already inside the range is unchanged.
        let packet = derive_voltage_draft(&facts(Some("manual")), &settings_volts(-0.100), &caps(), &verified());
        assert_eq!(packet.effective_v, Some(-0.100));
    }

    #[test]
    fn a_percent_unit_never_derives_a_voltage_target() {
        // A positive percent request is stored by the scalar core as a
        // percentage, not as volts.
        let positive = derive_voltage_draft(&facts(Some("manual")), &settings_volts(5.0), &caps_percent(), &verified());
        assert_eq!(positive.admission, Admission::Unknown);
        assert_eq!(positive.effective_v, None);
        assert!(!positive.exact_route);

        // A negative percent request is rewritten to the Sysman -0.2 V clamp,
        // so neither the request nor the clamp is this adapter's target.
        let negative = derive_voltage_draft(
            &facts(Some("manual")), &settings_volts(-5.0), &caps_percent(), &sysman_verified(),
        );
        assert_eq!(negative.admission, Admission::Unknown);
        assert_eq!(negative.effective_v, None);

        // Even a verified percent write must not become a voltage record.
        let mut authority = SessionProvenance::new();
        authority.publish(&evidence(1, Some(-0.1)));
        let packet = derive_voltage_draft(&facts(Some("manual")), &settings_volts(5.0), &caps_percent(), &verified());
        assert_eq!(authority.publish(&packet.into_evidence(2)), PublishVerdict::Cleared(Rejected::NotVerified));
        assert_eq!(authority.read(ID), VoltageSnapshot::Unknown);
    }

    #[test]
    fn a_missing_capability_unit_never_derives_a_voltage_target() {
        let missing = derive_voltage_draft(&facts(Some("manual")), &settings_volts(-0.100), &caps_without_units(), &verified());
        assert_eq!(missing.admission, Admission::Unknown);
        assert_eq!(missing.effective_v, None);

        let no_ranges = derive_voltage_draft(&facts(Some("manual")), &settings_volts(-0.100), &value(r#"{}"#), &verified());
        assert_eq!(no_ranges.admission, Admission::Unknown);
        assert_eq!(no_ranges.effective_v, None);
    }

    #[test]
    fn a_sysman_success_is_verified_at_its_own_post_rounding_target() {
        // The negative Alchemist route replaces perControl.gpuVoltOffsetV with
        // the Sysman writer's flat result, which has no readBackEqual.
        let packet = derive_voltage_draft(&facts(Some("manual")), &settings_volts(-0.100), &caps(), &sysman_verified());
        assert_eq!(packet.admission, Admission::Verified);
        assert!(packet.exact_route);
        assert_eq!(packet.effective_v, Some(-0.100));

        // The writer's own offset wins over the request's clamp: a -300 mV
        // request the driver rounded to -99 mV records -99 mV, not -200 mV.
        let rounded = value(r#"{"perControl":{"gpuVoltOffsetV":{"ok":true,"targetV":0.883,"offsetV":-0.099}}}"#);
        let packet = derive_voltage_draft(&facts(Some("manual")), &settings_volts(-0.300), &caps(), &rounded);
        assert_eq!(packet.admission, Admission::Verified);
        assert_eq!(packet.effective_v, Some(-0.099));

        // A failed writer is never verified, even with target/offset present.
        let failed = value(
            r#"{"perControl":{"gpuVoltOffsetV":{"ok":false,"errorCode":"io-failed","targetV":0.883,"offsetV":-0.1}}}"#,
        );
        assert_eq!(
            derive_voltage_draft(&facts(Some("manual")), &settings_volts(-0.100), &caps(), &failed).admission,
            Admission::Failed,
        );

        // Half of the shape is not the writer's own read-back: stay Unknown.
        for partial in [
            r#"{"perControl":{"gpuVoltOffsetV":{"ok":true,"targetV":0.883}}}"#,
            r#"{"perControl":{"gpuVoltOffsetV":{"ok":true,"offsetV":-0.1}}}"#,
        ] {
            let packet = derive_voltage_draft(&facts(Some("manual")), &settings_volts(-0.100), &caps(), &value(partial));
            assert_eq!(packet.admission, Admission::Unknown, "{partial}");
        }
    }

    #[test]
    fn a_per_control_state_may_have_changed_is_never_an_exact_route() {
        // Mirrors apply-routing.js: ANY perControl stateMayHaveChanged makes the
        // whole run's driver state uncertain.
        let uncertain = value(
            r#"{"perControl":{"gpuVoltOffsetV":{"ok":true,"readBackEqual":true},"powerLimitW":{"ok":false,"stateMayHaveChanged":true}}}"#,
        );
        let packet = derive_voltage_draft(&facts(Some("manual")), &settings_volts(-0.100), &caps(), &uncertain);
        assert_eq!(packet.admission, Admission::Verified);
        assert!(!packet.exact_route);

        // The eligible value is still refused by the publish gate.
        let mut authority = SessionProvenance::new();
        authority.publish(&evidence(1, Some(-0.1)));
        assert_eq!(authority.publish(&packet.into_evidence(2)), PublishVerdict::Cleared(Rejected::MixedRoute));
        assert_eq!(authority.read(ID), VoltageSnapshot::Unknown);

        // Only the literal `true` flag matters.
        let quiet = value(
            r#"{"perControl":{"gpuVoltOffsetV":{"ok":true,"readBackEqual":true},"powerLimitW":{"ok":false,"stateMayHaveChanged":false}}}"#,
        );
        assert!(derive_voltage_draft(&facts(Some("manual")), &settings_volts(-0.100), &caps(), &quiet).exact_route);
    }

    #[test]
    fn derived_evidence_fails_closed_without_a_verified_route() {
        let unverified = derive_voltage_draft(
            &facts(Some("manual")), &settings_volts(-0.100), &caps(),
            &value(r#"{"perControl":{"gpuVoltOffsetV":{"ok":true}}}"#),
        );
        assert_eq!(unverified.admission, Admission::Unknown);
        assert_eq!(unverified.exact_route, true);

        let partial = derive_voltage_draft(
            &facts(Some("manual")), &settings_volts(-0.100), &caps(),
            &value(r#"{"perControl":{"gpuVoltOffsetV":{"ok":false,"stateMayHaveChanged":true}}}"#),
        );
        assert_eq!(partial.admission, Admission::Unknown);

        let failed = derive_voltage_draft(
            &facts(Some("manual")), &settings_volts(-0.100), &caps(),
            &value(r#"{"perControl":{"gpuVoltOffsetV":{"ok":false}}}"#),
        );
        assert_eq!(failed.admission, Admission::Failed);

        let noop = derive_voltage_draft(
            &facts(Some("manual")), &settings_volts(-0.100), &caps(),
            &value(r#"{"perControl":{"gpuVoltOffsetV":{"ok":true,"readBackEqual":true,"silentNoop":true}}}"#),
        );
        assert_eq!(noop.admission, Admission::Unknown);

        // No request at all (a core-only apply) is never voltage evidence.
        let core_only = derive_voltage_draft(
            &facts(Some("manual")),
            &value(r#"{"gpuFreqOffsetMhz":25}"#),
            &caps(),
            &verified(),
        );
        assert_eq!(core_only.effective_v, None);
    }

    #[test]
    fn lock_vf_profile_reset_and_global_uncertainty_are_never_exact_routes() {
        let mixed = [
            RouteFacts { has_lock: true, ..facts(Some("manual")) },
            RouteFacts { has_vf_curve: true, ..facts(Some("manual")) },
            RouteFacts { profile_apply: true, ..facts(Some("manual")) },
            RouteFacts { is_reset: true, ..facts(Some("manual")) },
        ];
        for route in mixed {
            let packet = derive_voltage_draft(&route, &settings_volts(-0.100), &caps(), &verified());
            assert!(!packet.exact_route, "{route:?}");
        }
        let uncertain = value(
            r#"{"stateMayHaveChanged":true,"perControl":{"gpuVoltOffsetV":{"ok":true,"readBackEqual":true}}}"#,
        );
        assert!(!derive_voltage_draft(&facts(Some("manual")), &settings_volts(-0.1), &caps(), &uncertain).exact_route);
        assert!(derive_voltage_draft(&facts(Some("manual")), &settings_volts(-0.1), &caps(), &verified()).exact_route);
    }

    #[test]
    fn derived_origin_honours_only_the_exact_tokens() {
        let manual = derive_voltage_draft(&facts(Some("manual")), &settings_volts(-0.1), &caps(), &verified());
        assert_eq!(manual.origin, Origin::Manual);
        let automation = derive_voltage_draft(&facts(Some("automation")), &settings_volts(-0.1), &caps(), &verified());
        assert_eq!(automation.origin, Origin::Automation);
        for hint in [None, Some(""), Some("MANUAL"), Some("profileApply")] {
            let packet = derive_voltage_draft(&facts(hint), &settings_volts(-0.1), &caps(), &verified());
            assert_eq!(packet.origin, Origin::Unknown, "{hint:?}");
        }
    }

    #[test]
    fn an_automation_draft_never_records_even_when_verified() {
        let mut authority = SessionProvenance::new();
        let packet = derive_voltage_draft(&facts(Some("automation")), &settings_volts(-0.1), &caps(), &verified());
        assert_eq!(packet.admission, Admission::Verified);
        assert_eq!(authority.publish(&packet.into_evidence(1)), PublishVerdict::Cleared(Rejected::NotManual));
        assert_eq!(authority.read(ID), VoltageSnapshot::Unknown);
    }

    #[test]
    fn close_is_fail_closed_and_permanent() {
        let mut authority = SessionProvenance::new();
        authority.publish(&evidence(1, Some(-0.1)));
        authority.close();
        assert_eq!(authority.read(ID), VoltageSnapshot::Unknown);
        assert_eq!(authority.publish(&evidence(2, Some(-0.1))), PublishVerdict::Cleared(Rejected::Closed));
        assert_eq!(authority.read(ID), VoltageSnapshot::Unknown);
    }
}
