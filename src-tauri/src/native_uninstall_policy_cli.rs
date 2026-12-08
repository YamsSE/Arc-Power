//! Headless profile-cleanup decision for the standard NSIS setup.
//!
//! The uninstaller must not reimplement the cleanup policy. It used to carry a
//! hand-rolled JSON scanner that disagreed with
//! `native_uninstall_policy::plan_profile_cleanup` and whose fail-closed branch
//! no test could reach; instead the elevated uninstaller now asks this binary:
//!
//! ```text
//! "Arc Power.exe" --plan-profile-cleanup "<profile folder>"
//! ```
//!
//! and reads one token from stdout (no trailing newline, so the uninstaller's
//! whole-token `StrCmp`, which is case-insensitive, sees the token and nothing
//! else). Only `DELETE` with exit 0
//! allows the cleanup. `KEEP`, empty or unexpected output, a non-zero exit, a
//! missing image or an nsExec timeout all keep the settings: every answer this
//! module can give on doubt is the safe one.
//!
//! The profile folder is an explicit argument on purpose. The child runs as the
//! elevating account, so it must not resolve `%APPDATA%` for itself; the caller
//! knows which folder it means and says so.
//!
//! `main` calls [`run_if_requested`] after the panic hook (so a failure in this
//! mode still leaves `panic.log`) but before the boot-diagnostics write, the
//! portable-update handoff and every Tauri/WebView2/GPU initialisation, so this
//! mode never starts the GUI. The switch is detected from `args_os`, so a
//! non-Unicode argument cannot panic before that hook is installed.

use crate::runtime::native_installer::native_uninstall_policy::{
    plan_profile_cleanup, recording_output_from_json, ProfileChildKind, RecordingOutputStatus,
};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Argument that selects this headless mode. Matched by prefix so a malformed
/// spelling is rejected instead of falling through to a GUI launch.
pub(crate) const SWITCH: &str = "--plan-profile-cleanup";

/// Exit code for a decision this process could not make. The setup also demands
/// the whole `DELETE` token, so a caller that ignores the code still keeps.
const INDETERMINATE: i32 = 2;

/// Upper bound on the recording index this decision will read. It is a small
/// settings document; anything larger is not a value this process can trust, so
/// it is treated as unreadable (KEEP) instead of being read into memory.
const MAX_RECORDING_INDEX_BYTES: u64 = 64 * 1024;

/// What the app tells the uninstaller, plus the plan facts the policy tests
/// assert. The token printed on stdout is derived from this value; nothing else
/// is written there.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CleanupDecision {
    /// The policy allows the cleanup. `keep` lists the protected children that
    /// exist today and must survive; the setup keeps its own copy of that list.
    Delete { remove: Vec<String>, keep: Vec<String> },
    /// The policy refused. The reason is for stderr only.
    Keep(String),
}

/// Answer the headless query when it is requested. `None` means this is an
/// ordinary launch and startup must continue.
pub(crate) fn run_if_requested(args: &[String]) -> Option<i32> {
    if !args.iter().any(|argument| argument.starts_with(SWITCH)) {
        return None;
    }
    match plan_path(args).and_then(|profile| decide(&profile)) {
        Ok(CleanupDecision::Delete { .. }) => {
            emit(&mut std::io::stdout(), "DELETE");
            Some(0)
        }
        Ok(CleanupDecision::Keep(reason)) => {
            emit(&mut std::io::stderr(), &format!("Arc Power keeps the settings: {reason}"));
            emit(&mut std::io::stdout(), "KEEP");
            Some(0)
        }
        Err(error) => {
            emit(&mut std::io::stderr(), &format!("Arc Power could not decide: {error}"));
            // Still one token, and a code the setup refuses to read as DELETE.
            emit(&mut std::io::stdout(), "KEEP");
            Some(INDETERMINATE)
        }
    }
}

