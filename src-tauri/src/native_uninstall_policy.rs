//! Pure uninstall-scope policy.
//!
//! Nothing here touches the filesystem or the registry: callers pass the
//! entries and values they observed, so every delete/keep decision is testable
//! without generating or running a removal script. `plan_profile_cleanup` is
//! the only cleanup authority: the standard NSIS setup consumes
//! `PROTECTED_PROFILE_CHILDREN` through `scripts/build-nsis-setup.mjs` and asks
//! the installed app for the delete/keep decision through
//! `native_uninstall_policy_cli` (`--plan-profile-cleanup`), which observes the
//! profile and calls this function. The remaining pure helpers keep the retired
//! Rust executor's decisions documented and testable.

use std::{collections::HashSet, path::Path};

/// Registry subkey (under `...\CurrentVersion\Uninstall`) owned by this product.
pub(crate) const PRODUCT: &str = "Arc Power";

/// Publisher the shipped per-machine setup writes into the uninstall
/// registration. The live write is the `WriteRegStr ... "Publisher"` line in
/// `build/setup.nsi`; `native_installer.rs` is a build-time shim, not the
/// writer.
pub(crate) const PUBLISHER: &str = "Arc Power ~ Yams";

/// Publishers older Arc Power installs wrote. Ownership has to accept these
/// as well as `PUBLISHER`: renaming the brand alone would silently stop every
/// registration at or below 1.4.0 from being recognised as ours.
pub(crate) const LEGACY_PUBLISHERS: [&str; 1] = ["R.ID"];

/// Direct children of `%APPDATA%\ArcPower` that removal must never delete.
///
/// This mirrors `lifecycle::prepare_arc_power_data_reset_plan`:
/// `recording.json` indexes clips and markers and holds the recording output
/// location, `runtime-version.json` is the update handshake, and
/// `TuningQuarantine` is the GPU boot-session safety gate rather than
/// removable clutter. The user's recording output folder is never consulted
/// here; it lives outside the profile and is never a removal target.
pub(crate) const PROTECTED_PROFILE_CHILDREN: [&str; 3] =
    ["recording.json", "runtime-version.json", "TuningQuarantine"];

/// What a direct profile child actually is, as observed by the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProfileChildKind {
    File,
    Directory,
    /// Any reparse point: symlink, junction or other attributed entry.
    ReparsePoint,
    /// Sockets, devices and anything else without plain file semantics.
    Other,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ProfileCleanupPlan {
    /// Direct profile children the executor may remove.
    pub(crate) remove: Vec<String>,
    /// Protected children that exist today. The executor must leave them in
    /// place and verifies that they survived.
    pub(crate) keep: Vec<String>,
}

/// True for every name removal must never delete. Case-insensitive because the
/// profile directory lives on a case-insensitive filesystem.
pub(crate) fn is_protected_profile_child(name: &str) -> bool {
    PROTECTED_PROFILE_CHILDREN.iter().any(|protected| name.eq_ignore_ascii_case(protected))
}

/// A name must be one plain component that maps back to the same directory
/// entry when it is joined to the profile root. Trailing dots or spaces are
/// refused because Windows can resolve them to a different entry.
fn is_plain_child_name(name: &str) -> bool {
    if name.is_empty() || name.ends_with('.') || name.ends_with(' ') || name.chars().any(char::is_control) {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(std::path::Component::Normal(_))) && components.next().is_none()
}

/// What removal knows about the recording output folder configured in
/// `recording.json`.
///
/// The profile child named by removal must never be a folder the user selected
/// for recordings. `recording.json` is user-writable, so its configured value
/// is treated as data to validate, not as authorization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RecordingOutputStatus {
    /// No `recording.json`, or it configures no output folder.
    Unset,
    /// The configured value. The policy decides whether it is safe.
    Configured(String),
    /// `recording.json` exists but could not be read or understood.
    Unreadable,
}

