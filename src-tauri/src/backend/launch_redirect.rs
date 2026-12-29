//! Early launch redirect guard (D2). A stale installed/portable-layout launch
//! must not claim the single-instance mutex or start the backend when a
//! strictly newer Arc Power is already registered: the registered candidate
//! (HKLM first, then HKCU) is relaunched with the original arguments and
//! this process exits before any of that happens. The decision logic is pure
//! and registry-free (readers injected) so unit tests need no registry or
//! hardware; production wiring in main.rs runs it after the internal-mode
//! dispatches (portable update, registry helper, installer, relaunch waiter),
//! which have already exited by then, and before the single-instance mutex and
//! Broker::start.
use std::path::{Path, PathBuf};

use super::update_release::parse_strict_version;

/// Set on the relaunched candidate so the guard never redirects twice.
/// The strictly-greater comparison already makes loops impossible; this
/// marker is belt-and-braces for a candidate whose reported version is
/// somehow greater than its own CARGO_PKG_VERSION.
pub const REDIRECT_MARKER_ENV: &str = "ARC_POWER_LAUNCH_REDIRECTED";
/// Present whenever the portable wrapper launched this process; a portable
/// layout is self-describing and must never be redirected.
pub const PORTABLE_ENV: &str = "PORTABLE_EXECUTABLE_FILE";
/// Legacy logon-mode argument: the native host no longer dispatches
/// `--boot-apply` (the boot worker is retired and packaged runs retire the
/// `ArcPowerBootApply` task), but a leftover task or the compatibility
/// service can still pass it, and such a launch must never be redirected.
/// Kept until the logon mode is gone for good.
pub const BOOT_APPLY_ARG: &str = "--boot-apply";
/// The NSIS per-machine uninstall registration (build/setup.nsi
/// UNINSTALL_KEY). The packaged host is 64-bit, so the default registry
/// view reads the same 64-bit key the setup wrote with SetRegView 64.
const UNINSTALL_SUBKEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Arc Power";
const INSTALL_LOCATION_VALUE: &str = "InstallLocation";
/// Existing mock/harness selectors (see lifecycle::mock_selected and
/// prepare_mock_environment): a harness launch must never be redirected.
const MOCK_FEATURESET_ENV: &str = "RID_MOCK_FEATURESET";
const MOCK_BACKEND_ENV: &str = "RID_BACKEND";
const MOCK_ROOT_ENV: &str = "ARC_POWER_TAURI_MOCK_ROOT";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegistryHive {
    Hklm,
    Hkcu,
}

/// One registered candidate: the executable its InstallLocation names and
/// that executable's FileVersion, or None when the version is unreadable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredCandidate {
    pub exe_path: PathBuf,
    pub file_version: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RedirectDecision {
    Continue,
    Redirect(PathBuf),
}

/// Everything the pure decision needs besides the registry candidates,
/// which are read lazily through the injected reader (HKLM first; HKCU is
/// only consulted when HKLM yields no redirect, and neither is consulted
/// at all under an exclusion).
pub struct LaunchRedirectInput<'a> {
    pub current_exe: &'a Path,
    pub current_version: &'a str,
    pub args: &'a [String],
    pub portable_env_present: bool,
    pub redirect_marker_set: bool,
    pub mock_env_present: bool,
    pub worker_invocation: bool,
}

/// Lexical Windows path normalization for comparison: separator-insensitive,
/// trailing-separator-insensitive, case-insensitive. No filesystem access.
fn normalize_windows_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_lowercase()
}

