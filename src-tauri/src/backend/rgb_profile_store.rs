//! Intel LE RGB user profiles: dedicated `rgb-profiles.json` sidecar.
//!
//! Saved looks live in Arc Power on this PC — never on the card (the
//! card is sent colours/effects only via the intel-rgb-* channels).
//! Reads sanitize and repair; a corrupt file is a channel error and
//! is NEVER overwritten (the sidecar transaction validates the
//! previous document before any replacement). Mock sessions never
//! read or write the real file.

use super::intel_le_rgb::{parse_zones_value, ZoneId, ZonesState};
use super::sidecar_file::{Sidecar, SidecarFile};
use super::wire::{decode, WireValue};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::path::Path;

const MAX_PROFILES: usize = 20;
const NAME_MAX_CHARS: usize = 40;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredRgbZone {
    on: bool,
    colour_hex: String,
    brightness: u8,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredLogoZone {
    on: bool,
    brightness: u8,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredZones {
    fan1: StoredRgbZone,
    fan2: StoredRgbZone,
    back: StoredRgbZone,
    ring: StoredRgbZone,
    logo: StoredLogoZone,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredEffect {
    kind: String,
    colour_hex: String,
    speed: u8,
    targets: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredBoard {
    subsys_vendor: u64,
    subsys_id: Option<u64>,
    device_id: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredProfile {
    id: String,
    name: String,
    zones: StoredZones,
    effect_armed: String,
    effect: StoredEffect,
    created_at: String,
    updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    board: Option<StoredBoard>,
}

#[derive(Clone, Debug, Default)]
struct Envelope {
    profiles: Vec<StoredProfile>,
    startup_id: Option<String>,
}

fn invalid(channel: &str) -> String {
    format!("{channel}: invalid payload")
}

fn not_found(channel: &str, id: &str) -> String {
    format!("{channel}: profile not found: {id}")
}

fn now_iso() -> Result<String, String> {
    super::platform_context::clock_snapshot()
        .map(|snapshot| snapshot.now_iso)
        .map_err(|error| error.to_string())
}

fn valid_hex(value: &str) -> bool {
    value.len() == 7
        && value.starts_with('#')
        && value[1..].chars().all(|c| c.is_ascii_hexdigit())
}

fn default_rgb_zone() -> StoredRgbZone {
    StoredRgbZone { on: true, colour_hex: "#ffffff".into(), brightness: 100 }
}

fn clamp_int(value: Option<&Value>, min: f64, max: f64, fallback: f64) -> u8 {
    let number = value.and_then(Value::as_f64).filter(|n| n.is_finite()).unwrap_or(fallback);
    number.round().clamp(min, max) as u8
}

fn sanitize_rgb_zone(value: Option<&Value>) -> StoredRgbZone {
    let Some(object) = value.and_then(Value::as_object) else {
        return default_rgb_zone();
    };
    let colour_hex = object
        .get("colourHex")
        .and_then(Value::as_str)
        .filter(|hex| valid_hex(hex))
        .unwrap_or("#ffffff")
        .to_owned();
    StoredRgbZone {
        on: object.get("on") == Some(&Value::Bool(true)),
        colour_hex,
        brightness: clamp_int(object.get("brightness"), 0.0, 100.0, 100.0),
    }
}

fn sanitize_logo_zone(value: Option<&Value>) -> StoredLogoZone {
    let Some(object) = value.and_then(Value::as_object) else {
        return StoredLogoZone { on: true, brightness: 100 };
    };
    StoredLogoZone {
        on: object.get("on") == Some(&Value::Bool(true)),
        brightness: clamp_int(object.get("brightness"), 0.0, 100.0, 100.0),
    }
}

fn sanitize_zones(value: Option<&Value>) -> StoredZones {
    let get = |key: &str| value.and_then(Value::as_object).and_then(|o| o.get(key));
    StoredZones {
        fan1: sanitize_rgb_zone(get("fan1")),
        fan2: sanitize_rgb_zone(get("fan2")),
        back: sanitize_rgb_zone(get("back")),
        ring: sanitize_rgb_zone(get("ring")),
        logo: sanitize_logo_zone(get("logo")),
    }
}

fn sanitize_effect(value: Option<&Value>) -> StoredEffect {
    let object = value.and_then(Value::as_object);
    let kind = object
        .and_then(|o| o.get("kind"))
        .and_then(Value::as_str)
        .filter(|kind| matches!(*kind, "breathe" | "rainbow"))
        .unwrap_or("breathe")
        .to_owned();
    let colour_hex = object
        .and_then(|o| o.get("colourHex"))
        .and_then(Value::as_str)
        .filter(|hex| valid_hex(hex))
        .unwrap_or("#ffffff")
        .to_owned();
    let speed = clamp_int(object.and_then(|o| o.get("speed")), 1.0, 10.0, 5.0);
    let mut seen = HashSet::new();
    let raw_targets: Vec<String> = object
        .and_then(|o| o.get("targets"))
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .filter(|name| ZoneId::from_wire(name).is_some())
                .collect()
        })
        .unwrap_or_default();
    for name in &raw_targets {
        seen.insert(name.clone());
    }
    // Canonical RGB_ZONES order, deduped.
    let targets = ZoneId::ALL
        .iter()
        .filter(|zone| seen.contains(zone.as_str()))
        .map(|zone| zone.as_str().to_owned())
        .collect();
    StoredEffect { kind, colour_hex, speed, targets }
}

fn sanitize_board(value: Option<&Value>) -> Option<StoredBoard> {
    let object = value.and_then(Value::as_object)?;
    let subsys_vendor = object.get("subsysVendor")?.as_u64().filter(|v| *v <= 0xFFFF)?;
    let subsys_id = match object.get("subsysId") {
        Some(Value::Null) | None => None,
        Some(other) => Some(other.as_u64().filter(|v| *v <= 0xFFFF)?),
    };
    let device_id = object.get("deviceId")?.as_str().filter(|s| !s.is_empty())?.to_owned();
    Some(StoredBoard { subsys_vendor, subsys_id, device_id })
}

fn sanitize_profile(value: &Value) -> Option<StoredProfile> {
    let object = value.as_object()?;
    let id = object.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
    let name = object.get("name").and_then(Value::as_str)?.trim().to_owned();
    if name.is_empty() || name.chars().count() > NAME_MAX_CHARS {
        return None;
    }
    let created_raw = object.get("createdAt").and_then(Value::as_str).filter(|s| !s.is_empty());
    let updated_raw = object.get("updatedAt").and_then(Value::as_str).filter(|s| !s.is_empty());
    let (created_at, updated_at) = match (created_raw, updated_raw) {
        (Some(created), Some(updated)) => (created.to_owned(), updated.to_owned()),
        (Some(created), None) => (created.to_owned(), created.to_owned()),
        (None, Some(updated)) => (updated.to_owned(), updated.to_owned()),
        (None, None) => return None,
    };
    let effect_armed = object
        .get("effectArmed")
        .and_then(Value::as_str)
        .filter(|armed| matches!(*armed, "static" | "breathe" | "rainbow"))
        .unwrap_or("static")
        .to_owned();
    Some(StoredProfile {
        id,
        name,
        zones: sanitize_zones(object.get("zones")),
        effect_armed,
        effect: sanitize_effect(object.get("effect")),
        created_at,
        updated_at,
        board: sanitize_board(object.get("board")),
    })
}

fn sanitize_envelope(value: &Value) -> Envelope {
    let Some(object) = value.as_object() else {
        return Envelope::default();
    };
    let mut profiles: Vec<StoredProfile> = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut seen_names = HashSet::new();
    if let Some(list) = object.get("profiles").and_then(Value::as_array) {
        for entry in list {
            if profiles.len() >= MAX_PROFILES {
                break;
            }
            let Some(profile) = sanitize_profile(entry) else { continue };
            if !seen_ids.insert(profile.id.clone()) {
                continue;
            }
            if !seen_names.insert(profile.name.to_lowercase()) {
                continue;
            }
            profiles.push(profile);
        }
    }
    let startup_id = object
        .get("startupRgbProfileId")
        .and_then(Value::as_str)
        .filter(|id| profiles.iter().any(|p| &p.id == id))
        .map(str::to_owned);
    Envelope { profiles, startup_id }
}

fn envelope_json(envelope: &Envelope) -> Value {
    json!({
        "schemaVersion": 1,
        "profiles": envelope.profiles.iter().map(profile_json).collect::<Vec<Value>>(),
        "startupRgbProfileId": envelope.startup_id,
    })
}

fn profile_json(profile: &StoredProfile) -> Value {
    serde_json::to_value(profile).unwrap_or(Value::Null)
}

fn list_response(envelope: &Envelope) -> Value {
    json!({
        "profiles": envelope.profiles.iter().map(profile_json).collect::<Vec<Value>>(),
        "startupRgbProfileId": envelope.startup_id,
        "available": true,
    })
}

fn zones_to_stored(zones: &ZonesState) -> StoredZones {
    let rgb = |zone: &super::intel_le_rgb::RgbZoneState| StoredRgbZone {
        on: zone.on,
        colour_hex: format!("#{:02x}{:02x}{:02x}", zone.colour[0], zone.colour[1], zone.colour[2]),
        brightness: zone.brightness,
    };
    StoredZones {
        fan1: rgb(&zones.fan1),
        fan2: rgb(&zones.fan2),
        back: rgb(&zones.back),
        ring: rgb(&zones.ring),
        logo: StoredLogoZone { on: zones.logo.on, brightness: zones.logo.brightness },
    }
}

fn object_entries(args: &Value, channel: &str) -> Result<Vec<(String, WireValue)>, String> {
    let WireValue::Array(items) = decode(args).map_err(|_| invalid(channel))? else {
        return Err(invalid(channel));
    };
    if items.len() != 1 {
        return Err(invalid(channel));
    }
    let WireValue::Object(entries) = &items[0] else {
        return Err(invalid(channel));
    };
    Ok(entries.clone())
}

fn check_keys(entries: &[(String, WireValue)], required: &[&str], allowed: &[&str], channel: &str) -> Result<(), String> {
    let mut seen = HashSet::new();
    for (key, _) in entries {
        if !allowed.contains(&key.as_str()) || !seen.insert(key.clone()) {
            return Err(invalid(channel));
        }
    }
    if required.iter().any(|key| !seen.contains(*key)) {
        return Err(invalid(channel));
    }
    Ok(())
}

fn get<'a>(entries: &'a [(String, WireValue)], key: &str) -> Option<&'a WireValue> {
    entries.iter().find(|(name, _)| name == key).map(|(_, value)| value)
}

fn req_string<'a>(entries: &'a [(String, WireValue)], key: &str, channel: &str) -> Result<&'a str, String> {
    match get(entries, key) {
        Some(WireValue::String(value)) => Ok(value),
        _ => Err(invalid(channel)),
    }
}

