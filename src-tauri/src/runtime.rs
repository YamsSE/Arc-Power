use std::{
    fs::{self, File, OpenOptions},
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

// The native runtime installer was removed with the NSIS setup cutover. This
// module now holds the generated uninstall keep-list authority, the pure policy
// and the headless cleanup query the setup's uninstaller calls; it no longer
// installs anything.
#[allow(dead_code)]
#[path = "native_installer.rs"]
pub(crate) mod native_installer;



#[derive(Debug)]
pub struct CompatibilityRuntime { pub executable: PathBuf, pub app_argument: Option<PathBuf> }

fn checked(executable: PathBuf, app_argument: Option<PathBuf>) -> Result<CompatibilityRuntime, String> {
    if !executable.is_absolute() || !executable.is_file() || app_argument.as_ref().is_some_and(|path| !path.is_absolute() || !path.exists()) {
        return Err("The fixed Arc Power compatibility runtime is missing; rebuild or repair this installation".into());
    }
    Ok(CompatibilityRuntime { executable, app_argument })
}

fn discover_at(host: &Path, development_root: Option<&Path>, override_paths: Option<(PathBuf, PathBuf)>) -> Result<CompatibilityRuntime, String> {
    if let Some((executable, app)) = override_paths { return checked(executable, Some(app)); }
    if let Some(root) = development_root {
        return checked(root.join("node_modules/electron/dist/electron.exe"), Some(root.to_owned()));
    }
    let directory = host.parent().ok_or("Cannot locate native host directory")?.join("compatibility-backend");
    let archive = directory.join("resources/app.asar");
    if !archive.is_file() { return Err("Packaged compatibility-backend/resources/app.asar is missing".into()); }
    let packaged = directory.join("ArcPower.Backend.exe");
    if packaged.is_file() { checked(packaged, None) }
    else { checked(directory.join("electron.exe"), Some(archive)) }
}

pub fn discover() -> Result<CompatibilityRuntime, String> {
    let host = std::env::current_exe().map_err(|e| e.to_string())?;
    let root = if cfg!(debug_assertions) { Path::new(env!("CARGO_MANIFEST_DIR")).parent() } else { None };
    // Source-checkout overrides are development-only. A released host can run
    // only its fixed packaged compatibility-backend directory.
    let overrides = if cfg!(debug_assertions) {
        match (std::env::var_os("ARC_POWER_BROKER_EXECUTABLE"), std::env::var_os("ARC_POWER_BROKER_APP_PATH")) {
            (Some(executable), Some(app)) => Some((executable.into(), app.into())),
            (None, None) => None,
            _ => return Err("Both development compatibility runtime overrides must be supplied together".into()),
        }
    } else { None };
    discover_at(&host, root, overrides)
}

pub fn command(runtime: &CompatibilityRuntime) -> Command {
    let mut command = Command::new(&runtime.executable);
    if let Some(app) = &runtime.app_argument { command.arg(app); }
    #[cfg(windows)] {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command
}

pub fn run_boot_apply() -> Result<i32, String> {
    let runtime = discover()?;
    let status = command(&runtime).arg("--boot-apply")
        .env_remove("ELECTRON_RUN_AS_NODE")
        .env_remove("ARC_POWER_TAURI_SESSION").env_remove("ARC_POWER_TAURI_PIPE")
        .status().map_err(|e| format!("Cannot start the existing boot-apply service: {e}"))?;
    Ok(status.code().unwrap_or(1))
}

/// The portable updater helper runs from the already-loaded native host image,
/// waits for its parent to exit, then replaces the outer wrapper with a
/// receipt-verified release. It does not initialize Tauri or the compatibility
/// service.
pub fn run_portable_update_if_requested(args: &[String]) -> Result<Option<i32>, String> {
    if args.first().map(String::as_str) != Some("--portable-update") { return Ok(None); }
    if args.len() != 5 { return Err("Invalid portable update helper arguments".into()); }
    let parent_pid = args[1].parse::<u32>().ok().filter(|pid| *pid > 0 && *pid != std::process::id())
        .ok_or("Invalid portable update parent process ID")?;
    // Native NSIS portable entry points remain alive while their extracted
    // host runs. Retain that wrapper PID so replacement waits for the SFX image
    // itself to release its executable file lock as well as the app host.
    let wrapper_pid = std::env::var("ARC_POWER_PORTABLE_WRAPPER_PID").ok().map(|value| {
        value.parse::<u32>().ok().filter(|pid| *pid > 0 && *pid != parent_pid && *pid != std::process::id())
            .ok_or_else(|| "Invalid portable wrapper process ID".to_owned())
    }).transpose()?;
    let downloaded = PathBuf::from(&args[2]);
    let expected_digest = args[3].to_ascii_lowercase();
    let target = PathBuf::from(&args[4]);
    if !downloaded.is_absolute() || !target.is_absolute()
        || expected_digest.len() != 64
        || !expected_digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("Invalid portable update paths or digest".into());
    }
    if !target.extension().and_then(|extension| extension.to_str()).is_some_and(|extension| extension.eq_ignore_ascii_case("exe")) {
        return Err("Portable update target is not an executable".into());
    }
    let inherited_target = std::env::var_os("PORTABLE_EXECUTABLE_FILE").map(PathBuf::from)
        .ok_or("Portable wrapper identity is unavailable")?;
    if !same_windows_path(&target, &inherited_target) {
        return Err("Portable update target does not match the active wrapper".into());
    }
    let staging_root_path = std::env::temp_dir().join("arc-power-updates");
    reject_update_reparse(&staging_root_path)?;
    let staging_root = staging_root_path.canonicalize()
        .map_err(|_| "Portable update staging directory is unavailable")?;
    reject_update_reparse(&downloaded)?;
    let downloaded = downloaded.canonicalize().map_err(|_| "Downloaded portable update is unavailable")?;
    if !downloaded.starts_with(&staging_root)
        || downloaded.file_name().and_then(|name| name.to_str()).is_none_or(|name| !name.eq_ignore_ascii_case("Arc-Power_Portable.exe")) {
        return Err("Downloaded portable update is outside its fixed staging directory".into());
    }
    reject_update_reparse(&target)?;
    let target = target.canonicalize().map_err(|error| format!("Cannot resolve portable wrapper: {error}"))?;
    if downloaded == target { return Err("Downloaded portable update cannot replace itself".into()); }
    if hash_file(&downloaded)? != expected_digest { return Err("Downloaded update SHA-256 does not match its receipt".into()); }
    let downloaded_size = fs::metadata(&downloaded).map_err(|error| error.to_string())?.len();
    if downloaded_size == 0 || downloaded_size > 1024 * 1024 * 1024 { return Err("Downloaded portable update has an invalid size".into()); }

    if let Some(wrapper_pid) = wrapper_pid {
        // The NSIS script uses ExecWait for the host and exits only after that
        // child has terminated; the image-bound process handle is therefore
        // the complete handoff barrier for both processes.
        wait_portable_wrapper_exit(wrapper_pid, &target, Duration::from_secs(60))?;
    } else {
        // Compatibility with previous portable wrappers which do not publish
        // their own PID; those launchers do not keep their image open.
        crate::lifecycle::wait_process_exit(parent_pid, Duration::from_secs(60))?;
    }
    let parent = target.parent().ok_or("Portable wrapper has no parent directory")?;
    reject_update_reparse(parent)?;
    let stem = target.file_name().ok_or("Portable wrapper name is invalid")?.to_string_lossy();
    let staged = parent.join(format!("{stem}.arc-power-update-{parent_pid}.tmp"));
    let backup = parent.join(format!("{stem}.arc-power-backup-{parent_pid}.tmp"));
    if staged.exists() || backup.exists() { return Err("A previous portable update recovery file needs attention".into()); }
    let mut source = File::open(&downloaded).map_err(|error| error.to_string())?;
    let mut stage_file = OpenOptions::new().write(true).create_new(true).open(&staged)
        .map_err(|error| format!("Cannot stage portable update: {error}"))?;
    if let Err(error) = std::io::copy(&mut source, &mut stage_file) {
        let _ = fs::remove_file(&staged);
        return Err(format!("Cannot copy portable update: {error}"));
    }
    stage_file.sync_all().map_err(|error| format!("Cannot flush portable update: {error}"))?;
    drop(stage_file);
    if hash_file(&staged)? != expected_digest {
        let _ = fs::remove_file(&staged);
        return Err("Staged portable update failed SHA-256 verification".into());
    }

    if let Err(error) = fs::rename(&target, &backup) {
        let _ = fs::remove_file(&staged);
        return Err(format!("Cannot preserve the current portable wrapper: {error}"));
    }
    if let Err(error) = fs::rename(&staged, &target) {
        let restored = fs::rename(&backup, &target).is_ok();
        let _ = fs::remove_file(&staged);
        return Err(if restored {
            format!("Cannot install portable update; the previous wrapper was restored: {error}")
        } else {
            format!("Cannot install portable update and could not restore the previous wrapper; recovery file: {}", backup.display())
        });
    }
    let target_matches = hash_file(&target).is_ok_and(|digest| digest == expected_digest)
        && fs::metadata(&target).is_ok_and(|metadata| metadata.len() == downloaded_size);
    if !target_matches {
        let _ = fs::remove_file(&target);
        let restored = fs::rename(&backup, &target).is_ok();
        return Err(if restored {
            "Portable update replacement failed verification; the previous wrapper was restored".into()
        } else {
            format!("Portable update replacement failed verification; recovery file: {}", backup.display())
        });
    }

    let mut launch = Command::new(&target);
    launch.current_dir(parent).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)] {
        use std::os::windows::process::CommandExt;
        launch.creation_flags(0x00000008 | 0x00000200); // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
    }
    launch.env_remove("ARC_POWER_PORTABLE_WRAPPER_PID");
    if let Err(error) = launch.spawn() {
        let _ = fs::remove_file(&target);
        let restored = fs::rename(&backup, &target).is_ok();
        return Err(if restored {
            format!("Updated portable wrapper could not be relaunched; the previous wrapper was restored: {error}")
        } else {
            format!("Updated portable wrapper could not be relaunched; recovery file: {} ({error})", backup.display())
        });
    }
    fs::remove_file(&backup).map_err(|error| format!("Update succeeded, but the previous wrapper backup remains at {}: {error}", backup.display()))?;
    Ok(Some(0))
}