/// Decide whether this launch must hand off to a registered newer exe.
/// Redirect requires a candidate whose exe path differs from the running
/// exe, whose FileVersion is strict x.y.z (the Phase 1 parser shared with
/// update_release, u128 bound included), and which is strictly greater
/// than the strict-checked current version. Malformed, equal, older,
/// same-path, unreadable, excluded, or absent candidates never redirect;
/// an invalid HKLM candidate falls through to HKCU.
pub fn decide_redirect(
    input: &LaunchRedirectInput,
    read_candidate: &dyn Fn(RegistryHive) -> Option<RegisteredCandidate>,
) -> RedirectDecision {
    // Exclusions first, without touching the registry: an already-redirected
    // launch (loop guard), a portable-wrapper launch, a worker invocation,
    // and mock/harness launches always start this build as-is.
    if input.redirect_marker_set
        || input.portable_env_present
        || input.mock_env_present
        || input.worker_invocation
        || input.args.iter().any(|arg| arg == "--mock" || arg == BOOT_APPLY_ARG)
    {
        return RedirectDecision::Continue;
    }
    // The running build's own version must be strict x.y.z; a malformed
    // CARGO_PKG_VERSION can never justify a redirect.
    let Some(current) = parse_strict_version(input.current_version) else {
        return RedirectDecision::Continue;
    };
    let current_path = normalize_windows_path(input.current_exe);
    for hive in [RegistryHive::Hklm, RegistryHive::Hkcu] {
        let Some(candidate) = read_candidate(hive) else { continue; };
        if candidate.exe_path.as_os_str().is_empty() { continue; }
        if normalize_windows_path(&candidate.exe_path) == current_path { continue; }
        let Some(version) = candidate.file_version.as_deref().and_then(parse_strict_version) else {
            continue;
        };
        if version > current {
            return RedirectDecision::Redirect(candidate.exe_path);
        }
    }
    RedirectDecision::Continue
}

/// Outcome of the production early guard, for thin wiring in main.rs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchRedirectOutcome {
    Continue,
    Redirected,
    Failed(String),
}

/// Spawn the newer candidate detached, forwarding the original arguments
/// and marking the child so it does not redirect again. This process must
/// exit immediately after a successful spawn; the caller handles that.
fn spawn_redirect(candidate: &Path, args: &[String]) -> Result<(), String> {
    std::process::Command::new(candidate)
        .args(args)
        .env(REDIRECT_MARKER_ENV, "1")
        .spawn()
        .map(|_child| ())
        .map_err(|error| format!("failed to spawn newer Arc Power at {}: {error}", candidate.display()))
}

#[cfg(windows)]
fn read_exe_file_version(exe_path: &Path) -> Option<String> {
    if !exe_path.exists() {
        return None;
    }
    use std::io::Read;
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    // Same hardened PowerShell shape as native_sysinfo/stability_whea:
    // resolve the inbox host from %SystemRoot% (bare name only when the
    // variable is absent), create no console window, silence stdin/stderr,
    // and enforce a hard deadline so a wedged shell can never hold startup
    // open. Every failure path is None (candidate unreadable), never a
    // guessed version.
    let executable = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .map(|root| root.join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe"))
        .unwrap_or_else(|| PathBuf::from("powershell.exe"));
    let quoted = exe_path.to_string_lossy().replace('\'', "''");
    let script = format!("[Diagnostics.FileVersionInfo]::GetVersionInfo('{quoted}').FileVersion");
    let mut command = std::process::Command::new(executable);
    command
        .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mut child = command.spawn().ok()?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    // Drain stdout on a reader thread so the try_wait loop below can never
    // deadlock on a full pipe; a version string is a few dozen bytes.
    const MAX_VERSION_OUTPUT_BYTES: u64 = 4096;
    let reader = match std::thread::Builder::new().name("arc-power-launch-version".into()).spawn(move || {
        let mut output = Vec::new();
        let mut bounded = stdout.take(MAX_VERSION_OUTPUT_BYTES + 1);
        bounded.read_to_end(&mut output).ok().map(|_| output)
    }) {
        Ok(reader) => reader,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
    };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let output = reader.join().ok().flatten()?;
                if !status.success() || output.len() as u64 > MAX_VERSION_OUTPUT_BYTES {
                    return None;
                }
                let text = String::from_utf8_lossy(&output).trim().to_owned();
                return if text.is_empty() { None } else { Some(text) };
            }
            Ok(None) if started.elapsed() < Duration::from_secs(2) => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    }
}

#[cfg(not(windows))]
fn read_exe_file_version(_exe_path: &Path) -> Option<String> {
    None
}