fn validate_name(name: &str, channel: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > NAME_MAX_CHARS {
        Err(format!("{channel}: invalid-name"))
    } else {
        Ok(trimmed.to_owned())
    }
}

fn find_duplicate(envelope: &Envelope, name: &str, exclude_id: Option<&str>) -> bool {
    let lowered = name.to_lowercase();
    envelope
        .profiles
        .iter()
        .any(|p| Some(p.id.as_str()) != exclude_id && p.name.to_lowercase() == lowered)
}

fn strict_int(value: &WireValue, channel: &str, max: u64) -> Result<u8, String> {
    let WireValue::Number(number) = value else {
        return Err(invalid(channel));
    };
    let Some(unsigned) = number.as_u64().filter(|v| *v <= max) else {
        return Err(invalid(channel));
    };
    u8::try_from(unsigned).map_err(|_| invalid(channel).to_string())
}

fn parse_effect_strict(value: &WireValue, channel: &str) -> Result<StoredEffect, String> {
    let WireValue::Object(entries) = value else {
        return Err(invalid(channel));
    };
    // Reuse the object-map checks on a synthetic one-entry wrapper is
    // awkward; validate inline instead.
    if entries.len() != 4 {
        return Err(invalid(channel));
    }
    let mut kind: Option<String> = None;
    let mut colour_hex: Option<String> = None;
    let mut speed: Option<u8> = None;
    let mut targets: Option<Vec<String>> = None;
    for (key, entry) in entries {
        match key.as_str() {
            "kind" if kind.is_none() => {
                let WireValue::String(name) = entry else { return Err(invalid(channel)) };
                if !matches!(name.as_str(), "breathe" | "rainbow") {
                    return Err(invalid(channel));
                }
                kind = Some(name.clone());
            }
            "colourHex" if colour_hex.is_none() => {
                let WireValue::String(hex) = entry else { return Err(invalid(channel)) };
                if !valid_hex(hex) {
                    return Err(invalid(channel));
                }
                colour_hex = Some(hex.clone());
            }
            "speed" if speed.is_none() => {
                let value = strict_int(entry, channel, 10)?;
                if value == 0 {
                    return Err(invalid(channel));
                }
                speed = Some(value);
            }
            "targets" if targets.is_none() => {
                let WireValue::Array(list) = entry else { return Err(invalid(channel)) };
                let mut seen = HashSet::new();
                let mut parsed = Vec::new();
                for item in list {
                    let WireValue::String(name) = item else { return Err(invalid(channel)) };
                    if ZoneId::from_wire(name).is_none() || !seen.insert(name.clone()) {
                        return Err(invalid(channel));
                    }
                    parsed.push(name.clone());
                }
                targets = Some(parsed);
            }
            _ => return Err(invalid(channel)),
        }
    }
    Ok(StoredEffect {
        kind: kind.ok_or_else(|| invalid(channel))?,
        colour_hex: colour_hex.ok_or_else(|| invalid(channel))?,
        speed: speed.ok_or_else(|| invalid(channel))?,
        targets: targets.ok_or_else(|| invalid(channel))?,
    })
}