fn same_windows_path(left: &Path, right: &Path) -> bool {
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left.to_string_lossy().eq_ignore_ascii_case(&right.to_string_lossy()),
        _ => left.to_string_lossy().eq_ignore_ascii_case(&right.to_string_lossy()),
    }
}

fn reject_update_reparse(path: &Path) -> Result<(), String> {
    for ancestor in path.ancestors() {
        if !ancestor.exists() { continue; }
        let metadata = fs::symlink_metadata(ancestor).map_err(|error| format!("Cannot inspect update path: {error}"))?;
        #[cfg(windows)]
        let reparse = {
            use std::os::windows::fs::MetadataExt;
            metadata.file_attributes() & 0x400 != 0
        };
        #[cfg(not(windows))]
        let reparse = metadata.file_type().is_symlink();
        if reparse { return Err(format!("Update path contains a link or reparse point: {}", ancestor.display())); }
    }
    Ok(())
}

#[cfg(windows)]
fn wait_portable_wrapper_exit(pid: u32, expected_executable: &Path, timeout: Duration) -> Result<(), String> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, GetLastError, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0},
        System::Threading::{OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE},
    };
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            if GetLastError() == ERROR_INVALID_PARAMETER { return Ok(()); }
            return Err(format!("Cannot observe portable launcher process: {}", std::io::Error::last_os_error()));
        }
        let mut buffer = vec![0u16; 32768];
        let mut length = buffer.len() as u32;
        if QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut length) == 0 {
            CloseHandle(process);
            return Err(format!("Cannot verify portable launcher process: {}", std::io::Error::last_os_error()));
        }
        let image = PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length as usize]));
        if !same_windows_path(&image, expected_executable) {
            CloseHandle(process);
            return Err("Portable launcher process does not match the active wrapper".into());
        }
        let result = WaitForSingleObject(process, timeout.as_millis().min(u32::MAX as u128) as u32);
        CloseHandle(process);
        if result == WAIT_OBJECT_0 { Ok(()) }
        else { Err("Portable launcher did not exit within 60 seconds; update cancelled".into()) }
    }
}