/// Write the token and ignore the error: a failed write can only turn a decision
/// into "no output", which the setup already treats as keep.
///
/// No trailing newline, deliberately. nsExec captures raw bytes, so a newline
/// would make the uninstaller's exact `StrCmp $1 "DELETE"` fail and silently
/// turn every opt-in cleanup into a keep. This shape is pinned by a test.
fn emit(stream: &mut dyn Write, text: &str) {
    let _ = stream.write_all(text.as_bytes());
    let _ = stream.flush();
}

/// The switch must be the whole first argument and be followed by exactly one
/// profile folder. Anything else is an error, never a GUI launch.
fn plan_path(args: &[String]) -> Result<PathBuf, String> {
    if args.len() != 2 {
        return Err(format!("{SWITCH} takes exactly one profile folder"));
    }
    if args[0] != SWITCH {
        return Err(format!("{SWITCH} must be the first argument"));
    }
    let folder = args[1].trim();
    if folder.is_empty() {
        return Err(format!("{SWITCH} needs a non-empty profile folder"));
    }
    Ok(PathBuf::from(folder))
}

/// Read what the policy needs and return its decision.
///
/// Observation failures are errors (the setup keeps); a policy refusal is a
/// `Keep` decision, because refusing is a valid answer rather than a fault.
fn decide(profile_root: &Path) -> Result<CleanupDecision, String> {
    // An absent or unreadable profile folder is not proof that there is nothing
    // to protect, so it fails closed instead of deleting.
    let link_metadata = std::fs::symlink_metadata(profile_root)
        .map_err(|error| format!("{} cannot be inspected: {error}", profile_root.display()))?;
    // A link in place of the profile folder itself would send both this query
    // and the uninstaller's walk to its target, so the whole cleanup is refused
    // rather than answered about someone else's folder.
    if child_kind(&link_metadata) == ProfileChildKind::ReparsePoint {
        return Ok(CleanupDecision::Keep(format!(
            "{} is a reparse point, not the Arc Power profile folder",
            profile_root.display()
        )));
    }
    let metadata = std::fs::metadata(profile_root)
        .map_err(|error| format!("{} cannot be inspected: {error}", profile_root.display()))?;
    if !metadata.is_dir() {
        return Err(format!("{} is not a folder", profile_root.display()));
    }
    let entries = child_entries(profile_root)?;
    let observed: Vec<(&str, ProfileChildKind)> =
        entries.iter().map(|(name, kind)| (name.as_str(), *kind)).collect();
    match plan_profile_cleanup(profile_root, recording_output(profile_root), &observed) {
        Ok(plan) => Ok(CleanupDecision::Delete { remove: plan.remove, keep: plan.keep }),
        Err(reason) => Ok(CleanupDecision::Keep(reason)),
    }
}

/// Read the configured recording output folder.
///
/// A missing index is `Unset` (nothing to protect, so the cleanup may proceed);
/// every other shape that cannot be read exactly is `Unreadable`, which the
/// policy turns into a refusal. This is the same JSON authority the app writes
/// with, so escapes such as `\u005c` are decoded rather than scanned for.
fn recording_output(profile_root: &Path) -> RecordingOutputStatus {
    let index = profile_root.join("recording.json");
    // One open serves both the shape check and the read. A stat followed by a
    // fresh read of the path would let a writer that grows the file between the
    // two calls hand this process an unbounded document; the read below is
    // bounded instead, so the size seen here cannot be outrun.
    let mut file = match std::fs::File::open(&index) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return RecordingOutputStatus::Unset
        }
        // Locked by another process or denied: nothing here can prove the
        // recordings folder is elsewhere.
        Err(_) => return RecordingOutputStatus::Unreadable,
    };
    // A folder or a device where the recording index belongs is not a value
    // this process can read either.
    match file.metadata() {
        Ok(metadata) if metadata.is_file() => {}
        _ => return RecordingOutputStatus::Unreadable,
    }
    // An oversized index is the same doubt as a locked one: it is not a value
    // this process can trust, and it is not read into memory. Read one byte past
    // the cap so a file that is still growing is detected instead of truncated
    // into something that might parse.
    //
    // `&mut File` is used rather than `File::by_ref`: `File` implements both
    // `Read` and `Write`, so the method would be ambiguous on the file itself.
    let mut raw = Vec::new();
    let mut limited = (&mut file).take(MAX_RECORDING_INDEX_BYTES + 1);
    // Denied, or truncated by a racing writer: nothing here can prove the
    // recordings folder is elsewhere.
    if limited.read_to_end(&mut raw).is_err() {
        return RecordingOutputStatus::Unreadable;
    }
    if raw.len() as u64 > MAX_RECORDING_INDEX_BYTES {
        return RecordingOutputStatus::Unreadable;
    }
    recording_output_from_json(&raw)
}

