//! Unclean-shutdown marker (`session-open.json`).
//!
//! The native host writes this document atomically when a real (non-mock)
//! session starts and removes it only after `Broker::shutdown` has run journal
//! recovery. Its presence at the next start therefore proves the previous host
//! did not reach that point: it crashed, was killed, or the machine lost power.
//! The marker is evidence only. It never gates a write and never causes one; a
//! boot with the marker but no pending journal record restores nothing.

use super::{
    platform_context,
    sidecar_file::{Sidecar, SidecarFile},
};
use serde_json::json;
use std::path::Path;

fn marker(root: &Path) -> Result<SidecarFile, String> {
    SidecarFile::new(root.to_path_buf(), Sidecar::SessionOpen)
}

/// Whether the previous session left a marker behind.
///
/// A readable document is unclean because a clean exit removes it. An
/// unreadable or unconstructable marker is treated as unclean too: the host
/// must never claim a clean predecessor it cannot prove.
pub fn previous_session_unclean(root: &Path) -> bool {
    match marker(root).and_then(|file| file.read()) {
        Ok(Some(_)) => true,
        Ok(None) => false,
        Err(_) => true,
    }
}

/// Atomically write this session's marker. Missing fields are never imagined:
/// the document records the session id, the wall clock the marker was opened
/// and the same instant as an ISO timestamp.
pub fn open_session(root: &Path, session_id: &str) -> Result<(), String> {
    let clock = platform_context::clock_snapshot().map_err(|error| error.to_string())?;
    let boot_time_ms = clock.now_ms.max(0.0) as u64;
    // Replace rather than transact: a corrupt predecessor must still be
    // overwritten, or every later boot would read the same broken marker.
    marker(root)?.replace(&json!({
        "sessionId": session_id,
        "bootTimeMs": boot_time_ms,
        "openedAt": clock.now_iso,
    }))
}

/// Remove the marker after a clean shutdown. Missing is success.
pub fn close_session(root: &Path) -> Result<(), String> {
    marker(root)?.remove()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Temp(std::path::PathBuf);
    impl Temp {
        fn new() -> Self {
            let root = std::env::temp_dir()
                .join(format!("arc-session-open-{:032x}", rand::random::<u128>()));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            if self.0.parent() == Some(std::env::temp_dir().as_path()) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }

    #[test]
    fn a_started_session_is_removed_only_by_a_clean_shutdown() {
        let temp = Temp::new();
        assert!(!previous_session_unclean(&temp.0), "no marker is a clean predecessor");
        open_session(&temp.0, "session-1").unwrap();
        assert!(previous_session_unclean(&temp.0), "a leftover marker is an unclean exit");
        let document: serde_json::Value = serde_json::from_slice(
            &fs::read(temp.0.join("session-open.json")).unwrap()).unwrap();
        assert_eq!(document["sessionId"], json!("session-1"));
        assert!(document["bootTimeMs"].as_u64().is_some());
        assert!(document["openedAt"].as_str().is_some_and(|text| text.ends_with('Z')));
        close_session(&temp.0).unwrap();
        assert!(!previous_session_unclean(&temp.0));
        close_session(&temp.0).unwrap(); // missing is success
    }

    #[test]
    fn an_unreadable_marker_fails_closed_and_is_never_overwritten_until_opened() {
        let temp = Temp::new();
        fs::write(temp.0.join("session-open.json"), b"not json").unwrap();
        assert!(previous_session_unclean(&temp.0), "unreadable still means not clean");
        open_session(&temp.0, "session-2").unwrap();
        assert!(previous_session_unclean(&temp.0), "the replacement marker is still present");
        close_session(&temp.0).unwrap();
        assert!(!previous_session_unclean(&temp.0));
    }
}
