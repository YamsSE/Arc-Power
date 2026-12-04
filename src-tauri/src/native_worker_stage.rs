//! Protected worker staging sequence. No Windows adapter is connected yet.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Principal { System, Administrators, Other }

/// `allow` means a simple, unconditional, effective allow ACE; all other ACE
/// types and flags must be represented as false by a future Windows parser.
#[derive(Clone, Debug)]
pub(crate) struct Ace { pub principal: Principal, pub allow: bool, pub inherited: bool }

/// Conservative policy for a separately created staging object, not a general
/// Windows access check. `dacl_present` must mean present AND non-null. No
/// descriptor parser exists: this does not establish an ACL, check ancestors,
/// or authorize staging.
pub(crate) fn strict_protected_acl(owner: Principal, dacl_present: bool, protected: bool, aces: &[Ace]) -> bool {
    if owner == Principal::Other || !dacl_present || !protected || aces.is_empty() { return false; }
    let mut system = false;
    let mut administrators = false;
    for ace in aces {
        if !ace.allow || ace.inherited { return false; }
        match ace.principal {
            Principal::System => system = true,
            Principal::Administrators => administrators = true,
            Principal::Other => return false,
        }
    }
    system && administrators
}

/// Security-critical OS boundary for a future adapter. Root must be the fixed
/// administrator-protected staging directory, with owner/DACL and every parent
/// checked without following reparse points. Copy must be create-new, confined
/// to that root and protected from replacement; verification must compare open
/// image handles, not trust a writable hash or marker. Parent must be an
/// inherited waitable handle to this process. Spawn must pass only explicitly
/// selected handles and keep the worker unable to delete without a separate
/// authenticated commit, even when stop_worker fails. A ready acknowledgement
/// must be bound to the actual spawned worker and inherited channel.
///
/// These are requirements, not claims: there is no Windows implementation and
/// this sequence is not connected to the production uninstall guard.
pub(crate) trait ProtectedWorkerIo {
    type Root;
    type Image;
    type Parent;
    type Worker;
    fn open_protected_root(&mut self) -> Result<Self::Root, String>;
    fn stage_current_image(&mut self, root: &Self::Root) -> Result<Self::Image, String>;
    fn verify_staged_image(&mut self, root: &Self::Root, image: &Self::Image) -> Result<(), String>;
    fn acquire_parent_handle(&mut self) -> Result<Self::Parent, String>;
    fn spawn_worker(&mut self, root: &Self::Root, image: &Self::Image, parent: &Self::Parent) -> Result<Self::Worker, String>;
    fn authenticate_ready(&mut self, worker: &mut Self::Worker) -> Result<(), String>;
    fn stop_worker(&mut self, worker: &mut Self::Worker) -> Result<(), String>;
}

/// Prepare and acknowledge an uncommitted worker; this does not authorize
/// cleanup. The caller must keep the protected artifact and recovery entry on
/// failure, and must not close the parent before an independently secured commit.
pub(crate) fn stage_and_start<I: ProtectedWorkerIo>(io: &mut I) -> Result<I::Worker, String> {
    let root = io.open_protected_root()?;
    let image = io.stage_current_image(&root)?;
    io.verify_staged_image(&root, &image)?;
    let parent = io.acquire_parent_handle()?;
    let mut worker = io.spawn_worker(&root, &image, &parent)?;
    if let Err(error) = io.authenticate_ready(&mut worker) {
        return match io.stop_worker(&mut worker) {
            Ok(()) => Err(error),
            Err(stop) => Err(format!("{error}; could not stop uncommitted worker: {stop}")),
        };
    }
    Ok(worker)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake { fail: Option<&'static str>, calls: Vec<&'static str>, stop_fails: bool, unrelated: bool }
    impl Fake {
        fn step(&mut self, name: &'static str) -> Result<(), String> {
            self.calls.push(name); if self.fail == Some(name) { Err(format!("{name} failed")) } else { Ok(()) }
        }
    }
    impl ProtectedWorkerIo for Fake {
        type Root = (); type Image = (); type Parent = (); type Worker = ();
        fn open_protected_root(&mut self) -> Result<(), String> { self.step("root") }
        fn stage_current_image(&mut self, _: &()) -> Result<(), String> { self.step("copy") }
        fn verify_staged_image(&mut self, _: &(), _: &()) -> Result<(), String> { self.step("verify") }
        fn acquire_parent_handle(&mut self) -> Result<(), String> { self.step("parent") }
        fn spawn_worker(&mut self, _: &(), _: &(), _: &()) -> Result<(), String> { self.step("spawn") }
        fn authenticate_ready(&mut self, _: &mut ()) -> Result<(), String> { self.step("ready") }
        fn stop_worker(&mut self, _: &mut ()) -> Result<(), String> {
            self.calls.push("stop"); if self.stop_fails { Err("stop failed".into()) } else { Ok(()) }
        }
    }
    #[test]
    fn preflight_failures_never_launch_and_readiness_failure_stops_worker() {
        for failed in ["root", "copy", "verify", "parent", "spawn", "ready"] {
            let mut io = Fake { fail: Some(failed), unrelated: true, ..Default::default() };
            assert!(stage_and_start(&mut io).is_err());
            assert!(io.unrelated);
            assert_eq!(io.calls.contains(&"spawn"), matches!(failed, "spawn" | "ready"));
            assert_eq!(io.calls.contains(&"stop"), failed == "ready");
        }
        let mut io = Fake { fail: Some("ready"), stop_fails: true, ..Default::default() };
        let error = stage_and_start(&mut io).unwrap_err();
        assert!(error.contains("ready failed") && error.contains("stop failed"));
        let mut io = Fake::default();
        assert!(stage_and_start(&mut io).is_ok());
        assert_eq!(io.calls, ["root", "copy", "verify", "parent", "spawn", "ready"]);
    }

    #[test]
    fn acl_policy_rejects_untrusted_or_ambiguous_descriptors() {
        use Principal::{Administrators as A, Other as O, System as S};
        let good = vec![Ace { principal: S, allow: true, inherited: false }, Ace { principal: A, allow: true, inherited: false }];
        assert!(strict_protected_acl(S, true, true, &good));
        assert!(!strict_protected_acl(O, true, true, &good));
        assert!(!strict_protected_acl(S, false, true, &good));
        assert!(!strict_protected_acl(S, true, false, &good));
        let mut extra = good.clone(); extra.push(Ace { principal: O, allow: true, inherited: false });
        assert!(!strict_protected_acl(S, true, true, &extra));
        let mut inherited = good.clone(); inherited[0].inherited = true;
        assert!(!strict_protected_acl(S, true, true, &inherited));
        let mut deny = good; deny[0].allow = false;
        assert!(!strict_protected_acl(S, true, true, &deny));
        assert!(!strict_protected_acl(S, true, true, &[]));
    }
}
