//! Unconnected exact-file removal core. No production adapter exists yet.

use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PackageKind { File, Directory, Reparse, Other }

/// An inventory is only a draft. Its existence, hash or contents do not prove
/// ownership. Only a future protected installer store can establish that.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DraftManifest { files: Vec<String> }
impl DraftManifest {
    pub(crate) fn files(&self) -> &[String] { &self.files }
}

/// Build a deterministic draft from a *complete* inventory of the exact
/// staged executable and resources tree. Reject unknown roots, unsafe names,
/// collisions, missing parents, special entries and missing required files.
/// The caller must supply a race-safe, complete inventory; no such production
/// enumerator or authenticated manifest store exists yet.
pub(crate) fn draft_manifest(entries: &[(&str, PackageKind)], required: &[&str]) -> Result<DraftManifest, String> {
    if entries.is_empty() || entries.len() > 20_000 { return Err("invalid inventory size".into()); }
    let mut kinds = HashMap::new();
    for &(path, kind) in entries {
        if !valid_relative_file(path) || !(path == "Arc Power.exe" || path == "resources" || path.starts_with("resources/"))
            || matches!(kind, PackageKind::Reparse | PackageKind::Other)
            || kinds.insert(path.to_ascii_lowercase(), kind).is_some() {
            return Err("unsafe or duplicate inventory entry".into());
        }
    }
    if kinds.get("arc power.exe") != Some(&PackageKind::File) || kinds.get("resources") != Some(&PackageKind::Directory) {
        return Err("payload roots are missing".into());
    }
    for &(path, _) in entries {
        let mut parent = path.rsplit_once('/').map(|(parent, _)| parent);
        while let Some(name) = parent {
            if kinds.get(&name.to_ascii_lowercase()) != Some(&PackageKind::Directory) { return Err("missing inventory parent".into()); }
            parent = name.rsplit_once('/').map(|(parent, _)| parent);
        }
    }
    for &path in required {
        if !valid_relative_file(path) || kinds.get(&path.to_ascii_lowercase()) != Some(&PackageKind::File) {
            return Err("required payload file is missing".into());
        }
    }
    let mut files: Vec<String> = entries.iter().filter(|(_, kind)| *kind == PackageKind::File).map(|(path, _)| (*path).to_owned()).collect();
    files.sort_by_key(|path| path.to_ascii_lowercase());
    Ok(DraftManifest { files })
}

/// The adapter MUST authenticate a protected installation-time manifest and
/// the original user, not just hash a user-writable manifest. `open_owned`
/// must resolve under a trusted root without following reparse points, prove
/// ownership, and hold a handle preventing replacement until removal. Removal
/// must use that handle, not reopen the path. `absent` must fail closed on
/// access errors and detect replacements; scheduled deletion is not absence.
/// No such Windows adapter exists.
pub(crate) trait RemovalIo {
    type Handle;
    fn verified_manifest(&mut self) -> Result<Vec<String>, String>;
    fn open_owned(&mut self, path: &str) -> Result<Option<Self::Handle>, String>;
    fn remove_opened(&mut self, handle: Self::Handle) -> Result<(), String>;
    fn absent(&mut self, path: &str) -> Result<bool, String>;
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RemovalError { Preflight, Partial { removed: usize } }

// ASCII-only and forward-slash-only is intentionally conservative. It avoids
// Windows case-folding, ADS, drive, device and trailing-dot ambiguities until a
// protected installer manifest and a handle-relative adapter are available.
fn valid_relative_file(path: &str) -> bool {
    if path.is_empty() || path.len() > 1024 { return false; }
    path.split('/').all(|component| {
        if component.is_empty() || component == "." || component == ".."
            || component.ends_with('.') || component.ends_with(' ')
            || !component.bytes().all(|b| b.is_ascii_alphanumeric() || b" ._-".contains(&b)) { return false; }
        let stem = component.split('.').next().unwrap_or("").trim_end_matches(' ').to_ascii_uppercase();
        !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9" | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9")
    })
}