#[cfg(not(windows))]
fn wait_portable_wrapper_exit(_pid: u32, _expected_executable: &Path, _timeout: Duration) -> Result<(), String> {
    Err("Portable wrapper updates require Windows".into())
}

fn hash_file(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut file = File::open(path).map_err(|error| error.to_string())?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|error| error.to_string())?;
        if read == 0 { break; }
        hash.update(&buffer[..read]);
    }
    Ok(hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect::<String>())
}

pub fn run_installer_if_requested(args: &[String]) -> Result<Option<i32>, String> {
    // The standard NSIS setup (build/setup.nsi) owns installation and removal.
    // A legacy registration may still invoke this host with `--uninstall`; do
    // not treat that as a normal launch, and point at the shipped uninstaller.
    if args.len() == 1 && args[0] == "--uninstall" {
        return Err("Arc Power is removed by uninstall.exe from its install folder, or from Apps & features".into());
    }
    let Some(mode) = crate::lifecycle::installer_mode(args)? else { return Ok(None); };
    match mode {
        crate::lifecycle::InstallerMode::ApplyUpdate { parent_pid, setup, install_dir } => {
            #[cfg(windows)]
            return run_nsis_installed_update(parent_pid, &setup, &install_dir).map(Some);
            #[cfg(not(windows))]
            return Err("Native installed updates require Windows".into());
        }
    }
}