/// Read the configured recording output location out of `recording.json`
/// bytes. Malformed JSON, a missing location and an empty location all refuse
/// because removal cannot then prove that no profile child is the user's
/// recording folder.
pub(crate) fn recording_output_from_json(raw: &[u8]) -> RecordingOutputStatus {
    let Ok(text) = std::str::from_utf8(raw) else { return RecordingOutputStatus::Unreadable };
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else { return RecordingOutputStatus::Unreadable };
    value.get("settings")
        .and_then(|settings| settings.get("location"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|location| !location.is_empty())
        .map(|location| RecordingOutputStatus::Configured(location.to_owned()))
        .unwrap_or(RecordingOutputStatus::Unreadable)
}

/// Normalise an absolute path for comparison without touching the filesystem.
///
/// Component-wise comparison avoids the prefix/sibling weakness of a string
/// `starts_with`, strips the verbatim-path prefix marker so both spellings
/// compare equal, and lowercases because the profile lives on a
/// case-insensitive volume. Trailing dots and spaces are refused because
/// Windows can resolve them to a different entry, and so is a component
/// containing `~`: that is the 8.3 short-name spelling, which can name the
/// profile (or a child of it) while looking nothing like it, so such a value is
/// never proof that the recordings folder is elsewhere.
fn normalized_absolute_path(value: &str) -> Option<String> {
    let path = Path::new(value.trim());
    if !path.is_absolute() { return None; }
    let mut parts: Vec<String> = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(prefix) => {
                let text = prefix.as_os_str().to_string_lossy().to_ascii_lowercase();
                let text = match text.strip_prefix(r"\\?\unc\") {
                    Some(rest) => format!(r"\\{rest}"),
                    None => text.trim_start_matches(r"\\?\").to_owned(),
                };
                parts.push(text);
            }
            std::path::Component::RootDir => {}
            std::path::Component::Normal(name) => {
                let name = name.to_string_lossy().to_ascii_lowercase();
                if name.is_empty() || name.ends_with('.') || name.ends_with(' ')
                    || name.contains('~') || name.chars().any(char::is_control) {
                    return None;
                }
                parts.push(name);
            }
            _ => return None,
        }
    }
    if parts.is_empty() { None } else { Some(parts.join("\\")) }
}

fn is_same_or_child(path: &str, root: &str) -> bool {
    path == root || path.strip_prefix(root).is_some_and(|rest| rest.starts_with('\\'))
}

/// Decide which direct profile children removal may delete.
///
/// Only plain files and directories are removable; a reparse point or a
/// special entry blocks the whole plan so removal fails closed instead of
/// leaving an unchecked link behind. Protected children are always kept, even
/// when they are links, because removal never touches them.
///
/// The configured recording output folder is resolved first. When it is
/// unreadable or resolves to the profile root or any child of it, the whole
/// uninstall is refused: deleting a folder the user chose for recordings is
/// exactly the case this policy must never guess at.
pub(crate) fn plan_profile_cleanup(
    profile_root: &Path,
    recording_output: RecordingOutputStatus,
    entries: &[(&str, ProfileChildKind)],
) -> Result<ProfileCleanupPlan, String> {
    let root = normalized_absolute_path(&profile_root.to_string_lossy())
        .ok_or_else(|| format!("Refusing to remove Arc Power profile data because {} is not a plain absolute folder", profile_root.display()))?;
    match recording_output {
        RecordingOutputStatus::Unreadable => return Err(
            "Refusing to remove Arc Power profile data because the configured Recording output folder could not be verified; repair recording.json before trying again".to_owned()),
        RecordingOutputStatus::Configured(value) => {
            let output = normalized_absolute_path(&value).ok_or_else(|| format!(
                "Refusing to remove Arc Power profile data because the configured Recording output folder {value:?} is not a plain absolute folder"))?;
            if is_same_or_child(&output, &root) {
                return Err(format!(
                    "Refusing to remove Arc Power profile data because the configured Recording output folder {value:?} is inside the Arc Power profile folder"));
            }
        }
        RecordingOutputStatus::Unset => {}
    }
    let mut plan = ProfileCleanupPlan::default();
    let mut seen = HashSet::with_capacity(entries.len());
    for &(name, kind) in entries {
        if !is_plain_child_name(name) {
            return Err(format!("Refusing to remove Arc Power profile data because {name:?} is not a plain name"));
        }
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err(format!("Refusing to remove Arc Power profile data because {name:?} appeared twice"));
        }
        if is_protected_profile_child(name) {
            plan.keep.push(name.to_owned());
            continue;
        }
        match kind {
            ProfileChildKind::File | ProfileChildKind::Directory => plan.remove.push(name.to_owned()),
            ProfileChildKind::ReparsePoint | ProfileChildKind::Other =>
                return Err(format!("Refusing to remove Arc Power profile data because {name:?} is not a plain file or folder")),
        }
    }
    plan.remove.sort_by_key(|name| name.to_ascii_lowercase());
    plan.keep.sort_by_key(|name| name.to_ascii_lowercase());
    Ok(plan)
}