/// Removes only individually proven manifest files. Never deletes folders,
/// user data or registration. A failure after a delete is explicitly partial;
/// `removed` counts acknowledged calls, not necessarily the final disk state.
/// Callers must retain their trusted recovery artifact and registration.
pub(crate) fn remove_verified_files(io: &mut impl RemovalIo) -> Result<usize, RemovalError> {
    let paths = io.verified_manifest().map_err(|_| RemovalError::Preflight)?;
    if paths.is_empty() || paths.len() > 20_000 { return Err(RemovalError::Preflight); }
    let mut seen = HashSet::new();
    for path in &paths {
        if !valid_relative_file(path) || !seen.insert(path.to_ascii_lowercase()) { return Err(RemovalError::Preflight); }
    }
    let mut handles = Vec::new();
    for path in &paths {
        if let Some(handle) = io.open_owned(path).map_err(|_| RemovalError::Preflight)? { handles.push(handle); }
    }
    let mut removed = 0;
    for handle in handles {
        io.remove_opened(handle).map_err(|_| RemovalError::Partial { removed })?;
        removed += 1;
    }
    for path in &paths {
        if !io.absent(path).unwrap_or(false) { return Err(RemovalError::Partial { removed }); }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Item { Owned, Foreign, Reparse }
    struct Fake { proof: bool, correct_user: bool, manifest: Vec<String>, files: BTreeMap<String, Item>, fail_delete: Option<String>, defer_delete: bool, registration: bool }
    impl RemovalIo for Fake {
        type Handle = String;
        fn verified_manifest(&mut self) -> Result<Vec<String>, String> {
            if self.proof && self.correct_user { Ok(self.manifest.clone()) } else { Err("untrusted provenance or user".into()) }
        }
        fn open_owned(&mut self, path: &str) -> Result<Option<String>, String> {
            match self.files.get(path) {
                None => Ok(None), Some(Item::Owned) => Ok(Some(path.into())),
                Some(Item::Foreign | Item::Reparse) => Err("unverified object".into()),
            }
        }
        fn remove_opened(&mut self, handle: String) -> Result<(), String> {
            if self.fail_delete.as_ref() == Some(&handle) { return Err("locked".into()); }
            if !self.defer_delete { self.files.remove(&handle); } Ok(())
        }
        fn absent(&mut self, path: &str) -> Result<bool, String> { Ok(!self.files.contains_key(path)) }
    }
    fn fixture() -> Fake {
        Fake { proof: true, correct_user: true, manifest: vec!["Arc Power.exe".into(), "resources/owned.dll".into()],
            files: [("Arc Power.exe".into(), Item::Owned), ("resources/owned.dll".into(), Item::Owned),
                ("user-photo.png".into(), Item::Foreign)].into_iter().collect(), fail_delete: None, defer_delete: false, registration: true }
    }
    #[test]
    fn proven_files_only_and_partial_failures_keep_registration() {
        let mut good = fixture();
        assert_eq!(remove_verified_files(&mut good), Ok(2));
        assert_eq!(good.files.get("user-photo.png"), Some(&Item::Foreign));
        assert!(good.registration);
        let mut partial = fixture(); partial.fail_delete = Some("resources/owned.dll".into());
        assert_eq!(remove_verified_files(&mut partial), Err(RemovalError::Partial { removed: 1 }));
        assert!(partial.registration && partial.files.contains_key("resources/owned.dll") && partial.files.contains_key("user-photo.png"));
        let mut deferred = fixture(); deferred.defer_delete = true;
        assert_eq!(remove_verified_files(&mut deferred), Err(RemovalError::Partial { removed: 2 }));
        assert!(deferred.registration && deferred.files.contains_key("Arc Power.exe"));
    }
    #[test]
    fn untrusted_manifest_reparse_and_path_spoof_fail_before_deletion() {
        let mut f = fixture(); f.proof = false; assert!(remove_verified_files(&mut f).is_err()); assert_eq!(f.files.len(), 3);
        let mut f = fixture(); f.correct_user = false; assert!(remove_verified_files(&mut f).is_err()); assert_eq!(f.files.len(), 3);
        let mut f = fixture(); f.files.insert("resources/owned.dll".into(), Item::Reparse); assert!(remove_verified_files(&mut f).is_err()); assert_eq!(f.files.len(), 3);
        for name in ["../outside", "C:/victim", "resources/file.dll:stream", "resources/CON", "resources/CON .txt", "resources/file.", "resources/../outside"] {
            let mut f = fixture(); f.manifest.push(name.into()); assert!(remove_verified_files(&mut f).is_err(), "{name}"); assert_eq!(f.files.len(), 3);
        }
        let mut f = fixture(); f.manifest.push("arc power.EXE".into()); assert!(remove_verified_files(&mut f).is_err()); assert_eq!(f.files.len(), 3);
    }

    #[test]
    fn draft_manifest_is_deterministic_and_needs_fake_trusted_provisioning() {
        use PackageKind::{Directory as D, File as F, Other as O, Reparse as R};
        // Fixture only: this deliberately does not model a real Windows ACL.
        struct FakeStore { owner: &'static str, files: Vec<String> }
        fn provision(draft: &DraftManifest, protected: bool) -> Option<FakeStore> {
            protected.then(|| FakeStore { owner: "original-user", files: draft.files().to_vec() })
        }
        fn handoff(store: &FakeStore, user: &str) -> Option<Vec<String>> {
            (store.owner == user).then(|| store.files.clone())
        }
        let input = vec![("resources/owned.dll", F), ("resources", D), ("Arc Power.exe", F)];
        let expected = vec!["Arc Power.exe".to_owned(), "resources/owned.dll".to_owned()];
        let draft = draft_manifest(&input, &["Arc Power.exe", "resources/owned.dll"]).unwrap();
        assert_eq!(draft.files(), expected);
        let reversed: Vec<_> = input.iter().rev().copied().collect();
        assert_eq!(draft_manifest(&reversed, &["Arc Power.exe", "resources/owned.dll"]).unwrap(), draft);
        assert!(provision(&draft, false).is_none());
        let store = provision(&draft, true).unwrap();
        assert!(handoff(&store, "other-user").is_none());
        let mut worker = fixture(); worker.proof = false; worker.manifest = draft.files().to_vec();
        assert_eq!(remove_verified_files(&mut worker), Err(RemovalError::Preflight));
        // This represents provisioning by a fake protected store, not a real trust proof.
        worker.manifest = handoff(&store, "original-user").unwrap(); worker.proof = true;
        assert_eq!(remove_verified_files(&mut worker), Ok(2));
        assert!(worker.files.contains_key("user-photo.png") && worker.registration);
        for bad in [vec![("resources", D), ("Arc Power.exe", F), ("resources/owned.dll", R)],
                    vec![("resources", D), ("Arc Power.exe", F), ("resources/owned.dll", O)],
                    vec![("resources", D), ("Arc Power.exe", F), ("resources/../user", F)],
                    vec![("resources", D), ("Arc Power.exe", F), ("arc power.EXE", F)],
                    vec![("resources", D), ("Arc Power.exe", F), ("other/user.txt", F)],
                    vec![("resources", D), ("Arc Power.exe", F), ("resources/sub/owned.dll", F)]] {
            assert!(draft_manifest(&bad, &["Arc Power.exe"]).is_err());
        }
        assert!(draft_manifest(&input, &["resources/missing.dll"]).is_err());
    }
}