fn parse_board_strict(value: &WireValue, channel: &str) -> Result<StoredBoard, String> {
    let WireValue::Object(entries) = value else {
        return Err(invalid(channel));
    };
    if entries.len() != 3 {
        return Err(invalid(channel));
    }
    let mut vendor: Option<u64> = None;
    let mut subsys: Option<Option<u64>> = None;
    let mut device_id: Option<String> = None;
    for (key, entry) in entries {
        match key.as_str() {
            "subsysVendor" if vendor.is_none() => {
                let WireValue::Number(number) = entry else { return Err(invalid(channel)) };
                vendor = Some(number.as_u64().filter(|v| *v <= 0xFFFF).ok_or_else(|| invalid(channel))?);
            }
            "subsysId" if subsys.is_none() => {
                subsys = Some(match entry {
                    WireValue::Null => None,
                    WireValue::Number(number) => Some(number.as_u64().filter(|v| *v <= 0xFFFF).ok_or_else(|| invalid(channel))?),
                    _ => return Err(invalid(channel)),
                });
            }
            "deviceId" if device_id.is_none() => {
                let WireValue::String(text) = entry else { return Err(invalid(channel)) };
                if text.is_empty() {
                    return Err(invalid(channel));
                }
                device_id = Some(text.clone());
            }
            _ => return Err(invalid(channel)),
        }
    }
    Ok(StoredBoard {
        subsys_vendor: vendor.ok_or_else(|| invalid(channel))?,
        subsys_id: subsys.ok_or_else(|| invalid(channel))?,
        device_id: device_id.ok_or_else(|| invalid(channel))?,
    })
}

