//! Profile persistence and physical-GPU identity helpers.
use super::{migrations::SCHEMA_VERSION, store_file::{SchemaStore, StoreFile}};
use serde_json::{json, Map, Value};
use std::{collections::HashSet, sync::Arc};

fn js_entries(map: &Map<String,Value>) -> Vec<(&String,&Value)> {
    fn array_index(key:&str)->Option<u32> {
        let index=key.parse::<u32>().ok()?;
        (index != u32::MAX && index.to_string() == key).then_some(index)
    }
    let mut indexed:Vec<_>=map.iter().filter_map(|entry|array_index(entry.0).map(|index|(index,entry))).collect();
    indexed.sort_by_key(|(index,_)|*index);
    indexed.into_iter().map(|(_,entry)|entry).chain(map.iter().filter(|(key,_)|array_index(key).is_none())).collect()
}

pub fn normalize_profile_gpu_key(value: &Value) -> Option<String> {
    value.as_str().filter(|s| { let len = s.encode_utf16().count(); len > 0 && len <= 256 }).map(str::to_owned)
}

pub fn is_valid_profile_id(id: &str) -> bool {
    !id.is_empty() && id.encode_utf16().count() <= 256 && !id.chars().any(is_js_whitespace)
}

pub fn normalize_profile_id(value: &Value) -> Option<String> {
    value.as_str().filter(|id| is_valid_profile_id(id)).map(str::to_owned)
}