/// Read one hive's registered candidate: InstallLocation joined with the
/// running executable's file name, plus that file's FileVersion.
#[cfg(windows)]
fn registered_candidate(hive: RegistryHive, current_exe: &Path) -> Option<RegisteredCandidate> {
    use winreg::{
        enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ},
        RegKey,
    };
    let root = RegKey::predef(match hive {
        RegistryHive::Hklm => HKEY_LOCAL_MACHINE,
        RegistryHive::Hkcu => HKEY_CURRENT_USER,
    });
    let key = root.open_subkey_with_flags(UNINSTALL_SUBKEY, KEY_READ).ok()?;
    let location: String = key.get_value(INSTALL_LOCATION_VALUE).ok()?;
    let location = location.trim().trim_matches('"').trim();
    if location.is_empty() {
        return None;
    }
    let exe_path = Path::new(location).join(current_exe.file_name()?);
    let file_version = read_exe_file_version(&exe_path);
    Some(RegisteredCandidate { exe_path, file_version })
}

#[cfg(not(windows))]
fn registered_candidate(_hive: RegistryHive, _current_exe: &Path) -> Option<RegisteredCandidate> {
    None
}

/// Production early guard: build the input from the real environment and
/// registry, decide, and spawn on redirect. Reads no registry at all when
/// an exclusion applies (the pure decision short-circuits first).
pub fn run_early_launch_redirect_guard(args: &[String]) -> LaunchRedirectOutcome {
    let current_exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(_) => return LaunchRedirectOutcome::Continue,
    };
    let input = LaunchRedirectInput {
        current_exe: &current_exe,
        current_version: env!("CARGO_PKG_VERSION"),
        args,
        portable_env_present: std::env::var_os(PORTABLE_ENV).is_some(),
        redirect_marker_set: std::env::var_os(REDIRECT_MARKER_ENV).is_some(),
        mock_env_present: std::env::var_os(MOCK_FEATURESET_ENV).is_some()
            || std::env::var(MOCK_BACKEND_ENV).as_deref() == Ok("mock")
            || std::env::var_os(MOCK_ROOT_ENV).is_some(),
        // Internal worker modes (portable update, registry helper,
        // installer handoff, relaunch waiter) dispatch and exit in main.rs
        // before this guard runs, so a launch reaching here is an ordinary
        // UI launch.
        worker_invocation: false,
    };
    match decide_redirect(&input, &|hive| registered_candidate(hive, &current_exe)) {
        RedirectDecision::Continue => LaunchRedirectOutcome::Continue,
        RedirectDecision::Redirect(candidate) => {
            eprintln!(
                "[launch-redirect] registered newer Arc Power at {} is strictly newer than {} ({}); relaunching there instead of starting the stale build",
                candidate.display(),
                current_exe.display(),
                input.current_version
            );
            match spawn_redirect(&candidate, args) {
                Ok(()) => LaunchRedirectOutcome::Redirected,
                Err(error) => LaunchRedirectOutcome::Failed(error),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const CURRENT_EXE: &str = r"C:\Program Files\Arc Power\Arc Power.exe";
    const OTHER_EXE: &str = r"C:\Program Files\Arc Power New\Arc Power.exe";

    fn candidate(exe: &str, version: Option<&str>) -> Option<RegisteredCandidate> {
        Some(RegisteredCandidate {
            exe_path: PathBuf::from(exe),
            file_version: version.map(str::to_owned),
        })
    }

    struct Fixture {
        reads: RefCell<Vec<RegistryHive>>,
        hklm: Option<RegisteredCandidate>,
        hkcu: Option<RegisteredCandidate>,
    }

    fn decide(
        current_version: &str,
        args: &[String],
        portable: bool,
        marker: bool,
        mock_env: bool,
        worker: bool,
        hklm: Option<RegisteredCandidate>,
        hkcu: Option<RegisteredCandidate>,
    ) -> (RedirectDecision, Vec<RegistryHive>) {
        let fixture = Fixture {
            reads: RefCell::new(Vec::new()),
            hklm,
            hkcu,
        };
        let input = LaunchRedirectInput {
            current_exe: Path::new(CURRENT_EXE),
            current_version,
            args,
            portable_env_present: portable,
            redirect_marker_set: marker,
            mock_env_present: mock_env,
            worker_invocation: worker,
        };
        let decision = decide_redirect(&input, &|hive| {
            fixture.reads.borrow_mut().push(hive);
            match hive {
                RegistryHive::Hklm => fixture.hklm.clone(),
                RegistryHive::Hkcu => fixture.hkcu.clone(),
            }
        });
        let reads = fixture.reads.borrow().clone();
        (decision, reads)
    }

    fn plain(hklm: Option<RegisteredCandidate>, hkcu: Option<RegisteredCandidate>) -> (RedirectDecision, Vec<RegistryHive>) {
        decide("1.4.0", &[], false, false, false, false, hklm, hkcu)
    }

    #[test]
    fn hklm_newer_redirects_without_consulting_hkcu() {
        let (decision, reads) = plain(candidate(OTHER_EXE, Some("1.5.0")), candidate(OTHER_EXE, Some("9.9.9")));
        assert_eq!(decision, RedirectDecision::Redirect(PathBuf::from(OTHER_EXE)));
        assert_eq!(reads, vec![RegistryHive::Hklm]);
    }

    #[test]
    fn hkcu_newer_redirects_when_hklm_absent_invalid_or_unreadable() {
        for hklm in [
            None,
            candidate(OTHER_EXE, Some("v1.5.0")),
            candidate(OTHER_EXE, Some("1.5.0.1")),
            candidate(OTHER_EXE, None),
        ] {
            let (decision, reads) = plain(hklm, candidate(OTHER_EXE, Some("1.5.0")));
            assert_eq!(decision, RedirectDecision::Redirect(PathBuf::from(OTHER_EXE)));
            assert_eq!(reads, vec![RegistryHive::Hklm, RegistryHive::Hkcu]);
        }
    }

    #[test]
    fn equal_older_and_absent_candidates_never_redirect() {
        for version in ["1.4.0", "1.3.9", "0.9.9"] {
            let (decision, _) = plain(candidate(OTHER_EXE, Some(version)), candidate(OTHER_EXE, Some(version)));
            assert_eq!(decision, RedirectDecision::Continue, "version {version}");
        }
        let (decision, reads) = plain(None, None);
        assert_eq!(decision, RedirectDecision::Continue);
        assert_eq!(reads, vec![RegistryHive::Hklm, RegistryHive::Hkcu]);
    }

    #[test]
    fn malformed_candidate_and_current_versions_never_redirect() {
        let malformed = [
            "v1.5.0", "", "1.5", "1.5.0.1", " 1.5.0", "1.5.0 ", "+1.5.0", "1.5.x",
            "340282366920938463463374607431768211456.0.0",
        ];
        for version in malformed {
            let (decision, _) = plain(candidate(OTHER_EXE, Some(version)), None);
            assert_eq!(decision, RedirectDecision::Continue, "candidate {version:?}");
        }
        let fifty_digits = "9".repeat(50);
        let (decision, _) = plain(candidate(OTHER_EXE, Some(&format!("{fifty_digits}.0.0"))), None);
        assert_eq!(decision, RedirectDecision::Continue);
        for current in ["v1.4.0", "", "1.4", "1.4.0.1", " 1.4.0"] {
            let (decision, reads) = decide(current, &[], false, false, false, false, candidate(OTHER_EXE, Some("9.9.9")), None);
            assert_eq!(decision, RedirectDecision::Continue, "current {current:?}");
            assert!(reads.is_empty(), "malformed current must not consult the registry");
        }
        // The u128 maximum itself is well-formed and redirects.
        let (decision, _) = plain(candidate(OTHER_EXE, Some("340282366920938463463374607431768211455.0.0")), None);
        assert_eq!(decision, RedirectDecision::Redirect(PathBuf::from(OTHER_EXE)));
    }

    #[test]
    fn same_normalized_path_never_redirects_but_falls_through() {
        let same_case_slashes = r"c:/program files/arc power/arc power.exe";
        let (decision, _) = plain(candidate(same_case_slashes, Some("9.9.9")), None);
        assert_eq!(decision, RedirectDecision::Continue);
        let (decision, reads) = plain(
            candidate(same_case_slashes, Some("9.9.9")),
            candidate(OTHER_EXE, Some("1.5.0")),
        );
        assert_eq!(decision, RedirectDecision::Redirect(PathBuf::from(OTHER_EXE)));
        assert_eq!(reads, vec![RegistryHive::Hklm, RegistryHive::Hkcu]);
    }

    #[test]
    fn every_exclusion_continues_without_consulting_the_registry() {
        let newer = || candidate(OTHER_EXE, Some("9.9.9"));
        // Each case carries the ACTUAL reads the decision performed through
        // the injected reader; every exclusion must continue with zero reads.
        let cases: Vec<(&str, (RedirectDecision, Vec<RegistryHive>))> = vec![
            ("marker already set", decide("1.4.0", &[], false, true, false, false, newer(), None)),
            ("portable env", decide("1.4.0", &[], true, false, false, false, newer(), None)),
            ("boot-apply arg", decide("1.4.0", &["--boot-apply".to_owned()], false, false, false, false, newer(), None)),
            ("worker invocation", decide("1.4.0", &[], false, false, false, true, newer(), None)),
            ("mock arg", decide("1.4.0", &["--mock".to_owned()], false, false, false, false, newer(), None)),
            ("mock env", decide("1.4.0", &[], false, false, true, false, newer(), None)),
        ];
        for (label, (decision, reads)) in cases {
            assert_eq!(decision, RedirectDecision::Continue, "{label} must not redirect");
            assert!(reads.is_empty(), "{label} must not consult the registry, read {reads:?}");
        }
    }

    #[test]
    fn spawning_a_missing_candidate_is_a_failure_never_a_silent_continue() {
        let result = spawn_redirect(Path::new(r"C:\no-such-arc-power-dir-xyz\Arc Power.exe"), &[]);
        assert!(result.is_err());
    }

    #[test]
    fn main_wires_the_guard_before_mutex_and_broker_start() {
        let source = include_str!("../main.rs");
        let main_start = source.find("fn main()").expect("main must exist");
        let body = &source[main_start..];
        let guard = body.find("run_early_launch_redirect_guard").expect("guard call must exist in main");
        let mutex = body.find("acquire_single_instance()").expect("mutex acquisition must exist in main");
        let broker = body.find("Broker::start").expect("broker start must exist in main");
        // Pin the whole ordering chain, not just the guard's position: the
        // guard must finish before the single-instance claim, and the claim
        // must precede the broker/backend start.
        assert!(guard < mutex, "guard must run before the single-instance mutex");
        assert!(mutex < broker, "the single-instance mutex must be claimed before Broker::start");
        // Every internal-mode dispatch runs (and exits) before the guard, so
        // worker invocations can never reach it.
        for dispatch in [
            "run_portable_update_if_requested",
            "registry_apply_helper::run_if_requested",
            "run_installer_if_requested",
            "run_relaunch_waiter",
        ] {
            let at = body.find(dispatch).unwrap_or_else(|| panic!("dispatch {dispatch} must exist in main"));
            assert!(at < guard, "dispatch {dispatch} must run before the guard");
        }
        // Exit mapping is pinned to the exact production mapping, inside the
        // guard-to-mutex slice.
        let redirected = body
            .find("LaunchRedirectOutcome::Redirected => std::process::exit(0)")
            .expect("successful redirect arm must exist in main");
        assert!(guard < redirected && redirected < mutex, "successful redirect spawn must exit 0 before the mutex");
        let failed = body.find("LaunchRedirectOutcome::Failed(error)").expect("failed arm must exist in main");
        assert!(guard < failed && failed < mutex, "the failure arm must sit between the guard and the mutex");
        assert!(
            body[failed..mutex].contains("std::process::exit(1)"),
            "redirect spawn failure must exit 1 before the mutex"
        );
        // The hardened PowerShell mechanisms are pinned at the source: the
        // production spawn is not unit-seamable, so removing the no-window
        // flag or the deadline would otherwise pass every decision test.
        let this = include_str!("launch_redirect.rs");
        // Only the production segment counts: the test literals below would
        // otherwise satisfy these pins by themselves.
        let production = this.split("#[cfg(test)]").next().expect("production segment must precede the tests");
        for mechanism in ["creation_flags(0x08000000)", "try_wait()", "Duration::from_secs(2)", "child.kill()"] {
            assert!(production.contains(mechanism), "hardened spawn mechanism {mechanism} must stay in production launch_redirect.rs");
        }
    }
}