/// Surface corrupt-file failures with the channel taxonomy before
/// entering a transaction (which still re-validates previous bytes).
fn ensure_loadable(file: &SidecarFile, channel: &str) -> Result<(), String> {
    match file.read() {
        Ok(_) => Ok(()),
        Err(_) => Err(format!("{channel}: could not load profiles")),
    }
}

fn load_envelope(file: &SidecarFile, channel: &str) -> Result<Envelope, String> {
    match file.read() {
        Ok(None) => Ok(Envelope::default()),
        Ok(Some(value)) => Ok(sanitize_envelope(&value)),
        Err(_) => Err(format!("{channel}: could not load profiles")),
    }
}

fn parse_empty(args: &Value, channel: &str) -> Result<(), String> {
    match decode(args) {
        Ok(WireValue::Array(items)) if items.is_empty() => Ok(()),
        _ => Err(invalid(channel)),
    }
}

/// The five rgb-profile-* channels. Mock sessions get `available:false`
/// and never touch the real file; mutations in mock are errors.
pub fn invoke(channel: &str, args: &Value, root: &Path, mock_mode: bool) -> Result<Value, String> {
    match channel {
        "rgb-profile-list" => {
            parse_empty(args, channel)?;
            if mock_mode {
                return Ok(json!({"profiles": [], "startupRgbProfileId": null, "available": false}));
            }
            let file = SidecarFile::new(root.to_path_buf(), Sidecar::RgbProfiles)
                .map_err(|_| format!("{channel}: could not load profiles"))?;
            ensure_loadable(&file, channel)?;
            let envelope = load_envelope(&file, channel)?;
            Ok(list_response(&envelope))
        }
        "rgb-profile-save" => {
            let entries = object_entries(args, channel)?;
            check_keys(&entries, &["name", "zones", "effectArmed", "effect"], &["name", "zones", "effectArmed", "effect", "board", "id"], channel)?;
            let name = validate_name(req_string(&entries, "name", channel)?, channel)?;
            let zones_wire = get(&entries, "zones").expect("checked").clone();
            let zones = zones_to_stored(&parse_zones_value(&zones_wire, channel)?);
            let effect_armed = req_string(&entries, "effectArmed", channel)?.to_owned();
            if !matches!(effect_armed.as_str(), "static" | "breathe" | "rainbow") {
                return Err(invalid(channel));
            }
            let effect = parse_effect_strict(get(&entries, "effect").expect("checked"), channel)?;
            let board = match get(&entries, "board") {
                Some(value) => Some(parse_board_strict(value, channel)?),
                None => None,
            };
            let overwrite_id: Option<String> = match get(&entries, "id") {
                Some(WireValue::String(id)) if !id.is_empty() => Some(id.clone()),
                Some(_) => return Err(invalid(channel)),
                None => None,
            };
            if mock_mode {
                return Err(format!("{channel}: not available in mock mode"));
            }
            let file = SidecarFile::new(root.to_path_buf(), Sidecar::RgbProfiles)
                .map_err(|_| format!("{channel}: could not load profiles"))?;
            ensure_loadable(&file, channel)?;
            let result = file.transaction(|previous| {
                let mut envelope = previous.as_ref().map(sanitize_envelope).unwrap_or_default();
                if find_duplicate(&envelope, &name, overwrite_id.as_deref()) {
                    return Err(format!("{channel}: duplicate-name"));
                }
                let now = now_iso()?;
                let profile = if let Some(id) = &overwrite_id {
                    let index = envelope
                        .profiles
                        .iter()
                        .position(|p| &p.id == id)
                        .ok_or_else(|| not_found(channel, id))?;
                    let existing = &mut envelope.profiles[index];
                    existing.name = name.clone();
                    existing.zones = zones.clone();
                    existing.effect_armed = effect_armed.clone();
                    existing.effect = effect.clone();
                    if board.is_some() {
                        existing.board = board.clone();
                    }
                    existing.updated_at = now;
                    existing.clone()
                } else {
                    if envelope.profiles.len() >= MAX_PROFILES {
                        return Err("rgb-profile-limit: maximum 20 profiles".to_owned());
                    }
                    let profile = StoredProfile {
                        id: format!("{:032x}", rand::random::<u128>()),
                        name: name.clone(),
                        zones: zones.clone(),
                        effect_armed: effect_armed.clone(),
                        effect: effect.clone(),
                        created_at: now.clone(),
                        updated_at: now,
                        board: board.clone(),
                    };
                    envelope.profiles.push(profile.clone());
                    profile
                };
                let saved = profile.clone();
                Ok((envelope_json(&envelope), (saved, envelope)))
            });
            match result {
                Ok((saved, envelope)) => Ok(json!({
                    "profile": profile_json(&saved),
                    "profiles": envelope.profiles.iter().map(profile_json).collect::<Vec<Value>>(),
                    "startupRgbProfileId": envelope.startup_id,
                    "available": true,
                })),
                Err(error) => Err(error),
            }
        }
        "rgb-profile-rename" => {
            let entries = object_entries(args, channel)?;
            check_keys(&entries, &["id", "name"], &["id", "name"], channel)?;
            let id = req_string(&entries, "id", channel)?.to_owned();
            if id.is_empty() {
                return Err(invalid(channel));
            }
            let name = validate_name(req_string(&entries, "name", channel)?, channel)?;
            if mock_mode {
                return Err(format!("{channel}: not available in mock mode"));
            }
            let file = SidecarFile::new(root.to_path_buf(), Sidecar::RgbProfiles)
                .map_err(|_| format!("{channel}: could not load profiles"))?;
            ensure_loadable(&file, channel)?;
            let result = file.transaction(|previous| {
                let mut envelope = previous.as_ref().map(sanitize_envelope).unwrap_or_default();
                if find_duplicate(&envelope, &name, Some(&id)) {
                    return Err(format!("{channel}: duplicate-name"));
                }
                let index = envelope
                    .profiles
                    .iter()
                    .position(|p| p.id == id)
                    .ok_or_else(|| not_found(channel, &id))?;
                envelope.profiles[index].name = name.clone();
                envelope.profiles[index].updated_at = now_iso()?;
                Ok((envelope_json(&envelope), envelope))
            });
            match result {
                Ok(envelope) => Ok(list_response(&envelope)),
                Err(error) => Err(error),
            }
        }
        "rgb-profile-delete" => {
            let entries = object_entries(args, channel)?;
            check_keys(&entries, &["id"], &["id"], channel)?;
            let id = req_string(&entries, "id", channel)?.to_owned();
            if id.is_empty() {
                return Err(invalid(channel));
            }
            if mock_mode {
                return Err(format!("{channel}: not available in mock mode"));
            }
            let file = SidecarFile::new(root.to_path_buf(), Sidecar::RgbProfiles)
                .map_err(|_| format!("{channel}: could not load profiles"))?;
            ensure_loadable(&file, channel)?;
            let result = file.transaction(|previous| {
                let mut envelope = previous.as_ref().map(sanitize_envelope).unwrap_or_default();
                let index = envelope
                    .profiles
                    .iter()
                    .position(|p| p.id == id)
                    .ok_or_else(|| not_found(channel, &id))?;
                envelope.profiles.remove(index);
                if envelope.startup_id.as_deref() == Some(id.as_str()) {
                    envelope.startup_id = None;
                }
                Ok((envelope_json(&envelope), envelope))
            });
            match result {
                Ok(envelope) => Ok(list_response(&envelope)),
                Err(error) => Err(error),
            }
        }
        "rgb-profile-set-startup" => {
            let entries = object_entries(args, channel)?;
            check_keys(&entries, &["id"], &["id"], channel)?;
            let target: Option<String> = match get(&entries, "id") {
                Some(WireValue::Null) => None,
                Some(WireValue::String(id)) if !id.is_empty() => Some(id.clone()),
                _ => return Err(invalid(channel)),
            };
            if mock_mode {
                return Err(format!("{channel}: not available in mock mode"));
            }
            let file = SidecarFile::new(root.to_path_buf(), Sidecar::RgbProfiles)
                .map_err(|_| format!("{channel}: could not load profiles"))?;
            ensure_loadable(&file, channel)?;
            let result = file.transaction(|previous| {
                let mut envelope = previous.as_ref().map(sanitize_envelope).unwrap_or_default();
                if let Some(id) = &target {
                    if !envelope.profiles.iter().any(|p| &p.id == id) {
                        return Err(not_found(channel, id));
                    }
                }
                envelope.startup_id = target.clone();
                Ok((envelope_json(&envelope), envelope))
            });
            match result {
                Ok(envelope) => Ok(list_response(&envelope)),
                Err(error) => Err(error),
            }
        }
        _ => Err(format!("{channel}: unknown channel")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("arc-rgb-profile-test-{:032x}", rand::random::<u128>()));
            std::fs::create_dir(&root).unwrap();
            Self(root)
        }
        fn file_path(&self) -> PathBuf {
            self.0.join("rgb-profiles.json")
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            if self.0.parent() == Some(std::env::temp_dir().as_path()) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    fn w(value: Value) -> Value {
        super::super::wire::encode_args_with_one(&value).unwrap()
    }

    fn zones_wire() -> Value {
        json!({
            "fan1": {"on": true, "colour": {"r": 255, "g": 0, "b": 0}, "brightness": 100},
            "fan2": {"on": true, "colour": {"r": 0, "g": 255, "b": 0}, "brightness": 100},
            "back": {"on": true, "colour": {"r": 0, "g": 0, "b": 255}, "brightness": 100},
            "ring": {"on": true, "colour": {"r": 255, "g": 255, "b": 255}, "brightness": 100},
            "logo": {"on": true, "brightness": 50}
        })
    }

    fn effect_wire() -> Value {
        json!({"kind": "breathe", "colourHex": "#7c5cff", "speed": 5, "targets": ["fan1", "ring"]})
    }

    fn save_args(name: &str) -> Value {
        w(json!({"name": name, "zones": zones_wire(), "effectArmed": "static", "effect": effect_wire()}))
    }

    #[test]
    fn roundtrip_save_list_overwrite_preserves_id_and_created() {
        let temp = Temp::new();
        let saved = invoke("rgb-profile-save", &save_args("  My Profile  "), &temp.0, false).unwrap();
        assert_eq!(saved["profile"]["name"], "My Profile");
        let id = saved["profile"]["id"].as_str().unwrap().to_owned();
        assert_eq!(id.len(), 32);
        assert_eq!(saved["available"], true);
        let created = saved["profile"]["createdAt"].as_str().unwrap().to_owned();
        let empty = json!({"t": "array", "v": []});
        let listed = invoke("rgb-profile-list", &empty, &temp.0, false).unwrap();
        assert_eq!(listed["profiles"].as_array().unwrap().len(), 1);
        assert_eq!(listed["startupRgbProfileId"], Value::Null);

        let mut overwrite = zones_wire();
        overwrite["fan1"]["colour"]["r"] = json!(0);
        let again = invoke(
            "rgb-profile-save",
            &w(json!({"id": id, "name": "My Profile", "zones": overwrite, "effectArmed": "breathe", "effect": effect_wire()})),
            &temp.0,
            false,
        )
        .unwrap();
        assert_eq!(again["profile"]["id"], id);
        assert_eq!(again["profile"]["createdAt"], created, "createdAt preserved on overwrite");
        assert!(again["profile"]["updatedAt"].as_str().unwrap() >= created.as_str());
        assert_eq!(again["profile"]["zones"]["fan1"]["colourHex"], "#000000");
    }

    #[test]
    fn cap_twenty_duplicate_and_invalid_names() {
        let temp = Temp::new();
        for i in 0..20 {
            invoke("rgb-profile-save", &save_args(&format!("Profile {i}")), &temp.0, false).unwrap();
        }
        let err = invoke("rgb-profile-save", &save_args("Profile 20"), &temp.0, false).unwrap_err();
        assert_eq!(err, "rgb-profile-limit: maximum 20 profiles");
        let dup = invoke("rgb-profile-save", &save_args("profile 3"), &temp.0, false).unwrap_err();
        assert_eq!(dup, "rgb-profile-save: duplicate-name");
        let empty_err = invoke("rgb-profile-save", &save_args("   "), &temp.0, false).unwrap_err();
        assert_eq!(empty_err, "rgb-profile-save: invalid-name");
        let long_err = invoke("rgb-profile-save", &save_args(&"x".repeat(41)), &temp.0, false).unwrap_err();
        assert_eq!(long_err, "rgb-profile-save: invalid-name");
    }

    #[test]
    fn rename_delete_and_startup_flow() {
        let temp = Temp::new();
        let a = invoke("rgb-profile-save", &save_args("Alpha"), &temp.0, false).unwrap();
        let b = invoke("rgb-profile-save", &save_args("Beta"), &temp.0, false).unwrap();
        let id_a = a["profile"]["id"].as_str().unwrap();
        let id_b = b["profile"]["id"].as_str().unwrap();
        let empty = json!({"t": "array", "v": []});
        let set = invoke("rgb-profile-set-startup", &w(json!({"id": id_a})), &temp.0, false).unwrap();
        assert_eq!(set["startupRgbProfileId"], id_a);
        let moved = invoke("rgb-profile-set-startup", &w(json!({"id": id_b})), &temp.0, false).unwrap();
        assert_eq!(moved["startupRgbProfileId"], id_b, "set moves the single startup flag");
        let bad = invoke("rgb-profile-set-startup", &w(json!({"id": "missing-id"})), &temp.0, false).unwrap_err();
        assert!(bad.contains("profile not found"), "{bad}");
        let renamed = invoke("rgb-profile-rename", &w(json!({"id": id_b, "name": "Beta Two"})), &temp.0, false).unwrap();
        assert_eq!(renamed["profiles"][1]["name"], "Beta Two");
        let dup_rename = invoke("rgb-profile-rename", &w(json!({"id": id_b, "name": "alpha"})), &temp.0, false).unwrap_err();
        assert_eq!(dup_rename, "rgb-profile-rename: duplicate-name");
        let deleted = invoke("rgb-profile-delete", &w(json!({"id": id_b})), &temp.0, false).unwrap();
        assert_eq!(deleted["startupRgbProfileId"], Value::Null, "deleting startup profile clears the flag");
        assert_eq!(deleted["profiles"].as_array().unwrap().len(), 1);
        let listed = invoke("rgb-profile-list", &empty, &temp.0, false).unwrap();
        assert_eq!(listed["profiles"].as_array().unwrap().len(), 1);
        let cleared = invoke("rgb-profile-set-startup", &w(json!({"id": null})), &temp.0, false).unwrap();
        assert_eq!(cleared["startupRgbProfileId"], Value::Null);
    }

    #[test]
    fn sanitize_repairs_and_drops_on_read() {
        let temp = Temp::new();
        let doc = json!({
            "schemaVersion": 1,
            "startupRgbProfileId": "dangling",
            "profiles": [
                "junk",
                {"id": "", "name": "x", "createdAt": "t", "updatedAt": "t"},
                {"id": "ok-1", "name": "  Kept  ", "createdAt": "2026-01-01T00:00:00.000Z",
                 "zones": {"fan2": {"on": true, "colourHex": "nope", "brightness": 150},
                           "ring": {"on": "yes", "colourHex": "#00FF00", "brightness": -5},
                           "logo": {"on": true, "brightness": 33}},
                 "effectArmed": "bogus",
                 "effect": {"kind": "bogus", "colourHex": "bad", "speed": 99, "targets": ["ring", "bogus", "ring", "fan1"]},
                 "board": {"subsysVendor": "x"}},
                {"id": "ok-1", "name": "Dupe Id", "createdAt": "t", "updatedAt": "t"},
                {"id": "ok-2", "name": "kept", "createdAt": "t", "updatedAt": "t"},
                {"id": "ok-3", "name": "No Times"},
                {"id": "ok-4", "name": "Half Time", "updatedAt": "2026-02-02T00:00:00.000Z"},
            ]
        });
        std::fs::write(temp.file_path(), serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
        let empty = json!({"t": "array", "v": []});
        let listed = invoke("rgb-profile-list", &empty, &temp.0, false).unwrap();
        let profiles = listed["profiles"].as_array().unwrap();
        let ids: Vec<&str> = profiles.iter().map(|p| p["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["ok-1", "ok-4"], "drops: junk, empty id, dup id, dup name (ci), no-times");
        let kept = &profiles[0];
        assert_eq!(kept["name"], "Kept");
        assert_eq!(kept["zones"]["fan1"]["colourHex"], "#ffffff", "missing zone repaired to default");
        assert_eq!(kept["zones"]["fan2"]["colourHex"], "#ffffff", "invalid colourHex repaired");
        assert_eq!(kept["zones"]["fan2"]["brightness"], 100, "brightness clamped");
        assert_eq!(kept["zones"]["ring"]["brightness"], 0, "negative brightness clamped to 0");
        assert_eq!(kept["effectArmed"], "static");
        assert_eq!(kept["effect"]["kind"], "breathe");
        assert_eq!(kept["effect"]["speed"], 10);
        assert_eq!(kept["effect"]["colourHex"], "#ffffff");
        assert_eq!(kept["effect"]["targets"], json!(["fan1", "ring"]), "canonical order, deduped, valid only");
        assert!(kept.get("board").is_none(), "malformed board dropped, entry kept");
        assert_eq!(profiles[1]["createdAt"], "2026-02-02T00:00:00.000Z", "missing timestamp filled from sibling");
        assert_eq!(listed["startupRgbProfileId"], Value::Null, "dangling startup id cleared");
    }

    #[test]
    fn sanitize_bounds_oversized_sidecar_to_twenty() {
        let temp = Temp::new();
        let mut profiles = Vec::new();
        for i in 0..23 {
            profiles.push(json!({
                "id": format!("p{i}"), "name": format!("Profile {i}"),
                "createdAt": "2026-01-01T00:00:00.000Z", "updatedAt": "2026-01-01T00:00:00.000Z"
            }));
        }
        let doc = json!({"schemaVersion": 1, "startupRgbProfileId": "p22", "profiles": profiles});
        std::fs::write(temp.file_path(), serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
        let empty = json!({"t": "array", "v": []});
        let listed = invoke("rgb-profile-list", &empty, &temp.0, false).unwrap();
        let kept = listed["profiles"].as_array().unwrap();
        assert_eq!(kept.len(), 20, "first 20 survivors retained");
        assert_eq!(kept[19]["id"], "p19");
        assert_eq!(listed["startupRgbProfileId"], Value::Null, "startup id pointing past the cap is dropped");
    }

    #[test]
    fn corrupt_file_is_never_overwritten() {
        let temp = Temp::new();
        let garbage = b"not json{{{";
        std::fs::write(temp.file_path(), garbage).unwrap();
        let empty = json!({"t": "array", "v": []});
        let err = invoke("rgb-profile-list", &empty, &temp.0, false).unwrap_err();
        assert!(err.contains("could not load profiles"), "{err}");
        let save_err = invoke("rgb-profile-save", &save_args("Nope"), &temp.0, false).unwrap_err();
        assert!(save_err.contains("could not load"), "{save_err}");
        assert_eq!(std::fs::read(temp.file_path()).unwrap(), garbage, "corrupt bytes untouched");
    }

    #[test]
    fn mock_never_touches_the_real_file() {
        let temp = Temp::new();
        let empty = json!({"t": "array", "v": []});
        let listed = invoke("rgb-profile-list", &empty, &temp.0, true).unwrap();
        assert_eq!(listed, json!({"profiles": [], "startupRgbProfileId": null, "available": false}));
        let err = invoke("rgb-profile-save", &save_args("Mock"), &temp.0, true).unwrap_err();
        assert_eq!(err, "rgb-profile-save: not available in mock mode");
        assert!(!temp.file_path().exists(), "mock created no file");
        let missing = invoke("rgb-profile-list", &empty, &temp.0, false).unwrap();
        assert_eq!(missing["available"], true);
        assert!(!temp.file_path().exists(), "plain list on missing file creates nothing");
    }
}