/// Normalise an install-location value for comparison. Returns `None` for an
/// absent, empty, relative, traversing, root-only or otherwise unresolvable
/// value: ownership is never inferred from a path string we cannot pin down.
fn normalized_location(value: &str) -> Option<String> {
    let trimmed = value.trim();
    let path = Path::new(trimmed);
    if !path.is_absolute() || path.file_name().is_none() {
        return None;
    }
    if path.components().any(|component| !matches!(
        component,
        std::path::Component::Prefix(_) | std::path::Component::RootDir | std::path::Component::Normal(_)
    )) {
        return None;
    }
    Some(path.to_string_lossy().trim_end_matches(['\\', '/']).to_ascii_lowercase())
}

/// True for a Publisher this product has ever written to an uninstall entry.
fn is_known_publisher(publisher: &str) -> bool {
    publisher.eq_ignore_ascii_case(PUBLISHER)
        || LEGACY_PUBLISHERS.iter().any(|legacy| publisher.eq_ignore_ascii_case(legacy))
}

/// True only for a legacy `...\Uninstall\*` entry that this product owns.
///
/// The fixed `Arc Power` key is written by `write_registration` and is never a
/// legacy entry. Everything else must additionally prove its
/// `InstallLocation`: `owned_locations` has to contain this product's current
/// install folder or a recognised legacy folder. A missing, empty, relative,
/// traversing or foreign location keeps the entry, because DisplayName plus
/// Publisher alone cannot prove the folder is ours.
pub(crate) fn is_owned_legacy_uninstall_key(
    key_name: &str,
    display_name: &str,
    publisher: Option<&str>,
    install_location: Option<&str>,
    owned_locations: &[&Path],
) -> bool {
    if key_name.eq_ignore_ascii_case(PRODUCT) {
        return false;
    }
    let display = display_name.trim().to_ascii_lowercase();
    if display != "arc power" && !display.starts_with("arc power ") {
        return false;
    }
    if let Some(publisher) = publisher.map(str::trim).filter(|value| !value.is_empty()) {
        if !is_known_publisher(publisher) {
            return false;
        }
    }
    let Some(location) = install_location.and_then(normalized_location) else {
        return false;
    };
    owned_locations.iter()
        .filter_map(|candidate| normalized_location(&candidate.to_string_lossy()))
        .any(|owned| owned == location)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Base for the pure policy fixtures. A drive-root path and `/tmp` cannot
    /// be an 8.3 alias, and the policy refuses (by design) any root containing
    /// `~`; `%TEMP%` can be the short spelling on a host with a long user name.
    /// The pure policy never touches the filesystem, so these need not exist.
    fn fixture_base() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(r"C:\ArcPowerPolicyFixture")
        } else {
            PathBuf::from("/tmp/arcpower-policy-fixture")
        }
    }

    fn profile_root() -> PathBuf {
        // Absolute on every platform so the pure policy tests also run on a
        // non-Windows build host. The shipped adapter is Windows-only.
        fixture_base().join("ArcPower")
    }

    fn plan_for(entries: &[(&str, ProfileChildKind)]) -> ProfileCleanupPlan {
        plan_profile_cleanup(&profile_root(), RecordingOutputStatus::Unset, entries).expect("a valid plan")
    }

    #[test]
    fn a_recording_output_inside_the_profile_refuses_the_whole_uninstall() {
        let root = profile_root();
        let entries: &[(&str, ProfileChildKind)] = &[("settings.json", ProfileChildKind::File)];
        // Equal to the profile root.
        let equal = root.to_string_lossy().into_owned();
        assert!(plan_profile_cleanup(&root, RecordingOutputStatus::Configured(equal), entries).is_err());
        // Two levels below the root.
        let nested = root.join("recordings").join("hdr");
        assert!(plan_profile_cleanup(&root, RecordingOutputStatus::Configured(nested.to_string_lossy().into_owned()), entries).is_err());
        // One level below the root.
        let direct = root.join("clips");
        assert!(plan_profile_cleanup(&root, RecordingOutputStatus::Configured(direct.to_string_lossy().into_owned()), entries).is_err());
        // A sibling with a matching prefix is not inside the root.
        let sibling = fixture_base().join("ArcPowerRecordings");
        let plan = plan_profile_cleanup(&root, RecordingOutputStatus::Configured(sibling.to_string_lossy().into_owned()), entries).unwrap();
        assert_eq!(plan.remove, ["settings.json"]);
    }

    #[test]
    fn an_unreadable_or_unset_recording_output_is_handled_fail_closed() {
        let root = profile_root();
        let entries: &[(&str, ProfileChildKind)] = &[("settings.json", ProfileChildKind::File)];
        assert!(plan_profile_cleanup(&root, RecordingOutputStatus::Unreadable, entries).is_err());
        assert_eq!(plan_profile_cleanup(&root, RecordingOutputStatus::Unset, entries).unwrap().remove, ["settings.json"]);
        // A relative or otherwise unresolvable configured value is unreadable
        // in practice: removal cannot prove it is outside the profile.
        for value in ["recordings", "..\\outside", "C:relative", "", r"C:\Users\YAMS~1\AppData\Roaming\ARCPOW~1\clips"] {
            assert!(plan_profile_cleanup(&root, RecordingOutputStatus::Configured(value.into()), entries).is_err(), "{value:?}");
        }
    }

    #[test]
    fn path_normalization_treats_verbatim_and_unc_spellings_alike() {
        assert_eq!(normalized_absolute_path(r"C:\Users\fixture\ArcPower"),
            normalized_absolute_path(r"\\?\C:\Users\fixture\ArcPower"));
        assert_eq!(normalized_absolute_path(r"\\server\share\ArcPower"),
            normalized_absolute_path(r"\\?\UNC\server\share\ArcPower"));
        assert_eq!(normalized_absolute_path(r"relative\path"), None);
        assert_eq!(normalized_absolute_path(r"C:\Users\fixture\bad. "), None);
        // An 8.3 alias can name the profile while sharing none of its text.
        assert_eq!(normalized_absolute_path(r"C:\Users\YAMS~1\AppData\Roaming\ARCPOW~1"), None);
        // A forward-slash spelling is the same folder, not a different one.
        assert_eq!(normalized_absolute_path("C:/Users/fixture/ArcPower"),
            normalized_absolute_path(r"C:\Users\fixture\ArcPower"));
    }

    #[test]
    fn recording_output_json_is_parsed_conservatively() {
        assert_eq!(recording_output_from_json(br#"{"settings":{"location":"D:\\Clips"}}"#),
            RecordingOutputStatus::Configured("D:\\Clips".into()));
        assert_eq!(recording_output_from_json(br#"{"settings":{}}"#), RecordingOutputStatus::Unreadable);
        assert_eq!(recording_output_from_json(br#"{"settings":{"location":"   "}}"#), RecordingOutputStatus::Unreadable);
        assert_eq!(recording_output_from_json(b"not json"), RecordingOutputStatus::Unreadable);
        assert_eq!(recording_output_from_json(&[0xff, 0xfe]), RecordingOutputStatus::Unreadable);
        let with_bom = b"\xef\xbb\xbf{\"settings\":{\"location\":\"D:\\\\Clips\"}}";
        assert_eq!(recording_output_from_json(with_bom), RecordingOutputStatus::Configured("D:\\Clips".into()));
    }

    #[test]
    fn recording_metadata_and_the_tuning_gate_are_kept_while_ordinary_children_are_removed() {
        let plan = plan_for(&[
            ("recording.json", ProfileChildKind::File),
            ("TuningQuarantine", ProfileChildKind::Directory),
            ("runtime-version.json", ProfileChildKind::File),
            ("settings.json", ProfileChildKind::File),
            ("profiles.json", ProfileChildKind::File),
            ("crashes", ProfileChildKind::Directory),
            ("Arc Power.log", ProfileChildKind::File),
        ]);
        assert_eq!(plan.keep, ["recording.json", "runtime-version.json", "TuningQuarantine"]);
        assert_eq!(plan.remove, ["Arc Power.log", "crashes", "profiles.json", "settings.json"]);
        assert!(!plan.remove.iter().any(|name| name.eq_ignore_ascii_case("recording.json")));
    }

    #[test]
    fn protected_matches_are_case_insensitive_and_never_removed_even_as_links() {
        let plan = plan_for(&[
            ("Recording.JSON", ProfileChildKind::File),
            ("tuningquarantine", ProfileChildKind::ReparsePoint),
        ]);
        assert_eq!(plan.keep, ["Recording.JSON", "tuningquarantine"]);
        assert!(plan.remove.is_empty());
        assert!(is_protected_profile_child("RUNTIME-VERSION.JSON"));
        assert!(!is_protected_profile_child("recording.json.bak"));
    }

    #[test]
    fn links_unsafe_names_and_duplicates_block_the_plan() {
        let cases: Vec<Vec<(&str, ProfileChildKind)>> = vec![
            vec![("settings.json", ProfileChildKind::ReparsePoint)],
            vec![("crashes", ProfileChildKind::Other)],
            vec![("..", ProfileChildKind::Directory)],
            vec![("nested\\child", ProfileChildKind::File)],
            vec![("nested/child", ProfileChildKind::File)],
            vec![("", ProfileChildKind::File)],
            vec![("trailing.", ProfileChildKind::File)],
            vec![("settings.json", ProfileChildKind::File), ("SETTINGS.JSON", ProfileChildKind::File)],
        ];
        for entries in cases {
            assert!(plan_profile_cleanup(&profile_root(), RecordingOutputStatus::Unset, &entries).is_err(), "{entries:?}");
        }
    }

    #[cfg(windows)]
    mod legacy_keys {
        use super::*;

        const CURRENT: &str = r"C:\Program Files\Arc Power";
        const LEGACY_PER_USER: &str = r"C:\Users\Yams\AppData\Local\Programs\Arc Power";
        const FOREIGN: &str = r"C:\Program Files\Other App";
        const FIXED_KEY: &str = "Arc Power";
        const LEGACY_KEY: &str = "{8A7B5A9C-ArcPower-Legacy}";

        fn owned() -> Vec<PathBuf> {
            vec![PathBuf::from(CURRENT), PathBuf::from(LEGACY_PER_USER)]
        }
        fn owned_refs(locations: &[PathBuf]) -> Vec<&Path> {
            locations.iter().map(PathBuf::as_path).collect()
        }
        fn owned_key(location: Option<&str>) -> bool {
            let locations = owned();
            is_owned_legacy_uninstall_key(LEGACY_KEY, "Arc Power 1.3.3", Some("r.id"), location, &owned_refs(&locations))
        }

        #[test]
        fn a_legacy_entry_at_the_current_or_a_recognised_legacy_location_is_owned() {
            assert!(owned_key(Some(CURRENT)));
            assert!(owned_key(Some(LEGACY_PER_USER)));
            assert!(owned_key(Some(r"c:\program files\arc power\")));
        }

        #[test]
        fn a_missing_empty_or_foreign_location_is_never_owned() {
            for location in [None, Some(""), Some("   "), Some(FOREIGN), Some(r"Arc Power"), Some(r"C:\Program Files\Arc Power\..\Other")] {
                assert!(!owned_key(location), "{location:?}");
            }
        }

        #[test]
        fn the_current_and_legacy_publishers_are_both_recognized() {
            let locations = owned();
            let refs = owned_refs(&locations);
            // The rebranded publisher every build from now on writes.
            assert!(is_owned_legacy_uninstall_key(LEGACY_KEY, "Arc Power 1.4.1", Some(PUBLISHER), Some(CURRENT), &refs));
            // Registrations at or below 1.4.0 keep their old publisher and must
            // still be recognised, including the trimmed/case-folded spelling
            // the fixed key has been observed with on this machine.
            assert!(is_owned_legacy_uninstall_key(LEGACY_KEY, "Arc Power 1.3.3", Some("R.ID"), Some(CURRENT), &refs));
            assert!(is_owned_legacy_uninstall_key(LEGACY_KEY, "Arc Power 1.3.3", Some(" r.id "), Some(CURRENT), &refs));
            assert!(!is_owned_legacy_uninstall_key(LEGACY_KEY, "Arc Power 1.4.0", Some("Arc Power"), Some(CURRENT), &refs));
        }

        #[test]
        fn the_fixed_key_and_foreign_names_or_publishers_are_never_legacy_entries() {
            let locations = owned();
            let refs = owned_refs(&locations);
            assert!(!is_owned_legacy_uninstall_key(FIXED_KEY, "Arc Power", Some(PUBLISHER), Some(CURRENT), &refs));
            assert!(!is_owned_legacy_uninstall_key(LEGACY_KEY, "Other App", Some(PUBLISHER), Some(CURRENT), &refs));
            assert!(!is_owned_legacy_uninstall_key(LEGACY_KEY, "Arc Power", Some("Other Corp"), Some(CURRENT), &refs));
            assert!(is_owned_legacy_uninstall_key(LEGACY_KEY, " Arc Power ", None, Some(CURRENT), &refs));
        }
    }
}