#[cfg(windows)]
fn run_nsis_installed_update(parent_pid: u32, setup: &Path, install_dir: &Path) -> Result<i32, String> {
    match apply_nsis_installed_update(parent_pid, setup, install_dir) {
        Ok(()) => Ok(0),
        Err(error) => {
            crate::append_diagnostic("update.log", &format!("{} pid={} installed-update failed: {error}",
                crate::wall_clock_ms(), std::process::id()));
            let details = std::env::var_os("APPDATA").map(PathBuf::from)
                .map(|root| root.join("ArcPower").join("update.log"));
            let message = match details {
                Some(path) => format!("{error}\n\nDetails: {}", path.display()),
                None => error.clone(),
            };
            show_update_error(&message);
            Err(error)
        }
    }
}

/// The supervisor runs from a staged copy of this host in the update temp
/// folder, so it never holds the installed `Arc Power.exe` open while the NSIS
/// setup replaces it. It waits for this host to exit, runs the downloaded setup
/// silently against the registered install folder, and relaunches only when the
/// setup reports success.
#[cfg(windows)]
fn apply_nsis_installed_update(parent_pid: u32, setup: &Path, install_dir: &Path) -> Result<(), String> {
    validate_installed_update_setup(setup)?;
    reject_update_reparse(install_dir)?;
    let install_dir = install_dir.canonicalize()
        .map_err(|error| format!("Cannot resolve the registered Arc Power install folder: {error}"))?;
    if !install_dir.join("Arc Power.exe").is_file() {
        return Err(format!("Arc Power is not installed in the registered folder: {}", install_dir.display()));
    }
    crate::lifecycle::wait_process_exit(parent_pid, Duration::from_secs(60))?;
    let command_line = nsis_update_command_line(setup, &install_dir)?;
    crate::append_diagnostic("update.log", &format!("{} pid={} installed-update command: {command_line}",
        crate::wall_clock_ms(), std::process::id()));
    let status = nsis_update_command(setup, &install_dir)?
        .status()
        .map_err(|error| format!("Could not run Arc-Power_Installer.exe: {error}"))?;
    let outcome = complete_installed_update(status.code(), &install_dir, |executable| {
        relaunch_installed_app(executable, &install_dir)
    });
    if outcome.is_ok() {
        crate::append_diagnostic("update.log", &format!("{} pid={} installed-update succeeded",
            crate::wall_clock_ms(), std::process::id()));
    }
    outcome
}

#[cfg(windows)]
fn validate_installed_update_setup(setup: &Path) -> Result<(), String> {
    let root = std::env::temp_dir().join("arc-power-updates");
    reject_update_reparse(&root)?;
    let root = root.canonicalize()
        .map_err(|_| "The update staging folder is unavailable; download the update again")?;
    reject_update_reparse(setup)?;
    let setup = setup.canonicalize().map_err(|_| "The downloaded update setup is unavailable")?;
    if !setup.starts_with(&root) {
        return Err("The downloaded update setup is outside the fixed update staging folder".into());
    }
    if !setup.is_file() {
        return Err("The downloaded update setup is not a file".into());
    }
    Ok(())
}

