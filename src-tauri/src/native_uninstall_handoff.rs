//! Handshake policy for the detached uninstall worker.

/// The legacy worker executes a script from user-writable temp with elevation
/// and cannot safely recover from partial deletion. Never launch it.
pub(crate) fn ensure_safe_uninstall() -> Result<(), String> {
    Err("Automatic removal is unavailable because a safe recovery worker is not available. This attempt removed nothing and did not change the Windows uninstall registration, Arc Power files, profiles or recordings. Previous attempts may have changed them. Keep the remaining items; do not run old removal or recovery scripts or delete folders. Contact Arc Power support for help identifying verified Arc Power files.".into())
}

/// Inputs must be canonical paths whose components were checked for reparse
/// points. Those checks are not atomic. Matching path strings is necessary but
/// is not provenance, confinement or ACL proof and does not authorize deletion.
pub(crate) fn verify_install_identity(
    registered: Option<&str>, directory: &str, running_image: &str, expected_image: &str,
) -> Result<(), String> {
    if directory.is_empty() || !registered.is_some_and(|path| !path.is_empty() && path.eq_ignore_ascii_case(directory)) {
        return Err("The registered Arc Power installation does not match this folder".into());
    }
    if running_image.is_empty() || expected_image.is_empty() || !running_image.eq_ignore_ascii_case(expected_image) {
        return Err("Arc Power removal must run from the registered executable".into());
    }
    Ok(())
}

/// Paths must already be absolute, canonical and checked for reparse points.
/// This is a preflight, not an atomic filesystem confinement guarantee.
pub(crate) fn validate_removal_target(
    target: &std::path::Path, protected_roots: &[&std::path::Path],
) -> Result<(), String> {
    fn same(a: &std::path::Path, b: &std::path::Path) -> bool {
        a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
    }
    if !target.is_absolute() || target.parent().is_none()
        || target.parent().is_some_and(|parent| parent.parent().is_none())
        || protected_roots.iter().any(|root| {
            root.ancestors().any(|ancestor| same(target, ancestor))
        })
        || protected_roots.first().is_none_or(|system| {
            target.ancestors().any(|ancestor| same(ancestor, system))
        })
    {
        return Err("The registered installation is a protected system location".into());
    }
    Ok(())
}

/// A marker is meaningful only while the child that owns it is still alive.
/// `poll` checks the child before accepting its acknowledgement; `pause` is
/// injected so failure and timeout can be tested without real processes.
pub(crate) fn wait_for_ack(
    mut poll: impl FnMut() -> Result<(bool, bool), String>,
    mut pause: impl FnMut(),
    attempts: usize,
) -> Result<(), String> {
    for _ in 0..attempts {
        let (alive, acknowledged) = poll()?;
        if !alive { return Err("The Arc Power removal helper exited before starting".into()); }
        if acknowledged { return Ok(()); }
        pause();
    }
    Err("The Arc Power removal helper did not acknowledge startup".into())
}

pub(crate) fn start_and_wait<C>(
    start: impl FnOnce() -> Result<C, String>,
    mut poll: impl FnMut(&mut C) -> Result<(bool, bool), String>,
    pause: impl FnMut(),
    mut stop: impl FnMut(&mut C),
    attempts: usize,
) -> Result<C, String> {
    let mut child = start()?;
    match wait_for_ack(|| poll(&mut child), pause, attempts) {
        Ok(()) => Ok(child),
        Err(error) => { stop(&mut child); Err(error) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_directory_and_running_image_must_match() {
        let dir = r"\\?\C:\Program Files\Arc Power";
        let exe = r"\\?\C:\Program Files\Arc Power\Arc Power.exe";
        assert!(verify_install_identity(Some(dir), dir, exe, exe).is_ok());
        assert!(verify_install_identity(None, dir, exe, exe).is_err());
        assert!(verify_install_identity(Some(r"\\?\C:\Other"), dir, exe, exe).is_err());
        assert!(verify_install_identity(Some(dir), dir, r"\\?\C:\Other\Arc Power.exe", exe).is_err());
        assert!(verify_install_identity(Some(""), "", "", "").is_err());
    }

    #[test]
    fn removal_target_must_not_be_root_system_or_system_ancestor() {
        let system = std::path::Path::new(r"C:\Windows");
        let program_files = std::path::Path::new(r"C:\Program Files");
        assert!(validate_removal_target(std::path::Path::new(r"C:\Program Files\Arc Power"), &[system, program_files]).is_ok());
        for target in [r"C:\", r"C:\Windows", r"C:\Windows\System32", r"C:\Program Files"] {
            assert!(validate_removal_target(std::path::Path::new(target), &[system, program_files]).is_err(), "{target}");
        }
    }

    #[test]
    fn unsafe_cleanup_is_refused_with_recovery_guidance() {
        let error = ensure_safe_uninstall().unwrap_err();
        assert!(error.contains("This attempt removed nothing"));
        assert!(error.contains("Windows uninstall registration, Arc Power files, profiles or recordings"));
        assert!(error.contains("Previous attempts may have changed them"));
        assert!(error.contains("Contact Arc Power support"));
    }

    #[test]
    fn handoff_requires_a_live_acknowledged_child_and_fails_closed() {
        let mut polls = 0;
        assert!(wait_for_ack(|| { polls += 1; Ok((true, polls == 3)) }, || {}, 4).is_ok());
        assert!(wait_for_ack(|| Ok((false, true)), || {}, 2).is_err());
        assert!(wait_for_ack(|| Ok((true, false)), || {}, 2).is_err());
        assert!(wait_for_ack(|| Err("child query failed".into()), || {}, 2).is_err());
    }

    #[test]
    fn fake_spawn_failure_and_timeout_never_commit_handoff() {
        use std::cell::Cell;
        let stopped = Cell::new(false);
        let spawn_failure = start_and_wait(|| Err::<(), _>("spawn failed".into()), |_| Ok((true, true)), || {}, |_| stopped.set(true), 2);
        assert!(spawn_failure.is_err());
        assert!(!stopped.get());
        let timeout = start_and_wait(|| Ok(()), |_| Ok((true, false)), || {}, |_| stopped.set(true), 2);
        assert!(timeout.is_err());
        assert!(stopped.get());
    }
}