/// ECMAScript WhiteSpace + LineTerminator; Rust trim additionally removes
/// U+0085 and omits BOM, so callers spell this set out rather than using
/// str::trim.
pub(crate) fn is_js_whitespace(c: char) -> bool {
    matches!(c, '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

pub(crate) fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

pub fn normalize_profile_name(value: &Value) -> Option<String> {
    value.as_str()
        .map(js_trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

pub fn normalize_profile_gpu_label(value: &Value) -> Option<String> {
    value.as_str()
        .filter(|name| name.encode_utf16().count() <= 256)
        .map(js_trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

/// The persisted active-profile map uses last-wins object construction for
/// duplicate IDs. Tray and apply paths use this same canonical row.
pub fn profile_by_id<'a>(profiles: &'a [Value], profile_id: &str) -> Option<&'a Value> {
    if !is_valid_profile_id(profile_id) { return None; }
    profiles.iter().rev()
        .find(|profile| profile.get("id").and_then(Value::as_str) == Some(profile_id))
}

pub fn normalize_active_profile_ids(value: &Value) -> Value {
    let mut out=Map::new();
    if let Some(map)=value.as_object() {
        for (key,id) in js_entries(map) {
            if key == "__proto__" { continue; }
            if normalize_profile_gpu_key(&json!(key)).is_some()
                && normalize_profile_id(id).is_some() { out.insert(key.clone(),id.clone()); }
        }
    }
    Value::Object(out)
}

/// Update the persisted active-profile state after a successful tray apply.
/// The resolved physical GPU key owns the new mapping; all other valid GPU
/// mappings are retained, matching the Profiles page's load behavior.
pub fn active_profile_settings_patch(settings: &Value, profile_id: &str, device_key: &str) -> Option<Value> {
    if !is_valid_profile_id(profile_id) { return None; }
    let device_key = normalize_profile_gpu_key(&json!(device_key))?;
    let mut active = normalize_active_profile_ids(
        settings.get("activeProfileIds").unwrap_or(&Value::Null),
    ).as_object().cloned()?;
    active.insert(device_key, json!(profile_id));
    Some(json!({
        "activeProfileIds": active,
        "activeProfileId": profile_id,
    }))
}

pub fn normalize_oc_modes(value: &Value) -> Value {
    let mut out=Map::new();
    if let Some(map)=value.as_object() {
        for (key,mode) in js_entries(map) {
            if key == "__proto__" { continue; }
            if normalize_profile_gpu_key(&json!(key)).is_some()
                && matches!(mode.as_str(),Some("stock" | "advanced")) { out.insert(key.clone(),mode.clone()); }
        }
    }
    Value::Object(out)
}

pub fn active_profile_entries(settings: &Value, profiles: &[Value]) -> Vec<Value> {
    let mut out=Vec::new(); let mut seen=HashSet::new(); let mut seen_keys=HashSet::new();
    let active=normalize_active_profile_ids(settings.get("activeProfileIds").unwrap_or(&Value::Null));
    for (device_key,profile_id) in js_entries(active.as_object().expect("normalized object")) {
        let id=profile_id.as_str().expect("normalized id");
        let Some(profile)=profile_by_id(profiles, id) else { continue; };
        if seen.contains(id) { continue; }
        let profile_key=normalize_profile_gpu_key(profile.get("deviceKey").unwrap_or(&Value::Null));
        if profile_key.as_ref().is_some_and(|key|key != device_key) { continue; }
        let effective=profile_key.unwrap_or_else(||device_key.clone());
        if seen_keys.contains(&effective) { continue; }
        seen.insert(id.to_owned()); seen_keys.insert(effective.clone());
        out.push(json!({"profileId":id,"deviceKey":effective,"profile":profile}));
    }
    let legacy_id=settings.get("activeProfileId").and_then(Value::as_str).filter(|id|is_valid_profile_id(id));
    if let Some((id,profile))=legacy_id.and_then(|id|profile_by_id(profiles,id).map(|profile|(id,profile))) {
        if !seen.contains(id) {
            let key=normalize_profile_gpu_key(profile.get("deviceKey").unwrap_or(&Value::Null));
            if key.as_ref().is_some_and(|k|seen_keys.contains(k)) { return out; }
            out.push(json!({"profileId":id,"deviceKey":key,"profile":profile}));
        }
    }
    out
}

/// Build the host tray's one-profile apply entry without requiring the profile
/// to already be active. A profile's bound GPU wins; legacy profiles retain
/// the current persisted target just like renderer applies do.
pub fn profile_apply_entry(settings: &Value, profiles: &[Value], profile_id: &str) -> Option<Value> {
    let profile = profile_by_id(profiles, profile_id)?;
    let profile_key = normalize_profile_gpu_key(profile.get("deviceKey").unwrap_or(&Value::Null));
    let device_key = profile_key.or_else(|| {
        normalize_profile_gpu_key(settings.get("deviceKey").unwrap_or(&Value::Null))
    });
    Some(json!({"profileId":profile_id,"deviceKey":device_key,"profile":profile}))
}

fn profiles_of(data: Option<&Value>) -> Result<Vec<Value>,String> {
    match data {
        None => Ok(Vec::new()),
        Some(data) => data.get("profiles").and_then(Value::as_array).cloned()
            .ok_or_else(||"profiles.json is missing the \"profiles\" array".into()),
    }
}

fn normalize_saved_profile(incoming: &Map<String,Value>, existing: Option<&Value>) -> Value {
    let mut normalized=incoming.clone();
    normalized.insert("schemaVersion".into(),json!(SCHEMA_VERSION));
    for (field,label) in [("deviceKey",false),("deviceName",true)] {
        let prior=existing.and_then(|profile|profile.get(field));
        if incoming.contains_key(field) || prior.is_some() {
            let value=incoming.get(field).filter(|value|!value.is_null()).or(prior).unwrap_or(&Value::Null);
            let value=if label {normalize_profile_gpu_label(value)} else {normalize_profile_gpu_key(value)};
            normalized.insert(field.into(),value.map(Value::String).unwrap_or(Value::Null));
        }
    }
    Value::Object(normalized)
}

pub struct ProfileStore { store:Arc<SchemaStore> }

impl ProfileStore {
    pub fn new(store:Arc<SchemaStore>) -> Self { Self { store } }

    pub fn load_profiles(&self) -> Result<Vec<Value>,String> {
        profiles_of(self.store.load(StoreFile::Profiles)?.as_ref())
    }

    pub fn save_profiles(&self,profiles:&[Value]) -> Result<(),String> {
        self.store.save(StoreFile::Profiles,&json!({"schemaVersion":SCHEMA_VERSION,"profiles":profiles}))?;
        Ok(())
    }

    pub fn save_profile(&self,profile:&Value) -> Result<(),String> {
        let incoming=profile.as_object().ok_or("Profile must be an object")?;
        self.store.transaction(StoreFile::Profiles,|current| {
            let mut profiles=profiles_of(current.as_ref())?;
            if profiles.iter().any(Value::is_null) { return Err("Cannot read the id of a null profile".into()); }
            let index=profiles.iter().position(|p|p.get("id") == profile.get("id"));
            let existing=index.map(|i|&profiles[i]);
            // Like {...profile}, preserve every incoming extension field. Only
            // the durable GPU identity/name fall back to the previous profile.
            let normalized=normalize_saved_profile(incoming,existing);
            if let Some(index)=index { profiles[index]=normalized; }
            else { profiles.push(normalized); }
            Ok(json!({"schemaVersion":SCHEMA_VERSION,"profiles":profiles}))
        })?;
        Ok(())
    }

    /// Replace the canonical (last-wins) profile only if it still exists.
    /// Tray GPU-key canonicalization uses this so a concurrent delete cannot
    /// turn a stale read into an upsert that resurrects the profile.
    pub fn update_existing_profile(&self, id:&str, profile:&Value) -> Result<(),String> {
        const NO_UPDATE:&str="profile-store:no-update";
        let incoming=profile.as_object().ok_or("Profile must be an object")?;
        if incoming.get("id").and_then(Value::as_str) != Some(id) {
            return Err("Profile update id does not match the requested id".into());
        }
        match self.store.transaction(StoreFile::Profiles,|current| {
            let mut profiles=profiles_of(current.as_ref())?;
            if profiles.iter().any(Value::is_null) { return Err("Cannot read the id of a null profile".into()); }
            let index=profiles.iter().rposition(|p|p.get("id").and_then(Value::as_str)==Some(id))
                .ok_or_else(||format!("saved profile '{id}' is no longer available"))?;
            let normalized=normalize_saved_profile(incoming,Some(&profiles[index]));
            if profiles[index] == normalized { return Err(NO_UPDATE.into()); }
            profiles[index]=normalized;
            Ok(json!({"schemaVersion":SCHEMA_VERSION,"profiles":profiles}))
        }) {
            Ok(_) => Ok(()),
            Err(error) if error == NO_UPDATE => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Update only `settings` when the exact opened row and owner are still
    /// current. The compare and replacement share one profiles.json
    /// transaction, so stale editor drafts cannot overwrite or resurrect a
    /// deleted row. Profile metadata is deliberately copied byte-for-value.
    pub fn update_profile_settings_if_unchanged(
        &self,
        id:&str,
        device_key:&str,
        expected:&Value,
        settings:&Value,
    ) -> Result<&'static str,String> {
        const NO_UPDATE:&str="profile-store:no-update";
        if !is_valid_profile_id(id) { return Err("Profile id is invalid".into()); }
        if device_key.trim().is_empty() { return Err("Profile GPU key is invalid".into()); }
        let mut conflict="updated";
        match self.store.transaction(StoreFile::Profiles,|current| {
            let mut profiles=profiles_of(current.as_ref())?;
            if profiles.iter().any(Value::is_null) { return Err("Cannot read the id of a null profile".into()); }
            let indices:Vec<usize>=profiles.iter().enumerate()
                .filter_map(|(index,profile)|(profile.get("id").and_then(Value::as_str)==Some(id)).then_some(index))
                .collect();
            if indices.is_empty() {
                conflict="not-found";
                return Err(NO_UPDATE.into());
            }
            if indices.len()!=1 {
                conflict="ambiguous";
                return Err(NO_UPDATE.into());
            }
            let index=indices[0];
            let current_profile=&profiles[index];
            if current_profile.get("deviceKey").and_then(Value::as_str)!=Some(device_key)
                || expected.get("deviceKey").and_then(Value::as_str)!=Some(device_key)
            {
                conflict="owner-mismatch";
                return Err(NO_UPDATE.into());
            }
            if current_profile!=expected {
                conflict="stale";
                return Err(NO_UPDATE.into());
            }
            if !settings.is_object() { return Err("Profile tuning settings must be an object".into()); }
            if current_profile.get("settings")
                .is_some_and(|value|!value.is_null()&&!value.is_object())
            {
                return Err("Saved profile settings are not an object and cannot be edited safely".into());
            }
            let mut updated=current_profile.as_object().cloned()
                .ok_or("Saved profile is not an object")?;
            let mut merged_settings=current_profile.get("settings").and_then(Value::as_object)
                .cloned().unwrap_or_default();
            for key in [
                "powerLimitW","gpuVoltOffsetV","gpuFreqOffsetMhz","tempLimitC",
                "vramFreqOffsetGts","vramVoltOffsetV","gpuLock","fanMode","fanCurve","fixedFanPct",
            ] {
                merged_settings.remove(key);
            }
            for (key,value) in settings.as_object().expect("checked object") {
                if !["vfCurve","vfCurveResetToDefault","vfCurveProfileStock","vfCurveBaseline","vfCurveStockReference"].contains(&key.as_str()) {
                    merged_settings.insert(key.clone(),value.clone());
                }
            }
            updated.insert("settings".into(),Value::Object(merged_settings));
            let updated=Value::Object(updated);
            if updated==*current_profile { return Err(NO_UPDATE.into()); }
            profiles[index]=updated;
            Ok(json!({"schemaVersion":SCHEMA_VERSION,"profiles":profiles}))
        }) {
            Ok(_) => Ok("updated"),
            Err(error) if error==NO_UPDATE => Ok(conflict),
            Err(error) => Err(error),
        }
    }

    /// Update only the current canonical row's physical GPU key. Keeping this
    /// field-level mutation inside the profile transaction prevents tray
    /// canonicalization from publishing a stale full-profile snapshot.
    pub fn update_existing_profile_device_key(&self, id:&str, device_key:&str) -> Result<(),String> {
        self.update_existing_profile_device_key_and_get_previous(id, device_key).map(|_| ())
    }

    /// Canonicalize the current row's physical GPU key and return the exact
    /// prior field value (or `None` if it was absent). The result is captured
    /// inside the same profile transaction as the update for safe compensation.
    pub fn update_existing_profile_device_key_and_get_previous(
        &self,
        id:&str,
        device_key:&str,
    ) -> Result<Option<Value>,String> {
        const NO_UPDATE:&str="profile-store:no-update";
        if !is_valid_profile_id(id) { return Err("Profile id is invalid".into()); }
        let device_key=normalize_profile_gpu_key(&json!(device_key))
            .ok_or("Profile GPU key is invalid")?;
        let mut previous = None;
        match self.store.transaction(StoreFile::Profiles,|current| {
            let mut profiles=profiles_of(current.as_ref())?;
            if profiles.iter().any(Value::is_null) { return Err("Cannot read the id of a null profile".into()); }
            let index=profiles.iter().rposition(|profile|profile.get("id").and_then(Value::as_str)==Some(id))
                .ok_or_else(||format!("saved profile '{id}' is no longer available"))?;
            let mut canonical=profiles[index].as_object().cloned()
                .ok_or("Saved profile is not an object")?;
            previous = canonical.get("deviceKey").cloned();
            if previous.as_ref().and_then(Value::as_str)==Some(device_key.as_str()) {
                return Err(NO_UPDATE.into());
            }
            canonical.insert("deviceKey".into(),json!(device_key));
            profiles[index]=Value::Object(canonical);
            Ok(json!({"schemaVersion":SCHEMA_VERSION,"profiles":profiles}))
        }) {
            Ok(_) => Ok(previous),
            Err(error) if error==NO_UPDATE => Ok(previous),
            Err(error) => Err(error),
        }
    }

    /// Restore only the canonical row's device key, and only if it still has
    /// the value written by the caller. Other profile edits are retained and a
    /// concurrent delete is never turned into an upsert.
    pub fn restore_existing_profile_device_key_if_current(
        &self,
        id:&str,
        expected_current:&str,
        previous:Option<&Value>,
    ) -> Result<bool,String> {
        const NO_UPDATE:&str="profile-store:no-update";
        if !is_valid_profile_id(id) { return Err("Profile id is invalid".into()); }
        let expected_current=normalize_profile_gpu_key(&json!(expected_current))
            .ok_or("Profile GPU key is invalid")?;
        let mut restored = false;
        match self.store.transaction(StoreFile::Profiles,|current| {
            let mut profiles=profiles_of(current.as_ref())?;
            if profiles.iter().any(Value::is_null) { return Err("Cannot read the id of a null profile".into()); }
            let Some(index)=profiles.iter().rposition(|profile|profile.get("id").and_then(Value::as_str)==Some(id))
                else { return Err(NO_UPDATE.into()); };
            if profiles[index].get("deviceKey").and_then(Value::as_str)!=Some(expected_current.as_str()) {
                return Err(NO_UPDATE.into());
            }
            let mut canonical=profiles[index].as_object().cloned()
                .ok_or("Saved profile is not an object")?;
            match previous {
                Some(value) => { canonical.insert("deviceKey".into(),value.clone()); }
                None => { canonical.remove("deviceKey"); }
            }
            if canonical.get("deviceKey") == profiles[index].get("deviceKey") {
                return Err(NO_UPDATE.into());
            }
            profiles[index]=Value::Object(canonical);
            restored = true;
            Ok(json!({"schemaVersion":SCHEMA_VERSION,"profiles":profiles}))
        }) {
            Ok(_) => Ok(restored),
            Err(error) if error==NO_UPDATE => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub fn delete_profile(&self,id:&str) -> Result<bool,String> {
        // Preserve JS loadProfiles' one-time migration even on a missing-id no-op.
        self.load_profiles()?;
        const NO_CHANGE:&str="profile-store:no-profile-deleted";
        match self.store.transaction(StoreFile::Profiles,|current| {
            let profiles=profiles_of(current.as_ref())?;
            if profiles.iter().any(Value::is_null) { return Err("Cannot read the id of a null profile".into()); }
            let next:Vec<_>=profiles.iter().filter(|p|p.get("id").and_then(Value::as_str) != Some(id)).cloned().collect();
            if next.len() == profiles.len() { return Err(NO_CHANGE.into()); }
            Ok(json!({"schemaVersion":SCHEMA_VERSION,"profiles":next}))
        }) {
            Ok(_)=>Ok(true), Err(e) if e == NO_CHANGE=>Ok(false), Err(e)=>Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs,path::PathBuf};
    struct Temp(PathBuf);
    impl Temp {
        fn new()->Self {
            let path=std::env::temp_dir().join(format!("arc-profile-test-{:032x}",rand::random::<u128>()));
            fs::create_dir(&path).unwrap(); Self(path)
        }
        fn store(&self)->ProfileStore { ProfileStore::new(Arc::new(SchemaStore::new(self.0.clone()).unwrap())) }
    }
    impl Drop for Temp { fn drop(&mut self) {let _=fs::remove_dir_all(&self.0);} }

    #[test]
    fn identity_normalization_matches_js_length_trim_and_null_semantics() {
        assert_eq!(normalize_profile_gpu_key(&json!(" ")),Some(" ".into()));
        assert_eq!(normalize_profile_gpu_label(&json!("\u{feff} GPU A \u{00a0}")),Some("GPU A".into()));
        assert_eq!(normalize_profile_gpu_label(&json!("\u{0085}")),Some("\u{0085}".into()));
        assert!(normalize_profile_gpu_key(&json!("😀".repeat(129))).is_none());
        assert!(normalize_profile_gpu_label(&json!(" ".repeat(257)+"x")).is_none());
        for value in [Value::Null,json!(0),json!(""),json!([])] { assert!(normalize_profile_gpu_key(&value).is_none()); }
        assert_eq!(normalize_active_profile_ids(&json!({"gpu-a":"p1","":"p2","gpu-b":"","gpu-c":true})),json!({"gpu-a":"p1"}));
        assert_eq!(normalize_oc_modes(&json!({"gpu-a":"stock","gpu-b":"advanced","gpu-c":"bad","":"stock"})),json!({"gpu-a":"stock","gpu-b":"advanced"}));
        let malformed:Value=serde_json::from_str(r#"{"__proto__":"p1"}"#).unwrap();
        assert_eq!(normalize_active_profile_ids(&malformed),json!({}));
        assert!(active_profile_entries(&json!({"activeProfileIds":malformed}), &[json!({"id":"p1"})]).is_empty());
        let malformed:Value=serde_json::from_str(r#"{"__proto__":"advanced"}"#).unwrap();
        assert_eq!(normalize_oc_modes(&malformed),json!({}));
    }

    #[test]
    fn tray_profile_identity_uses_one_utf16_and_javascript_whitespace_contract() {
        assert!(is_valid_profile_id(&"😀".repeat(128)));
        assert!(!is_valid_profile_id(&"😀".repeat(129)));
        assert!(!is_valid_profile_id("profile\u{00a0}id"));
        assert!(is_valid_profile_id("\u{0085}profile"));
        assert_eq!(normalize_profile_name(&json!("\u{0085}")), Some("\u{0085}".into()));
        assert_eq!(normalize_profile_name(&json!(" \u{0085} ")), Some("\u{0085}".into()));
        assert_eq!(normalize_profile_name(&json!("\u{feff} \u{00a0}")), None);

        let settings = json!({"activeProfileIds":{"gpu-a":"p-a"}});
        assert!(active_profile_settings_patch(&settings, &"😀".repeat(129), "gpu-b").is_none());
    }

    #[test]
    fn profiles_round_trip_unknown_fields_and_per_gpu_identity_without_mutation() {
        let temp=Temp::new(); let store=temp.store();
        assert_eq!(store.load_profiles().unwrap(),Vec::<Value>::new());
        let original=json!({"id":"p1","deviceKey":"gpu-a","deviceName":" GPU A ","extension":{"x":1},"settings":{"powerLimitW":200}});
        store.save_profile(&original).unwrap();
        store.save_profile(&json!({"id":"p2","deviceKey":"gpu-b","deviceName":"GPU B"})).unwrap();
        assert!(original.get("schemaVersion").is_none());
        let profiles=store.load_profiles().unwrap();
        assert_eq!(profiles.len(),2);
        assert_eq!(profiles[0]["extension"],json!({"x":1}));
        assert_eq!(profiles[0]["schemaVersion"],json!(3));
        assert_eq!(profiles[0]["deviceName"],json!("GPU A"));
        assert_eq!(profiles[1]["deviceKey"],json!("gpu-b"));
    }

    #[test]
    fn update_nullish_identity_falls_back_but_invalid_explicit_identity_becomes_null() {
        let temp=Temp::new(); let store=temp.store();
        store.save_profile(&json!({"id":"p1","deviceKey":"gpu-a","deviceName":"GPU A","old":true})).unwrap();
        store.save_profile(&json!({"id":"p1","deviceKey":null,"new":7})).unwrap();
        let updated=store.load_profiles().unwrap().remove(0);
        assert_eq!(updated,json!({"id":"p1","deviceKey":"gpu-a","deviceName":"GPU A","new":7,"schemaVersion":3}));
        store.save_profile(&json!({"id":"p1","deviceKey":"","deviceName":false})).unwrap();
        let updated=store.load_profiles().unwrap().remove(0);
        assert_eq!(updated["deviceKey"],Value::Null); assert_eq!(updated["deviceName"],Value::Null);
        store.save_profile(&json!({"id":"legacy"})).unwrap();
        let legacy=store.load_profiles().unwrap().remove(1);
        assert!(legacy.get("deviceKey").is_none()); assert!(legacy.get("deviceName").is_none());
    }

    #[test]
    fn delete_missing_does_not_create_file_and_delete_removes_all_duplicate_ids() {
        let temp=Temp::new(); let store=temp.store();
        assert!(!store.delete_profile("missing").unwrap());
        assert!(!temp.0.join("profiles.json").exists());
        store.save_profiles(&[json!({"id":"p1"}),json!({"id":"p2"}),json!({"id":"p1"})]).unwrap();
        let before=fs::read(temp.0.join("profiles.json")).unwrap();
        assert!(!store.delete_profile("missing").unwrap());
        assert_eq!(fs::read(temp.0.join("profiles.json")).unwrap(),before);
        assert!(store.delete_profile("p1").unwrap());
        assert_eq!(store.load_profiles().unwrap(),vec![json!({"id":"p2"})]);
    }

    #[test]
    fn update_existing_profile_aborts_after_delete_without_resurrecting_it() {
        let temp = Temp::new();
        let store = temp.store();
        store.save_profile(&json!({"id":"p1","deviceKey":"gpu-a","settings":{}})).unwrap();
        assert!(store.delete_profile("p1").unwrap());
        assert!(store.update_existing_profile("p1", &json!({
            "id":"p1","deviceKey":"gpu-b","settings":{}
        })).is_err());
        assert!(store.load_profiles().unwrap().is_empty());
    }

    #[test]
    fn editor_update_preserves_profile_metadata_and_rejects_stale_deleted_or_wrong_owner_rows() {
        let temp = Temp::new();
        let store = temp.store();
        let original = json!({
            "id":"p1","name":"Profile","createdAt":"created","schemaVersion":7,
            "deviceKey":"gpu-a","deviceName":"B580","ocOnBoot":true,
            "extension":{"preserve":true},"settings":{"powerLimitW":180,"futureSetting":{"x":1}}
        });
        store.save_profile(&original).unwrap();
        let expected = store.load_profiles().unwrap().remove(0);
        let requested = json!({"powerLimitW":210,"vfCurveProfileStock":true});
        assert_eq!(
            store.update_profile_settings_if_unchanged("p1", "gpu-a", &expected, &requested).unwrap(),
            "updated"
        );
        let updated = store.load_profiles().unwrap().remove(0);
        assert_eq!(updated["id"], original["id"]);
        assert_eq!(updated["name"], original["name"]);
        assert_eq!(updated["createdAt"], original["createdAt"]);
        assert_eq!(updated["schemaVersion"], expected["schemaVersion"]);
        assert_eq!(updated["deviceKey"], original["deviceKey"]);
        assert_eq!(updated["deviceName"], original["deviceName"]);
        assert_eq!(updated["ocOnBoot"], original["ocOnBoot"]);
        assert_eq!(updated["extension"], original["extension"]);
        assert_eq!(updated["settings"]["futureSetting"], original["settings"]["futureSetting"]);
        assert_eq!(updated["settings"]["powerLimitW"], 210);

        assert_eq!(
            store.update_profile_settings_if_unchanged("p1", "gpu-a", &expected, &json!({"powerLimitW":220})).unwrap(),
            "stale"
        );
        assert_eq!(
            store.update_profile_settings_if_unchanged("p1", "gpu-b", &updated, &json!({"powerLimitW":220})).unwrap(),
            "owner-mismatch"
        );
        assert!(store.delete_profile("p1").unwrap());
        assert_eq!(
            store.update_profile_settings_if_unchanged("p1", "gpu-a", &updated, &json!({"powerLimitW":220})).unwrap(),
            "not-found"
        );
        assert!(store.load_profiles().unwrap().is_empty());
    }

    #[test]
    fn tray_gpu_key_canonicalization_preserves_concurrent_profile_edits() {
        let temp = Temp::new();
        let store = temp.store();
        store.save_profile(&json!({
            "id":"p1","name":"Original","deviceKey":"gpu-old",
            "settings":{"powerLimitW":180}
        })).unwrap();
        let stale = store.load_profiles().unwrap().remove(0);

        store.save_profile(&json!({
            "id":"p1","name":"Renamed concurrently","deviceKey":"gpu-old",
            "settings":{"powerLimitW":220}
        })).unwrap();
        let _stale_full_profile = stale;
        store.update_existing_profile_device_key("p1", "gpu-current").unwrap();

        let current = store.load_profiles().unwrap().remove(0);
        assert_eq!(current["deviceKey"], "gpu-current");
        assert_eq!(current["name"], "Renamed concurrently");
        assert_eq!(current["settings"]["powerLimitW"], 220);
        assert!(store.delete_profile("p1").unwrap());
        assert!(store.update_existing_profile_device_key("p1", "gpu-current").is_err());
    }

    #[test]
    fn profile_key_compensation_is_field_only_and_does_not_resurrect_deletes() {
        let temp = Temp::new();
        let store = temp.store();
        store.save_profile(&json!({
            "id":"p1","name":"Original","deviceKey":"gpu-old",
            "settings":{"powerLimitW":180}
        })).unwrap();
        let previous = store.update_existing_profile_device_key_and_get_previous(
            "p1", "gpu-new",
        ).unwrap();
        assert_eq!(previous, Some(json!("gpu-old")));

        // A concurrent non-key edit remains intact when the failed activation
        // compensates only its own key field.
        store.save_profile(&json!({
            "id":"p1","name":"Renamed concurrently","deviceKey":"gpu-new",
            "settings":{"powerLimitW":220}
        })).unwrap();
        assert!(store.restore_existing_profile_device_key_if_current(
            "p1", "gpu-new", previous.as_ref(),
        ).unwrap());
        let restored = store.load_profiles().unwrap().remove(0);
        assert_eq!(restored["deviceKey"], "gpu-old");
        assert_eq!(restored["name"], "Renamed concurrently");
        assert_eq!(restored["settings"]["powerLimitW"], 220);

        let previous = store.update_existing_profile_device_key_and_get_previous(
            "p1", "gpu-new",
        ).unwrap();
        assert!(store.delete_profile("p1").unwrap());
        assert!(!store.restore_existing_profile_device_key_if_current(
            "p1", "gpu-new", previous.as_ref(),
        ).unwrap());
        assert!(store.load_profiles().unwrap().is_empty());
    }

    #[test]
    fn corrupt_newer_and_missing_array_are_refused_without_overwrite() {
        let temp=Temp::new(); let store=temp.store(); let path=temp.0.join("profiles.json");
        for bytes in [b"corrupt".as_slice(),br#"{"schemaVersion":4,"profiles":[]}"#.as_slice(),br#"{"schemaVersion":3,"profiles":{}}"#.as_slice()] {
            fs::write(&path,bytes).unwrap();
            assert!(store.load_profiles().is_err());
            assert!(store.save_profile(&json!({"id":"p"})).is_err());
            assert!(store.delete_profile("p").is_err());
            assert_eq!(fs::read(&path).unwrap(),bytes);
        }
    }

    #[test]
    fn active_profiles_keep_physical_targets_skip_mismatches_and_deduplicate() {
        let profiles=vec![json!({"id":"a","deviceKey":"gpu-a"}),json!({"id":"b","deviceKey":"gpu-b"}),json!({"id":"legacy"}),json!({"id":"same","deviceKey":"gpu-a"})];
        let settings=json!({"activeProfileIds":{"gpu-a":"a","gpu-b":"b","gpu-wrong":"a","gpu-z":"legacy"},"activeProfileId":"same"});
        let entries=active_profile_entries(&settings,&profiles);
        assert_eq!(entries.iter().map(|v|v["profileId"].as_str().unwrap()).collect::<Vec<_>>(),vec!["a","b","legacy"]);
        assert_eq!(entries[2]["deviceKey"],json!("gpu-z"));
        assert!(active_profile_entries(&json!({"activeProfileIds":{"gpu-x":"a"}}),&profiles).is_empty());
        assert_eq!(active_profile_entries(&json!({"activeProfileId":"legacy"}),&profiles)[0]["deviceKey"],Value::Null);
        let duplicate=vec![json!({"id":"a","deviceKey":"wrong"}),json!({"id":"a","deviceKey":"gpu-a","latest":true})];
        assert_eq!(active_profile_entries(&json!({"activeProfileId":"a"}),&duplicate)[0]["profile"]["latest"],json!(true));
    }

    #[test]
    fn selected_profile_apply_does_not_require_active_status_and_keeps_physical_target() {
        let profiles = vec![
            json!({"id":"bound","deviceKey":"gpu-profile","settings":{"powerLimitW":200}}),
            json!({"id":"legacy","settings":{"powerLimitW":190}}),
        ];
        let settings = json!({"deviceKey":"gpu-current","activeProfileId":"other"});
        let bound = profile_apply_entry(&settings, &profiles, "bound").unwrap();
        assert_eq!(bound["deviceKey"], "gpu-profile");
        assert_eq!(bound["profile"]["id"], "bound");
        let legacy = profile_apply_entry(&settings, &profiles, "legacy").unwrap();
        assert_eq!(legacy["deviceKey"], "gpu-current");
        assert!(profile_apply_entry(&settings, &profiles, "missing").is_none());
        assert!(profile_apply_entry(&settings, &profiles, "").is_none());
        assert_eq!(profile_apply_entry(&json!({}), &profiles, "legacy").unwrap()["deviceKey"], Value::Null);
    }

    #[test]
    fn selected_profile_resolution_uses_last_duplicate_after_candidate_validation() {
        let profiles = vec![
            json!({"id":"duplicate","deviceKey":"gpu-a","name":"Invalid first","settings":null}),
            json!({"id":"duplicate","deviceKey":"gpu-a","name":"Earlier valid","settings":{"powerLimitW":180}}),
            json!({"id":"duplicate","deviceKey":"gpu-b","name":"Canonical last","settings":{"powerLimitW":220}}),
        ];
        let entry = profile_apply_entry(&json!({"deviceKey":"gpu-a"}), &profiles, "duplicate").unwrap();
        assert_eq!(entry["deviceKey"], "gpu-b");
        assert_eq!(entry["profile"]["name"], "Canonical last");
        assert_eq!(entry["profile"]["settings"]["powerLimitW"], 220);
    }

    #[test]
    fn tray_activation_patch_updates_resolved_gpu_and_preserves_other_active_profiles() {
        let settings = json!({
            "activeProfileIds":{"gpu-a":"p-a","gpu-b":"p-old","invalid":""},
            "activeProfileId":"p-old"
        });
        assert_eq!(
            active_profile_settings_patch(&settings, "p-new", "gpu-b"),
            Some(json!({
                "activeProfileIds":{"gpu-a":"p-a","gpu-b":"p-new"},
                "activeProfileId":"p-new"
            }))
        );
        assert_eq!(active_profile_settings_patch(&settings, "p-new", ""), None);
        assert_eq!(active_profile_settings_patch(&settings, "", "gpu-b"), None);
    }

    #[test]
    fn active_map_uses_js_numeric_keys_then_insertion_order_for_legacy_claims() {
        // serde_json's preserve_order feature is required to retain this source order.
        let settings:Value=serde_json::from_str(r#"{"activeProfileIds":{"z":"legacy","a":"legacy","10":"ten","2":"two"}}"#).unwrap();
        let profiles=vec![json!({"id":"legacy"}),json!({"id":"ten"}),json!({"id":"two"})];
        let entries=active_profile_entries(&settings,&profiles);
        assert_eq!(entries.iter().map(|v|v["deviceKey"].as_str().unwrap()).collect::<Vec<_>>(),vec!["2","10","z"]);
    }
}