/// NSIS consumes `/D=` itself: it must be the last argument and must not be
/// quoted, even when the install path contains spaces. `Command::arg` would
/// quote such a path, so the caller appends this argument with `raw_arg`.
#[cfg(windows)]
fn nsis_update_arguments(install_dir: &Path) -> Result<Vec<String>, String> {
    let install_dir = install_dir.to_str().ok_or("Arc Power install folder is not representable on the command line")?;
    if install_dir.chars().any(|character| matches!(character, '\0' | '\r' | '\n' | '"')) {
        return Err("Arc Power install folder cannot be passed to the setup".into());
    }
    Ok(vec!["/S".to_owned(), format!("/D={install_dir}")])
}

#[cfg(windows)]
fn nsis_update_command_line(setup: &Path, install_dir: &Path) -> Result<String, String> {
    let arguments = nsis_update_arguments(install_dir)?;
    let setup = setup.to_str().ok_or("Arc Power setup path is not representable on the command line")?;
    let setup = if setup.chars().any(char::is_whitespace) { format!("\"{setup}\"") } else { setup.to_owned() };
    Ok(format!("{setup} {}", arguments.join(" ")))
}

#[cfg(windows)]
fn nsis_update_command(setup: &Path, install_dir: &Path) -> Result<Command, String> {
    use std::os::windows::process::CommandExt;
    let arguments = nsis_update_arguments(install_dir)?;
    let mut command = Command::new(setup);
    command.arg(&arguments[0]);
    // Keep /D= unquoted and last: NSIS reads everything after it as the path.
    command.raw_arg(&arguments[1]);
    command.current_dir(std::env::temp_dir())
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .creation_flags(0x08000000); // CREATE_NO_WINDOW
    Ok(command)
}

/// A non-zero setup exit, or a missing installed executable after a zero exit,
/// is a failed update. The relaunch callback is only reached on success, so a
/// failed install never starts a dead binary.
#[cfg(windows)]
fn complete_installed_update(
    exit_code: Option<i32>,
    install_dir: &Path,
    relaunch: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let Some(code) = exit_code else {
        return Err("Arc Power Setup ended without an exit code; the update was not completed and Arc Power was not restarted".into());
    };
    if code != 0 {
        return Err(format!(
            "Arc Power Setup failed with exit code {code}; the update was not completed and Arc Power was not restarted. Run Arc-Power_Installer.exe again."
        ));
    }
    let executable = install_dir.join("Arc Power.exe");
    if !executable.is_file() {
        return Err(format!(
            "Arc Power Setup reported success but {} is missing; Arc Power was not restarted. Run Arc-Power_Installer.exe again.",
            executable.display()
        ));
    }
    relaunch(&executable).map_err(|error| format!(
        "Arc Power was updated but could not be restarted automatically: {error}. Start Arc Power from {}.",
        install_dir.display()
    ))
}

#[cfg(windows)]
fn relaunch_installed_app(executable: &Path, install_dir: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let mut launch = Command::new(executable);
    launch.current_dir(install_dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .env_remove("PORTABLE_EXECUTABLE_FILE")
        .env_remove("PORTABLE_EXECUTABLE_DIR")
        .env_remove("PORTABLE_EXECUTABLE_APP_FILENAME")
        .env_remove("ARC_POWER_TAURI_SESSION")
        .env_remove("ARC_POWER_TAURI_PIPE")
        .creation_flags(0x00000008 | 0x00000200); // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
    launch.spawn().map(|_| ()).map_err(|error| error.to_string())
}

#[cfg(windows)]
fn show_update_error(message: &str) {
    let title: Vec<u16> = "Arc Power update failed\0".encode_utf16().collect();
    let text: Vec<u16> = format!("{message}\0").encode_utf16().collect();
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), 0x00000010); }
}