/// Describe every direct profile child for the policy.
///
/// `DirEntry::metadata` does not follow a link, so a link or a special entry
/// reaches the policy as itself. An unprotected link or special entry then
/// refuses the whole plan instead of being deleted through; a protected child
/// is kept before its kind is considered.
fn child_entries(profile_root: &Path) -> Result<Vec<(String, ProfileChildKind)>, String> {
    let listing = std::fs::read_dir(profile_root)
        .map_err(|error| format!("{} cannot be listed: {error}", profile_root.display()))?;
    let mut entries = Vec::new();
    for entry in listing {
        let entry = entry
            .map_err(|error| format!("{} cannot be listed: {error}", profile_root.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let kind = entry
            .metadata()
            .map(|metadata| child_kind(&metadata))
            .unwrap_or(ProfileChildKind::Other);
        entries.push((name, kind));
    }
    Ok(entries)
}

#[cfg(windows)]
fn child_kind(metadata: &std::fs::Metadata) -> ProfileChildKind {
    use std::os::windows::fs::MetadataExt;
    // FILE_ATTRIBUTE_REPARSE_POINT. Symlinks and junctions both carry it, and a
    // reparse point is never a plain folder to delete. This is the same bit the
    // uninstaller's checked walk tests with GetFileAttributesW.
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        ProfileChildKind::ReparsePoint
    } else if metadata.is_dir() {
        ProfileChildKind::Directory
    } else if metadata.is_file() {
        ProfileChildKind::File
    } else {
        ProfileChildKind::Other
    }
}

#[cfg(not(windows))]
fn child_kind(metadata: &std::fs::Metadata) -> ProfileChildKind {
    if metadata.file_type().is_symlink() {
        ProfileChildKind::ReparsePoint
    } else if metadata.is_dir() {
        ProfileChildKind::Directory
    } else if metadata.is_file() {
        ProfileChildKind::File
    } else {
        ProfileChildKind::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway profile folder. `recording.json` is written through the same
    /// serde_json the app uses, so the fixtures cannot drift from the format.
    struct Fixture {
        root: PathBuf,
    }

    /// Base for the throwaway folders. `%TEMP%` can be the 8.3 spelling on a
    /// host with a long user name, and the policy refuses (by design) any root
    /// containing `~`; canonicalizing resolves the short component. The `\\?\`
    /// prefix canonicalize adds is stripped again because `mklink` and the
    /// policy both work with plain paths.
    fn fixture_base() -> PathBuf {
        let base = std::fs::canonicalize(std::env::temp_dir())
            .unwrap_or_else(|_| std::env::temp_dir());
        let stripped = base.to_string_lossy().strip_prefix(r"\\?\").map(str::to_owned);
        match stripped {
            Some(path) => PathBuf::from(path),
            None => base,
        }
    }

    impl Fixture {
        fn new(label: &str) -> Fixture {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let root = fixture_base().join(format!(
                "arcpower-cli-{}-{label}-{unique}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).expect("a scratch profile");
            Fixture { root }
        }

        fn file(&self, name: &str, contents: &str) {
            std::fs::write(self.root.join(name), contents).expect("a scratch file");
        }

        fn folder(&self, name: &str) {
            std::fs::create_dir_all(self.root.join(name)).expect("a scratch folder");
        }

        fn recording(&self, location: &str) {
            self.file("recording.json", &location_json(location));
        }

        fn profile(&self) -> String {
            self.root.to_string_lossy().into_owned()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn location_json(location: &str) -> String {
        serde_json::json!({ "settings": { "location": location } }).to_string()
    }

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn no_recording_index_allows_the_cleanup() {
        let fixture = Fixture::new("no-index");
        fixture.file("settings.json", "{}");
        fixture.folder("logs");
        assert_eq!(
            decide(&fixture.root).expect("a decision"),
            CleanupDecision::Delete {
                remove: vec!["logs".into(), "settings.json".into()],
                keep: Vec::new(),
            }
        );
    }

    #[test]
    fn a_recording_folder_outside_the_profile_allows_the_cleanup() {
        let fixture = Fixture::new("outside");
        fixture.recording(r"D:\Clips");
        fixture.file("settings.json", "{}");
        assert!(matches!(
            decide(&fixture.root).expect("a decision"),
            CleanupDecision::Delete { remove, .. } if remove == ["settings.json"]
        ));
    }

    #[test]
    fn a_recording_folder_inside_the_profile_refuses_the_cleanup() {
        let fixture = Fixture::new("inside");
        fixture.file("settings.json", "{}");
        for location in [
            // The profile root itself, one child below it and two below it.
            fixture.profile(),
            fixture.root.join("clips").to_string_lossy().into_owned(),
            fixture.root.join("recordings").join("hdr").to_string_lossy().into_owned(),
        ] {
            fixture.recording(&location);
            assert!(
                matches!(decide(&fixture.root), Ok(CleanupDecision::Keep(_))),
                "{location}"
            );
        }
    }

    #[test]
    fn a_malformed_or_unreadable_recording_index_refuses_the_cleanup() {
        let fixture = Fixture::new("malformed");
        fixture.file("settings.json", "{}");
        for contents in [
            r#"{"settings":{"location":"#,
            "not json",
            r#"{"settings":{}}"#,
            r#"{"settings":{"location":"   "}}"#,
        ] {
            fixture.file("recording.json", contents);
            assert!(
                matches!(decide(&fixture.root), Ok(CleanupDecision::Keep(_))),
                "{contents}"
            );
        }
        // Invalid UTF-8 is not a document this process can read either.
        std::fs::write(fixture.root.join("recording.json"), [0xff, 0xfe, 0xff]).expect("bytes");
        assert!(matches!(decide(&fixture.root), Ok(CleanupDecision::Keep(_))));
    }

    #[test]
    fn a_recording_index_at_exactly_the_cap_is_still_read() {
        let fixture = Fixture::new("at-cap");
        fixture.file("settings.json", "{}");
        // The read allows MAX + 1 bytes and refuses only a full MAX + 1, so a
        // document of exactly the cap must still be answered by the parser.
        let mut document = location_json(r"D:\Clips");
        let padding = MAX_RECORDING_INDEX_BYTES as usize - document.len();
        document.push_str(&" ".repeat(padding));
        assert_eq!(document.len() as u64, MAX_RECORDING_INDEX_BYTES);
        fixture.file("recording.json", &document);
        assert!(matches!(
            decide(&fixture.root).expect("a decision"),
            CleanupDecision::Delete { remove, .. } if remove == ["settings.json"]
        ));
    }

    #[test]
    fn an_oversized_recording_index_refuses_without_reading_it() {
        let fixture = Fixture::new("oversized");
        fixture.file("settings.json", "{}");
        // Valid JSON padded just past the cap, so only the size guard can refuse
        // it: this pins the cap rather than the parser.
        let mut document = location_json(r"D:\Clips");
        document.push_str(&" ".repeat(MAX_RECORDING_INDEX_BYTES as usize));
        fixture.file("recording.json", &document);
        assert!(matches!(decide(&fixture.root), Ok(CleanupDecision::Keep(_))));
    }

    #[cfg(windows)]
    #[test]
    fn a_locked_recording_index_refuses_the_cleanup() {
        use std::os::windows::fs::OpenOptionsExt;
        let fixture = Fixture::new("locked");
        fixture.recording(r"D:\Clips");
        fixture.file("settings.json", "{}");
        // An exclusive handle: the shared-mode read this decision needs fails,
        // exactly like a tool holding recording.json open during an uninstall.
        let _lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(fixture.root.join("recording.json"))
            .expect("an exclusive handle");
        assert!(matches!(decide(&fixture.root), Ok(CleanupDecision::Keep(_))));
    }

    #[test]
    fn short_aliases_forward_slashes_and_relative_locations_refuse_the_cleanup() {
        let fixture = Fixture::new("spellings");
        fixture.file("settings.json", "{}");
        let profile = fixture.profile();
        let forward = profile.replace('\\', "/");
        for location in [
            // 8.3 short names can alias the profile from a spelling no string
            // comparison sees.
            r"C:\Users\YAMS~1\AppData\Roaming\ARCPOW~1\clips".to_owned(),
            format!("{forward}/clips"),
            "clips".to_owned(),
            r"C:clips".to_owned(),
            format!("{profile}\\clips"),
        ] {
            fixture.recording(&location);
            assert!(
                matches!(decide(&fixture.root), Ok(CleanupDecision::Keep(_))),
                "{location}"
            );
        }
    }

    #[test]
    fn json_unicode_escapes_are_decoded_before_the_comparison() {
        let fixture = Fixture::new("escapes");
        fixture.file("settings.json", "{}");
        let escaped = fixture.profile().replace('\\', "\\\\");
        // \u005c is a backslash, so this value ends inside the profile; a scanner
        // that only accepts "\\" would have called it outside.
        fixture.file(
            "recording.json",
            &format!(r#"{{"settings":{{"location":"{escaped}\u005cclips"}}}}"#),
        );
        assert!(matches!(decide(&fixture.root), Ok(CleanupDecision::Keep(_))));
    }

    #[test]
    fn the_keep_list_survives_a_delete_plan() {
        let fixture = Fixture::new("keep");
        fixture.recording(r"D:\Clips");
        fixture.file("runtime-version.json", "{}");
        fixture.folder("TuningQuarantine");
        fixture.file("settings.json", "{}");
        match decide(&fixture.root).expect("a decision") {
            CleanupDecision::Delete { remove, keep } => {
                assert_eq!(keep, ["recording.json", "runtime-version.json", "TuningQuarantine"]);
                assert_eq!(remove, ["settings.json"]);
            }
            other => panic!("unexpected decision: {other:?}"),
        }
    }

    /// Create a directory link the way a normal user can: a junction on Windows
    /// needs no privilege (one `mkdir` plus one `mklink /J`), which is exactly
    /// why it is the realistic attack on an elevated cleanup.
    #[cfg(windows)]
    fn link_directory(link: &Path, target: &Path) -> bool {
        std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }

    #[cfg(not(windows))]
    fn link_directory(link: &Path, target: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).is_ok()
    }

    /// Proves the fixture really is a reparse point; a link that silently never
    /// got created would make the assertions below vacuous.
    fn is_reparse_point(path: &Path) -> bool {
        std::fs::symlink_metadata(path)
            .map(|metadata| child_kind(&metadata) == ProfileChildKind::ReparsePoint)
            .unwrap_or(false)
    }

    #[test]
    fn a_link_among_the_profile_children_refuses_the_cleanup() {
        let fixture = Fixture::new("link");
        fixture.file("settings.json", "{}");
        let outside = fixture.root.join("outside");
        std::fs::create_dir_all(&outside).expect("a target");
        let link = fixture.root.join("link");
        assert!(link_directory(&link, &outside), "the fixture needs a directory link");
        assert!(is_reparse_point(&link), "the fixture link must read as a reparse point");
        assert!(matches!(decide(&fixture.root), Ok(CleanupDecision::Keep(_))));
    }

    #[test]
    fn a_link_at_a_protected_child_is_kept_instead_of_refusing_the_cleanup() {
        let fixture = Fixture::new("protected-link");
        fixture.file("settings.json", "{}");
        // The target lives outside the profile, so only the link itself is in
        // the plan's view.
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let outside = fixture_base().join(format!("arcpower-cli-target-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&outside).expect("a target");
        std::fs::write(outside.join("marker"), "outside").expect("a target file");
        let link = fixture.root.join("TuningQuarantine");
        assert!(link_directory(&link, &outside), "the fixture needs a directory link");
        assert!(is_reparse_point(&link), "the fixture link must read as a reparse point");
        // A protected child is kept before its kind is considered, so a junction
        // at TuningQuarantine yields DELETE for the rest, not KEEP for all.
        match decide(&fixture.root).expect("a decision") {
            CleanupDecision::Delete { remove, keep } => {
                assert_eq!(keep, ["TuningQuarantine"]);
                assert_eq!(remove, ["settings.json"]);
            }
            other => panic!("unexpected decision: {other:?}"),
        }
        assert!(outside.join("marker").is_file(), "the link target must be untouched");
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn a_link_in_place_of_the_profile_folder_refuses_the_cleanup() {
        let fixture = Fixture::new("root-link");
        let target = fixture.root.join("target");
        std::fs::create_dir_all(&target).expect("a target");
        std::fs::write(target.join("settings.json"), "{}").expect("a target file");
        let link = fixture.root.join("ArcPower");
        assert!(link_directory(&link, &target), "the fixture needs a directory link");
        assert!(is_reparse_point(&link), "the fixture link must read as a reparse point");
        assert!(matches!(decide(&link), Ok(CleanupDecision::Keep(_))));
    }

    #[test]
    fn a_missing_profile_folder_fails_closed() {
        let fixture = Fixture::new("missing");
        assert!(decide(&fixture.root.join("absent")).is_err());
        assert!(decide(&fixture.root.join("settings.json")).is_err());
    }

    #[test]
    fn the_wire_format_is_one_bare_token() {
        // The uninstaller compares the captured stdout with StrCmp, so the
        // token must be exactly these bytes: a trailing newline would match
        // nothing and quietly disable the opt-in cleanup.
        let mut stdout = Vec::new();
        emit(&mut stdout, "DELETE");
        assert_eq!(stdout, b"DELETE");
        let mut stdout = Vec::new();
        emit(&mut stdout, "KEEP");
        assert_eq!(stdout, b"KEEP");
    }

    #[test]
    fn a_plain_launch_is_not_hijacked() {
        assert_eq!(run_if_requested(&args(&["--mock"])), None);
        assert_eq!(run_if_requested(&args(&[])), None);
    }

    #[test]
    fn the_switch_requires_the_profile_folder_as_an_explicit_argument() {
        let profile = r"C:\Users\fixture\AppData\Roaming\ArcPower";
        assert_eq!(
            plan_path(&args(&[SWITCH, profile])).expect("a path"),
            PathBuf::from(profile)
        );
        for malformed in [
            vec![SWITCH],
            vec!["--mock", SWITCH, profile],
            vec![SWITCH, profile, r"D:\other"],
            vec![SWITCH, "   "],
            vec!["--plan-profile-cleanup=C:\\Users\\fixture"],
        ] {
            assert!(plan_path(&args(&malformed)).is_err(), "{malformed:?}");
        }
        // A malformed invocation exits as an indeterminate keep instead of
        // starting the GUI inside an uninstall.
        assert_eq!(run_if_requested(&args(&[SWITCH])), Some(INDETERMINATE));
    }
}