pub fn show_portable_update_error(message: &str) {
    #[cfg(windows)] show_update_error(message);
    #[cfg(not(windows))] eprintln!("Arc Power update failed: {message}");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_fixture(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("ArcPower-Tauri-{tag}-{}", rand::random::<u128>()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[cfg(windows)]
    #[test]
    fn setup_arguments_are_silent_and_end_with_an_unquoted_d_directory() {
        let install_dir = Path::new(r"C:\Program Files\Arc Power");
        let arguments = nsis_update_arguments(install_dir).unwrap();
        assert_eq!(arguments, vec!["/S".to_owned(), r"/D=C:\Program Files\Arc Power".to_owned()]);
        assert_eq!(arguments.last().map(String::as_str), Some(r"/D=C:\Program Files\Arc Power"));
        assert!(!arguments.last().unwrap().contains('"'), "NSIS rejects a quoted /D=");
        assert!(!arguments.iter().any(|argument| argument.eq_ignore_ascii_case("/DESKTOPSHORTCUT")),
            "a silent update must not recreate a deleted desktop shortcut");
    }

    #[cfg(windows)]
    #[test]
    fn setup_command_line_quotes_the_setup_executable_but_not_the_d_directory() {
        let setup = Path::new(r"C:\Users\Tester\Arc Power\Arc-Power_Installer.exe");
        let line = nsis_update_command_line(setup, Path::new(r"C:\Program Files\Arc Power")).unwrap();
        assert_eq!(line, format!("\"{}\" /S /D=C:\\Program Files\\Arc Power", setup.display()));
        assert_eq!(line.matches('"').count(), 2, "only the executable path is quoted");
        assert!(line.ends_with(r"/D=C:\Program Files\Arc Power"));
        assert!(!line.contains("/DESKTOPSHORTCUT"));
    }

    #[cfg(windows)]
    #[test]
    fn setup_arguments_reject_an_unrepresentable_install_folder() {
        assert!(nsis_update_arguments(Path::new("C:\\Program Files\\Arc \"Power")).is_err());
        assert!(nsis_update_arguments(Path::new("C:\\Program Files\\Arc\nPower")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn failed_setup_exit_is_reported_without_relaunching() {
        let root = temp_fixture("Update-Exit");
        std::fs::write(root.join("Arc Power.exe"), b"app").unwrap();
        let mut relaunched = false;
        let error = complete_installed_update(Some(2), &root, |_| { relaunched = true; Ok(()) }).unwrap_err();
        assert!(error.contains("exit code 2"), "{error}");
        assert!(!relaunched, "a failed install must not start the old binary");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn successful_setup_exit_relaunches_the_installed_app() {
        let root = temp_fixture("Update-Success");
        let executable = root.join("Arc Power.exe");
        std::fs::write(&executable, b"app").unwrap();
        let mut launched = None;
        complete_installed_update(Some(0), &root, |path| {
            launched = Some(path.to_path_buf());
            Ok(())
        }).unwrap();
        assert_eq!(launched.as_deref(), Some(executable.as_path()));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn success_without_the_installed_executable_does_not_relaunch() {
        let root = temp_fixture("Update-Missing");
        let mut relaunched = false;
        let error = complete_installed_update(Some(0), &root, |_| { relaunched = true; Ok(()) }).unwrap_err();
        assert!(error.contains("missing"), "{error}");
        assert!(!relaunched);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn discovers_fixed_development_and_staged_distribution_without_executing_them() {
        let root = std::env::temp_dir().join(format!("ArcPower-Tauri-Discovery-Test-{}", rand::random::<u128>()));
        let development = root.join("checkout");
        let electron = development.join("node_modules/electron/dist/electron.exe");
        std::fs::create_dir_all(electron.parent().unwrap()).unwrap();
        std::fs::write(&electron, b"not an executable; discovery fixture only").unwrap();
        let host = root.join("host.exe");
        let found = discover_at(&host, Some(&development), None).unwrap();
        assert_eq!(found.executable, electron);
        assert_eq!(found.app_argument, Some(development.clone()));
        assert!(discover_at(&host, None, None).is_err());
        let backend = root.join("compatibility-backend");
        std::fs::create_dir_all(backend.join("resources")).unwrap();
        std::fs::write(backend.join("resources/app.asar"), b"archive fixture").unwrap();
        std::fs::write(backend.join("ArcPower.Backend.exe"), b"binary fixture").unwrap();
        let found = discover_at(&host, None, None).unwrap();
        assert_eq!(found.executable, backend.join("ArcPower.Backend.exe"));
        assert!(found.app_argument.is_none());
        // Remove only this exact fixture tree, with its resolved root checked.
        let resolved = root.canonicalize().unwrap();
        assert_eq!(resolved.parent().unwrap(), std::env::temp_dir().canonicalize().unwrap());
        assert!(resolved.file_name().unwrap().to_str().unwrap().starts_with("ArcPower-Tauri-Discovery-Test-"));
        std::fs::remove_dir_all(resolved).unwrap();
    }
}
