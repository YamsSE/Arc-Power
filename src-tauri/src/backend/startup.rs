//! Native Windows startup registration. Dev builds use the HKCU Run value;
//! packaged builds use the explicitly elevated per-user logon task so Windows
//! can launch the administrator-manifest host reliably at logon.
use super::{native_store::NativeStore, native_system::BuildKind};
use serde_json::{json, Map, Value};
use std::{io::Write, path::{Path, PathBuf}};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use winreg::{
    enums::{HKEY_CURRENT_USER, KEY_SET_VALUE, REG_EXPAND_SZ, REG_SZ},
    RegKey, RegValue,
};

const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "ArcPower";
const TASK_NAME: &str = "ArcPowerStartup";
/// Folder names that hold build output or a per-release artifact. A startup
/// registration pointing into one survives only until the next build or a
/// cleanup, so it must not be created there.
const BUILD_ARTIFACT_SEGMENTS: &[&str] = &["dist", "dist-tauri", "tauri-dist", "preview-dist"];
/// The date-stamped artifact folders look like `arcpower-1.4.0-native-20261205-fresh`.
const BUILD_ARTIFACT_PREFIX: &str = "arcpower-";
const BOOT_APPLY_TASK_NAME: &str = "ArcPowerBootApply";
const LEGACY_TASK_NAMES: &[&str] = &["ArcPowerAppOnBoot", "ArcPowerApplyOnBoot"];
const LEGACY_RUN_VALUES: &[&str] = &["Arc Power"];

#[derive(Clone, Debug)]
pub struct LegacyRegistrationSnapshot {
    run_values: Vec<(&'static str, Option<(String, String)>)>,
    tasks: Vec<(&'static str, Option<Vec<u8>>)>,
}

struct Registration {
    /// The entry names this build's own executable.
    value_exists: bool,
    /// Any entry exists in this kind's location, whatever it names.
    entry_exists: bool,
    /// The registered executable text, when an entry exists.
    target: Option<String>,
}

fn command(program: &str, args: &[&str]) -> Result<Output, String> {
    let mut command = Command::new(program);
    command.args(args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command.output().map_err(|error| error.to_string())
}

/// Decode output from `reg`/`schtasks`. They write UTF-16 on some paths and,
/// otherwise, the console **OEM code page** (936, 932, 850, ...), which is not
/// valid UTF-8 — decoding it as UTF-8 produced the mojibake users saw in error
/// toasts on CJK installs.
pub(crate) fn decode_console(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xff, 0xfe]) {
        let units: Vec<u16> = bytes[2..].chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.len() >= 2 && bytes[0] != 0 && bytes[1] == 0 {
        let units: Vec<u16> = bytes.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
        return String::from_utf16_lossy(&units);
    }
    if let Ok(text) = std::str::from_utf8(bytes) { return text.to_owned(); }
    #[cfg(windows)]
    if let Some(text) = decode_oem(bytes) { return text; }
    String::from_utf8_lossy(bytes).into_owned()
}

/// Decode a byte string that is in the system's OEM code page.
#[cfg(windows)]
fn decode_oem(bytes: &[u8]) -> Option<String> {
    use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_OEMCP};
    let length = i32::try_from(bytes.len()).ok()?;
    if length == 0 { return None; }
    let units = unsafe { MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), length, std::ptr::null_mut(), 0) };
    if units <= 0 { return None; }
    let mut buffer = vec![0u16; units as usize];
    let written = unsafe { MultiByteToWideChar(CP_OEMCP, 0, bytes.as_ptr(), length, buffer.as_mut_ptr(), units) };
    if written <= 0 { return None; }
    buffer.truncate(written as usize);
    Some(String::from_utf16_lossy(&buffer))
}

fn build_run_value(exec: &Path) -> String { format!("\"{}\"", exec.to_string_lossy()) }

/// Read one HKCU Run value straight from the registry. Using the registry API
/// (instead of `reg.exe`) removes every dependency on the system language and
/// console code page.
fn run_value(name: &str) -> Result<Option<String>, String> {
    let key = match RegKey::predef(HKEY_CURRENT_USER).open_subkey(RUN_SUBKEY) {
        Ok(key) => key,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("startup-get: could not open the Run key: {error}")),
    };
    match key.get_value::<String, _>(name) {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("startup-get: could not read {name}: {error}")),
    }
}

fn write_run_value(name: &str, value: &str) -> Result<(), String> {
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN_SUBKEY)
        .map_err(|error| format!("startup-set: could not open the Run key: {error}"))?;
    key.set_value(name, &value).map_err(|error| format!("startup-set: could not write {name}: {error}"))
}

/// Removing an absent value is success: that is the state the caller wants.
fn remove_run_value(name: &str) -> Result<(), String> {
    let key = match RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(RUN_SUBKEY, KEY_SET_VALUE) {
        Ok(key) => key,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("startup-set: could not open the Run key: {error}")),
    };
    match key.delete_value(name) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("startup-set: Run cleanup failed: {error}")),
    }
}

fn read_run(exec: &Path) -> Result<Registration, String> {
    let value = run_value(RUN_VALUE)?;
    let matches = value.as_deref().is_some_and(|value| {
        normalized_path(value).eq_ignore_ascii_case(&normalized_path(&exec.to_string_lossy()))
    });
    Ok(Registration { value_exists: matches, entry_exists: value.is_some(), target: value })
}

/// Whether the merged settings intent needs a startup registration at all.
/// One registration serves both toggles, so either intent asks for it.
pub fn registration_wanted(
    start_with_windows: bool, oc_on_boot: bool, has_active_profile: bool,
) -> bool {
    start_with_windows || (oc_on_boot && has_active_profile)
}

/// Somewhere a startup registration cannot survive. A legitimately registered
/// portable copy at a fixed folder is fine; only these locations are refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisposableLocation {
    /// The user's temporary directory, for example a self-extractor's staging
    /// folder or a "run from a zip" extraction.
    Temp,
    /// Build output: a dist folder or a date-stamped per-release artifact.
    BuildArtifact,
    /// A removable drive, which is absent on the next logon.
    Removable,
    /// A network or UNC share, which may be unavailable or slow at logon.
    Network,
}

impl DisposableLocation {
    /// Stable token for the renderer's startup hint.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Temp => "temp",
            Self::BuildArtifact => "build-folder",
            Self::Removable => "removable-drive",
            Self::Network => "network-drive",
        }
    }

    /// The refusal a user sees when they enable startup from such a location.
    pub fn refusal(self) -> &'static str {
        match self {
            Self::Temp | Self::BuildArtifact =>
                "Arc Power is running from a temporary or build folder, so it will not register to start with Windows. Move it to a permanent folder or install Arc Power, then enable startup again.",
            Self::Removable | Self::Network =>
                "Arc Power is running from a removable or network drive, so it will not register to start with Windows. Copy it to a local drive or install Arc Power, then enable startup again.",
        }
    }
}

/// The executable a logon registration uses, plus the refusal when that
/// executable lives where a registration cannot survive.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LogonPlan {
    executable: PathBuf,
    refusal: Option<DisposableLocation>,
}

/// Choose and vet the executable a logon registration would use.
///
/// A portable build runs from the self-extractor's temporary folder, so the
/// stable location is the wrapper the user launched
/// (`PORTABLE_EXECUTABLE_FILE`), never `current_exe()`. An installed build is
/// already running from its own fixed program path, which survives an update.
/// The result stays pure so the rule is provable without a registry, a task or
/// a real drive.
fn plan_logon(
    kind: BuildKind, current: &Path, portable_wrapper: Option<&Path>, temp: Option<&Path>,
    drive_type: impl Fn(char) -> u32,
) -> LogonPlan {
    let executable = match kind {
        BuildKind::Portable => portable_wrapper.unwrap_or(current),
        BuildKind::Dev | BuildKind::Installed => current,
    };
    LogonPlan {
        executable: executable.to_owned(),
        refusal: transient_location(executable, temp, drive_type),
    }
}

/// Describe why an executable must not be registered for logon launch.
fn transient_location(
    path: &Path, temp: Option<&Path>, drive_type: impl Fn(char) -> u32,
) -> Option<DisposableLocation> {
    let text = path.to_string_lossy();
    // A UNC share is unreachable whenever the machine is offline or the server
    // is slow, which is exactly what logon cannot afford. The extended-length
    // spelling of the same share counts too.
    let network = text.starts_with(r"\\?\UNC\")
        || (text.starts_with(r"\\") && !text.starts_with(r"\\?\"));
    if network {
        return Some(DisposableLocation::Network);
    }
    if network {
        return Some(DisposableLocation::Network);
    }
    if temp.is_some_and(|temp| is_under(path, temp)) {
        return Some(DisposableLocation::Temp);
    }
    if let Some(letter) = drive_letter(&text) {
        // DRIVE_REMOVABLE(2) and DRIVE_REMOTE(4) both vanish or stall at logon.
        match drive_type(letter) {
            2 => return Some(DisposableLocation::Removable),
            4 => return Some(DisposableLocation::Network),
            _ => {}
        }
    }
    if path.components().any(|component| match component {
        std::path::Component::Normal(name) => is_build_artifact(&name.to_string_lossy()),
        _ => false,
    }) {
        return Some(DisposableLocation::BuildArtifact);
    }
    None
}

/// Compare component-wise so `C:\Temp2\app.exe` is not under `C:\Temp`.
fn is_under(path: &Path, root: &Path) -> bool {
    let mut components = path.components();
    for root_component in root.components() {
        let Some(component) = components.next() else { return false; };
        if !component.as_os_str().to_string_lossy()
            .eq_ignore_ascii_case(&root_component.as_os_str().to_string_lossy())
        {
            return false;
        }
    }
    true
}

/// The drive letter of a local path, with or without an extended-length prefix.
fn drive_letter(value: &str) -> Option<char> {
    let value = value.strip_prefix(r"\\?\").unwrap_or(value);
    let mut chars = value.chars();
    let letter = chars.next()?;
    if !letter.is_ascii_alphabetic() || chars.next() != Some(':') { return None; }
    Some(letter.to_ascii_uppercase())
}

fn is_build_artifact(segment: &str) -> bool {
    let segment = segment.to_ascii_lowercase();
    if BUILD_ARTIFACT_SEGMENTS.contains(&segment.as_str()) { return true; }
    segment.strip_prefix(BUILD_ARTIFACT_PREFIX)
        .is_some_and(|rest| rest.starts_with(|character: char| character.is_ascii_digit()))
}

#[cfg(windows)]
fn own_drive_type(letter: char) -> u32 {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    let root: Vec<u16> = format!("{letter}:\\").encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { GetDriveTypeW(root.as_ptr()) }
}

#[cfg(not(windows))]
fn own_drive_type(_letter: char) -> u32 { 0 }

fn current_executable() -> Result<PathBuf, String> {
    let current = std::env::current_exe().map_err(|error| error.to_string())?;
    dunce::canonicalize(&current)
        .map_err(|_| format!("Cannot resolve the Arc Power executable at {}", current.display()))
}

/// Resolve the executable and its vetting from this process's own context.
fn logon_plan(kind: BuildKind) -> Result<LogonPlan, String> {
    let current = current_executable()?;
    let wrapper = std::env::var_os("PORTABLE_EXECUTABLE_FILE").map(PathBuf::from)
        .filter(|path| path.is_file())
        .and_then(|path| dunce::canonicalize(path).ok());
    Ok(plan_logon(kind, &current, wrapper.as_deref(), Some(&std::env::temp_dir()), own_drive_type))
}

/// `reg` and `schtasks` localize their error text, so "the value/task does not
/// exist" cannot be matched by English words. Both tools return exit code 1
/// when the requested value or task is absent, which is the dependable signal
/// on every display language.
fn exit_code_is_missing(code: Option<i32>) -> bool { code == Some(1) }

fn query_found_nothing(output: &Output) -> bool {
    // Exit code 1 means "the requested value/task is not present"; the text it
    // prints alongside is localized (German: "Das System kann die angegebene
    // Datei nicht finden"), so it must not be part of the decision.
    exit_code_is_missing(output.status.code())
}

fn xml_text(xml: &str, tag: &str) -> Option<String> {
    let start = xml.find(&format!("<{tag}>"))? + tag.len() + 2;
    let end = xml[start..].find(&format!("</{tag}>"))? + start;
    Some(xml[start..end].trim()
        .replace("&quot;", "\"").replace("&apos;", "'").replace("&lt;", "<")
        .replace("&gt;", ">").replace("&amp;", "&"))
}

fn task_enabled(xml: &str) -> bool {
    // Trigger and task settings each have an Enabled element. Only the latter
    // describes whether Task Scheduler will run the task at all.
    xml_text(xml, "Settings")
        .and_then(|settings| xml_text(&settings, "Enabled"))
        .map(|value| !value.eq_ignore_ascii_case("false"))
        .unwrap_or(true)
}

/// One spelling of a Windows path, ready for comparison. Windows and
/// `schtasks` accept a quote pair, an extended-length (`\\?\`) prefix and a
/// trailing separator around the same file, so none of them may decide whether
/// a registration matches. The caller compares case-insensitively because
/// Windows paths are.
fn normalized_path(value: &str) -> String {
    let trimmed = value.trim();
    let unquoted = if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };
    let unquoted = unquoted.trim();
    let without_prefix = match unquoted.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => unquoted.strip_prefix(r"\\?\").unwrap_or(unquoted).to_owned(),
    };
    without_prefix.trim_end_matches(['\\', '/']).to_owned()
}

/// Does the task XML describe this executable and nothing else? A different
/// executable must still be rejected, and a task that carries its own arguments
/// is not the bare logon launch this code creates.
fn task_registration_matches(xml: &str, exec: &Path) -> bool {
    let command = xml_text(xml, "Command").unwrap_or_default();
    let arguments = xml_text(xml, "Arguments").unwrap_or_default();
    let enabled = task_enabled(xml)
        && xml_text(xml, "Enabled").map(|value| !value.eq_ignore_ascii_case("false")).unwrap_or(true);
    enabled
        && !command.trim().is_empty()
        && normalized_path(&command).eq_ignore_ascii_case(&normalized_path(&exec.to_string_lossy()))
        && arguments.trim().is_empty()
}

fn read_task(exec: &Path) -> Result<Registration, String> {
    let output = command("schtasks", &["/query", "/tn", TASK_NAME, "/xml"])?;
    if !output.status.success() {
        if query_found_nothing(&output) {
            return Ok(Registration { value_exists: false, entry_exists: false, target: None });
        }
        return Err(format!("startup-get: task query failed: {}", decode_console(&output.stderr).trim()));
    }
    let xml = decode_console(&output.stdout);
    // Retain the existing first-Enabled check as well: it commonly reflects
    // the logon trigger, which can independently be disabled.
    let matches = task_registration_matches(&xml, exec);
    let target = xml_text(&xml, "Command").filter(|command| !command.trim().is_empty());
    Ok(Registration { value_exists: matches, entry_exists: true, target })
}

fn read_registration(kind: BuildKind, exec: &Path) -> Result<Registration, String> {
    if kind == BuildKind::Dev { read_run(exec) } else { read_task(exec) }
}

fn ignore_exit(output: Result<Output, String>) { let _ = output; }

fn delete_run_value() -> Result<(), String> { remove_run_value(RUN_VALUE) }

fn cleanup_legacy() {
    for task in LEGACY_TASK_NAMES { ignore_exit(command("schtasks", &["/delete", "/tn", task, "/f"])); }
    for value in LEGACY_RUN_VALUES { let _ = remove_run_value(value); }
}

fn read_legacy_run_value(name: &'static str) -> Result<Option<(String, String)>, String> {
    let key = match RegKey::predef(HKEY_CURRENT_USER).open_subkey(RUN_SUBKEY) {
        Ok(key) => key,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("startup-set: could not open the Run key: {error}")),
    };
    let raw = match key.get_raw_value(name) {
        Ok(value) => value,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("startup-set: could not snapshot legacy Run value {name}: {error}")),
    };
    let kind = match raw.vtype {
        REG_SZ => "REG_SZ",
        REG_EXPAND_SZ => "REG_EXPAND_SZ",
        other => return Err(format!("startup-set: legacy Run value {name} has unsupported type {other:?}")),
    };
    if raw.bytes.len() % 2 != 0 {
        return Err(format!("startup-set: legacy Run value {name} is not UTF-16"));
    }
    let units: Vec<u16> = raw.bytes.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
    let text = String::from_utf16_lossy(&units).trim_end_matches('\u{0}').to_owned();
    Ok(Some((kind.to_owned(), text)))
}

fn write_legacy_run_value(name: &str, kind: &str, data: &str) -> Result<(), String> {
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN_SUBKEY)
        .map_err(|error| format!("startup-set: could not open the Run key: {error}"))?;
    let units: Vec<u16> = data.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes: Vec<u8> = units.iter().flat_map(|unit| unit.to_le_bytes()).collect();
    let vtype = if kind.eq_ignore_ascii_case("REG_EXPAND_SZ") { REG_EXPAND_SZ } else { REG_SZ };
    key.set_raw_value(name, &RegValue { bytes: bytes.into(), vtype })
        .map_err(|error| format!("startup-set: could not restore legacy Run value {name}: {error}"))
}

fn read_legacy_task_xml(name: &'static str) -> Result<Option<Vec<u8>>, String> {
    let output = command("schtasks", &["/query", "/tn", name, "/xml"])?;
    if output.status.success() { return Ok(Some(output.stdout)); }
    if query_found_nothing(&output) { return Ok(None); }
    let error = decode_console(&output.stderr);
    let error = if error.trim().is_empty() { decode_console(&output.stdout) } else { error };
    Err(format!("startup-set: could not snapshot legacy task {name}: {}", error.trim()))
}

pub fn legacy_registration_snapshot() -> Result<LegacyRegistrationSnapshot, String> {
    let run_values = LEGACY_RUN_VALUES.iter().map(|name| Ok((*name, read_legacy_run_value(name)?)))
        .collect::<Result<Vec<_>, String>>()?;
    let tasks = LEGACY_TASK_NAMES.iter().map(|name| Ok((*name, read_legacy_task_xml(name)?)))
        .collect::<Result<Vec<_>, String>>()?;
    Ok(LegacyRegistrationSnapshot { run_values, tasks })
}

fn restore_legacy_run_value(name: &'static str, previous: Option<&(String, String)>) -> Result<(), String> {
    match previous {
        Some((kind, data)) => {
            write_legacy_run_value(name, kind, data)?;
            if read_legacy_run_value(name)?.as_ref() != previous {
                return Err(format!("startup-set: legacy Run value {name} rollback could not be verified"));
            }
        }
        None => {
            remove_run_value(name)?;
            if read_legacy_run_value(name)?.is_some() {
                return Err(format!("startup-set: legacy Run value {name} still exists after rollback"));
            }
        }
    }
    Ok(())
}

fn restore_legacy_task(name: &'static str, previous: Option<&[u8]>) -> Result<(), String> {
    let current = read_legacy_task_xml(name)?;
    match (previous, current) {
        (Some(_), Some(_)) | (None, None) => Ok(()),
        (None, Some(_)) => {
            let output = command("schtasks", &["/delete", "/tn", name, "/f"])?;
            if !output.status.success() && read_legacy_task_xml(name)?.is_some() {
                return Err(format!("startup-set: could not restore absence of legacy task {name}"));
            }
            if read_legacy_task_xml(name)?.is_some() {
                return Err(format!("startup-set: legacy task {name} still exists after rollback"));
            }
            Ok(())
        }
        (Some(xml), None) => {
            let mut random = [0u8; 16];
            rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut random);
            let suffix: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
            let temporary = std::env::temp_dir().join(format!("ArcPower-legacy-task-rollback-{}-{suffix}.xml", std::process::id()));
            let write_result = (|| -> Result<(), String> {
                let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&temporary)
                    .map_err(|error| error.to_string())?;
                file.write_all(xml).map_err(|error| error.to_string())?;
                file.sync_all().map_err(|error| error.to_string())?;
                Ok(())
            })();
            if let Err(error) = write_result {
                let _ = std::fs::remove_file(&temporary);
                return Err(error);
            }
            let path = temporary.to_string_lossy().into_owned();
            let output = command("schtasks", &["/create", "/tn", name, "/xml", &path, "/f"]);
            let _ = std::fs::remove_file(&temporary);
            let output = output?;
            if !output.status.success() || read_legacy_task_xml(name)?.is_none() {
                return Err(format!("startup-set: legacy task {name} could not be restored after a failed reset"));
            }
            Ok(())
        }
    }
}

pub fn restore_legacy_registration(snapshot: &LegacyRegistrationSnapshot) -> Result<(), String> {
    for (name, xml) in snapshot.tasks.iter().rev() {
        restore_legacy_task(name, xml.as_deref())?;
    }
    for (name, value) in snapshot.run_values.iter().rev() {
        restore_legacy_run_value(name, value.as_ref())?;
    }
    Ok(())
}

fn set_run(exec: &Path, enabled: bool) -> Result<(), String> {
    if enabled {
        write_run_value(RUN_VALUE, &build_run_value(exec))?;
    } else {
        delete_run_value()?;
    }
    cleanup_legacy();
    Ok(())
}

fn set_task(exec: &Path, enabled: bool) -> Result<(), String> {
    let current = read_task(exec)?;
    if enabled {
        if !current.value_exists {
            let target = build_run_value(exec);
            let output = command("schtasks", &["/create", "/tn", TASK_NAME, "/sc", "onlogon", "/rl", "highest", "/tr", &target, "/f"])?;
            if !output.status.success() {
                return Err("startup-set: administrator approval is required to create the Windows startup task".into());
            }
            if !read_task(exec)?.value_exists {
                return Err("startup-set: the Windows startup task was not created or points at a different executable".into());
            }
        }
        delete_run_value()?;
    } else {
        if current.entry_exists {
            let output = command("schtasks", &["/delete", "/tn", TASK_NAME, "/f"])?;
            if !output.status.success() {
                return Err("startup-set: administrator approval is required to remove the Windows startup task".into());
            }
        }
        delete_run_value()?;
        if read_task(exec)?.value_exists {
            return Err("startup-set: the Windows startup task could not be removed".into());
        }
    }
    cleanup_legacy();
    Ok(())
}

pub fn set_registration(kind: BuildKind, enabled: bool) -> Result<(), String> {
    let plan = logon_plan(kind)?;
    // Refuse to create a registration that cannot survive: a build folder, the
    // temp folder, a removable drive or a network share. Disabling always
    // works, from anywhere, because it only removes.
    if enabled {
        if let Some(reason) = plan.refusal { return Err(reason.refusal().to_owned()); }
    }
    if kind == BuildKind::Dev {
        set_run(&plan.executable, enabled)
    } else {
        set_task(&plan.executable, enabled)
    }
}

/// Whether a startup registration currently exists, regardless of which
/// executable it points at.
pub fn registration_present(kind: BuildKind) -> Result<bool, String> {
    if kind == BuildKind::Dev {
        Ok(run_value(RUN_VALUE)?.is_some())
    } else {
        Ok(read_legacy_task_xml(TASK_NAME)?.is_some())
    }
}

#[derive(Clone, Debug)]
pub struct RegistrationSnapshot {
    run_value: Option<(String, String)>,
    startup_task_xml: Option<Vec<u8>>,
}

/// Capture both registration locations because packaged cleanup removes a
/// stale Run value as well as the logon task.
pub fn registration_snapshot(kind: BuildKind) -> Result<RegistrationSnapshot, String> {
    let run_value = read_legacy_run_value(RUN_VALUE)?;
    let startup_task_xml = if kind == BuildKind::Dev {
        None
    } else {
        read_legacy_task_xml(TASK_NAME)?
    };
    Ok(RegistrationSnapshot { run_value, startup_task_xml })
}

/// Restore the pre-maintenance registration locations after a failed
/// preparation step, preserving the original task XML and Run value.
pub fn restore_registration(kind: BuildKind, snapshot: RegistrationSnapshot) -> Result<(), String> {
    if kind != BuildKind::Dev {
        restore_legacy_task(TASK_NAME, snapshot.startup_task_xml.as_deref())?;
    }
    restore_legacy_run_value(RUN_VALUE, snapshot.run_value.as_ref())?;
    Ok(())
}

pub fn boot_apply_task_exists() -> Result<bool, String> {
    let output = command("schtasks", &["/query", "/tn", BOOT_APPLY_TASK_NAME])?;
    if output.status.success() { return Ok(true); }
    // Exit code 1 is "no such task" regardless of the display language.
    if query_found_nothing(&output) { return Ok(false); }
    Err(format!("boot-setup: could not verify {BOOT_APPLY_TASK_NAME}: {}", decode_console(&output.stderr).trim()))
}

pub fn boot_apply_task_snapshot() -> Result<Option<Vec<u8>>, String> {
    read_legacy_task_xml(BOOT_APPLY_TASK_NAME)
}

/// Remove the separate self-gating boot-apply task. The compatibility setup
/// removes this task during reset and verifies absence before teardown. Do
/// not prompt here: normal packaged Tauri already runs elevated, and an
/// unprivileged host must fail before teardown.
pub fn remove_boot_apply_task() -> Result<(), String> {
    if !boot_apply_task_exists()? { return Ok(()); }
    let output = command("schtasks", &["/delete", "/tn", BOOT_APPLY_TASK_NAME, "/f"])?;
    if !output.status.success() && boot_apply_task_exists()? {
        return Err("boot-setup: administrator privileges are required to remove ArcPowerBootApply".into());
    }
    if boot_apply_task_exists()? {
        return Err("boot-setup: ArcPowerBootApply still exists after removal".into());
    }
    Ok(())
}

/// Restore the exact boot-apply task XML if pre-teardown maintenance fails
/// after the task was removed.
pub fn restore_boot_apply_task(previous: Option<&[u8]>) -> Result<(), String> {
    restore_legacy_task(BOOT_APPLY_TASK_NAME, previous)
}

/// Whether this launch must retire the Electron-era boot-apply task. Only a
/// packaged logon path needs it: an Electron-era install leaves
/// `ArcPowerBootApply` behind, the uninstaller was the only thing that deleted
/// it, and a native-only build cannot discover a compatibility backend, so it
/// would fail at every logon with no apply and no explanation. Dev keeps the
/// Run value and a mock run has no Windows startup path at all.
pub fn legacy_retirement_required(kind: BuildKind, mock_mode: bool) -> bool {
    !mock_mode && kind != BuildKind::Dev
}

static LEGACY_RETIREMENT_FAILED: AtomicBool = AtomicBool::new(false);

/// Record the one-shot retirement outcome so `startup-get` can hint at it.
/// A failure never blocks startup: the flag only decorates later replies.
pub fn note_legacy_retirement(outcome: &Result<(), String>) {
    if outcome.is_err() { LEGACY_RETIREMENT_FAILED.store(true, Ordering::SeqCst); }
}

pub fn legacy_retirement_failed() -> bool { LEGACY_RETIREMENT_FAILED.load(Ordering::SeqCst) }

/// Remove the legacy boot-apply task before anything else can fail. Reuses
/// `remove_boot_apply_task`, which queries first, verifies absence and never
/// prompts, so this is idempotent: an absent task is already the wanted state.
/// `cleanup_legacy` then drops the older names it has always covered.
pub fn retire_legacy_registrations() -> Result<(), String> {
    retire_legacy_registrations_with(remove_boot_apply_task, cleanup_legacy)
}

/// Task removal needs elevation; the Run-value cleanup does not. Attempt the
/// cleanup even when task removal fails so an unelevated launch still retires
/// the legacy names it can, then report the removal error.
fn retire_legacy_registrations_with(
    remove_task: impl FnOnce() -> Result<(), String>, cleanup: impl FnOnce(),
) -> Result<(), String> {
    let removed = remove_task();
    cleanup();
    removed
}

/// What launch-time reconcile must do about the shared registration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReconcilePlan {
    /// Nothing to do: the entry already names this build, or nothing is
    /// registered and nothing asks for it.
    Settled,
    /// Self-heal: (re)point the entry at this build's executable. A saved
    /// target that is missing or names another executable is how a moved
    /// install and a replaced per-build folder are fixed.
    Repair,
    /// This build cannot own a registration from where it runs and the saved
    /// entry is dead, so drop it instead of leaving logon pointed at nothing.
    Remove,
}

/// What launch-time reconcile did. `Repaired { live_other }` records whether
/// the entry it replaced still named a file that exists, because then another
/// copy of Arc Power just lost the shared task and the launch must say so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconcileOutcome {
    /// The entry already names this build, or nothing was registered and
    /// nothing asked for it.
    Settled,
    /// The entry now points at this build. `live_other` is true when it was
    /// taken from a copy whose target file still exists.
    Repaired { live_other: bool },
    /// A dead entry that this build cannot replace was dropped.
    Removed,
}

static REPOSSESSED: AtomicBool = AtomicBool::new(false);

/// Record a repair that displaced a live copy so `startup-get` can name it.
/// A relocation or a settled session must never reach this notice.
pub fn note_registration_repossessed(outcome: &ReconcileOutcome) {
    if matches!(outcome, ReconcileOutcome::Repaired { live_other: true }) {
        REPOSSESSED.store(true, Ordering::SeqCst);
    }
}

pub fn registration_repossessed() -> bool { REPOSSESSED.load(Ordering::SeqCst) }

/// True when the entry a repair replaces still names a live file that is not
/// this executable: another copy of Arc Power is about to lose the shared task.
/// A missing target is a relocation. A task that names this very executable but
/// does not match it - disabled, or carrying arguments - is our own broken
/// registration, so repairing it displaces nobody and must stay silent.
fn displaced_live_copy(registration: &Registration, exec: &Path) -> bool {
    registration.entry_exists
        && !registration.value_exists
        && registration.target.as_deref().is_some_and(|target| {
            let target = normalized_path(target);
            !target.eq_ignore_ascii_case(&normalized_path(&exec.to_string_lossy()))
                && Path::new(&target).is_file()
        })
}

/// What a saved target path proves. Only a definite absence may authorize
/// deleting a registration: a permission error, an unreachable share or a
/// transient IO failure says nothing about the file, so deleting on it would
/// remove another copy's working task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetState { Present, Missing, Unknown }

fn target_state(target: &str) -> TargetState {
    match std::fs::metadata(normalized_path(target)) {
        Ok(_) => TargetState::Present,
        Err(error) => match error.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => TargetState::Missing,
            _ => TargetState::Unknown,
        },
    }
}

/// The saved target's state; an entry that names nothing has no known target.
fn saved_target_state(target: Option<&str>) -> TargetState {
    target.map_or(TargetState::Unknown, target_state)
}

/// The reconcile decision, kept pure so the repair rules are testable without
/// touching schtasks.
///
/// `entry_exists` means an entry exists in this kind's location, whatever it
/// names. `matches` means it already names this build. `target_state` says
/// whether the saved target is present, definitely gone, or could not be
/// probed at all; only a definite absence authorizes a deletion. `intended`
/// means this build's persisted preference (or the existing entry itself) asks
/// for launch. `can_register` is false when this build runs from a disposable
/// folder.
fn reconcile_plan(
    entry_exists: bool, matches: bool, target_state: TargetState, intended: bool, can_register: bool,
) -> ReconcilePlan {
    if matches { return ReconcilePlan::Settled; }
    if !entry_exists && !intended { return ReconcilePlan::Settled; }
    if !can_register {
        // Never point logon at a folder that the next build or a cleanup
        // deletes. A dead entry is removed; a live or unreadable one is left
        // alone: an unknown target is not evidence of death.
        return if target_state == TargetState::Missing { ReconcilePlan::Remove } else { ReconcilePlan::Settled };
    }
    ReconcilePlan::Repair
}

fn startup_intent(settings: &Value) -> bool {
    let intended_start = settings.get("startWithWindows").and_then(Value::as_bool) == Some(true);
    let intended_boot = settings.get("ocOnBoot").and_then(Value::as_bool) == Some(true)
        && (settings.get("activeProfileId").and_then(Value::as_str).is_some_and(|value| !value.trim().is_empty())
            || settings.get("activeProfileIds").and_then(Value::as_object).is_some_and(|values| values.values().any(|value| value.as_str().is_some_and(|value| !value.trim().is_empty()))));
    intended_start || intended_boot
}

/// Restore a missing registration when persisted startup/profile intent still
/// requests logon launch, and re-point one that no longer names this build.
/// This is the main defence against a moved install or a per-build folder
/// disappearing; it mirrors the Electron launch-time repair.
///
/// Accepted tradeoff: two legitimately registered copies of Arc Power on one
/// account both want the single registration, so the copy launched most
/// recently owns it. That is the same rule that repairs a move, and it can
/// never point at a disposable folder. When the repair displaces a live copy,
/// the outcome says `Repaired { live_other: true }` and
/// `note_registration_repossessed` records the notice Settings shows, so the
/// takeover is never silent.
pub fn reconcile(store: &NativeStore, kind: BuildKind) -> Result<ReconcileOutcome, String> {
    let plan = logon_plan(kind)?;
    let registration = read_registration(kind, &plan.executable)?;
    if registration.value_exists { return Ok(ReconcileOutcome::Settled); }
    let target_state = saved_target_state(registration.target.as_deref());
    // An existing entry already asks for launch, whatever this settings file
    // says, so the settings read is only needed when nothing is registered.
    let intended = registration.entry_exists
        || startup_intent(&native_json(store, "load-settings")?);
    match reconcile_plan(
        registration.entry_exists,
        registration.value_exists,
        target_state,
        intended,
        plan.refusal.is_none(),
    ) {
        ReconcilePlan::Settled => Ok(ReconcileOutcome::Settled),
        ReconcilePlan::Repair => {
            let live_other = displaced_live_copy(&registration, &plan.executable);
            set_registration(kind, true)?;
            Ok(ReconcileOutcome::Repaired { live_other })
        }
        ReconcilePlan::Remove => { set_registration(kind, false)?; Ok(ReconcileOutcome::Removed) }
    }
}

/// Delete the packaged logon task if it exists. Removing an absent task is
/// success: that is the state the caller wants.
fn remove_logon_task() -> Result<(), String> {
    if read_legacy_task_xml(TASK_NAME)?.is_none() { return Ok(()); }
    let output = command("schtasks", &["/delete", "/tn", TASK_NAME, "/f"])?;
    if !output.status.success() || read_legacy_task_xml(TASK_NAME)?.is_some() {
        return Err("startup-set: administrator approval is required to remove the stale Windows startup task".into());
    }
    Ok(())
}

fn native_json(store: &NativeStore, method: &str) -> Result<Value, String> {
    let encoded = super::wire::encode_json(&json!([]))?;
    let reply = store.invoke(method, &encoded)?;
    super::wire::decode(&reply)?.into_json()
}

/// The one startup hint this launch reports, in precedence order: a disposable
/// running location, then a dead target, then a legacy task that outlived its
/// retirement. The first two are actionable, so the new token must never mask
/// them.
fn compose_warning(
    refusal: Option<DisposableLocation>, target_missing: bool, legacy_failed: bool,
) -> Option<&'static str> {
    if let Some(reason) = refusal { return Some(reason.as_str()); }
    if target_missing { return Some("missing-target"); }
    if legacy_failed { return Some("legacy-task"); }
    None
}

/// Additive `startup-get` truth like `bootApply`: dev has no boot path, so it
/// never reports a repossession. Mock mode never runs a launch-time reconcile,
/// so the flag cannot be set there either.
fn repossession_field(kind: BuildKind, repossessed: bool) -> Option<Value> {
    (kind != BuildKind::Dev && repossessed).then(|| json!(true))
}

/// Who owns the boot apply for this process. An unelevated packaged launch
/// cannot write a profile, so it reports nobody with the reason instead of
/// claiming the native owner. This is the same predicate that gates
/// `native_boot_apply_owner` in main.rs.
fn boot_apply_field(elevated: bool) -> Value {
    if elevated { json!({ "owner": "native" }) } else { json!({ "owner": "none", "reason": "unelevated" }) }
}

/// Additive `startup-get` fields: whether a registration entry really exists,
/// whatever it names, and who owns the boot apply. Dev has no boot path -
/// matching `boot_diagnostic_owner` in main.rs - so that field is omitted
/// rather than reported as `none`.
fn startup_fields(kind: BuildKind, entry_exists: bool, elevated: bool) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("registered".to_owned(), json!(entry_exists));
    if kind != BuildKind::Dev { fields.insert("bootApply".to_owned(), boot_apply_field(elevated)); }
    fields
}

/// Compose the public toggle state from registration truth and persisted
/// startup/profile intent, matching the Electron handler.
pub fn state(store: &NativeStore, kind: BuildKind) -> Result<Value, String> {
    let plan = logon_plan(kind)?;
    let registration = read_registration(kind, &plan.executable)?;
    let settings = native_json(store, "load-settings")?;
    let _profiles = native_json(store, "load-profiles").unwrap_or_else(|_| json!([]));
    let has_active_profile = settings.get("activeProfileId").and_then(Value::as_str).is_some_and(|value| !value.trim().is_empty())
        || settings.get("activeProfileIds").and_then(Value::as_object).is_some_and(|values| values.values().any(|value| value.as_str().is_some_and(|value| !value.trim().is_empty())));
    let intended = settings.get("startWithWindows").and_then(Value::as_bool) == Some(true);
    let boot = settings.get("ocOnBoot").and_then(Value::as_bool) == Some(true);
    // Only a definite absence is a hint; an unreadable target proves nothing.
    let target_missing = saved_target_state(registration.target.as_deref()) == TargetState::Missing;
    let mut output = json!({
        "startWithWindows": registration.value_exists && intended,
        "applyOnBoot": registration.value_exists && boot && has_active_profile,
    });
    if kind != BuildKind::Dev { output["registration"] = json!("task"); }
    // Additive truth for the Profiles card: whether an entry really exists,
    // and which process owns the boot apply. Dev has no boot path, so it
    // omits the owner instead of claiming `none`.
    if let Some(fields) = output.as_object_mut() {
        fields.extend(startup_fields(kind, registration.entry_exists, super::arc_sleep_system::host_elevated()));
    }
    if let Some(repossessed) = repossession_field(kind, registration_repossessed()) {
        output["repossessed"] = repossessed;
    }
    // The hint is not a per-launch nag: it appears only when this build cannot
    // register from where it runs, when the saved entry names a file that no
    // longer exists, or when the legacy boot task outlived its retirement. A
    // legitimate fixed-path portable copy never sees it.
    if let Some(warning) = compose_warning(plan.refusal, target_missing, legacy_retirement_failed()) {
        output["warning"] = json!(warning);
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serializes the tests that touch the process-wide repossession flag.
    static REPOSSESSION_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    const INSTALLED: &str = r"C:\Program Files\Arc Power\Arc Power.exe";
    /// The self-extractor stages the real binary here, so this must never be
    /// what a portable build registers.
    const EXTRACTED: &str = r"C:\Users\owner\AppData\Local\Temp\nsv1A2\Arc Power.exe";
    const TEMP: &str = r"C:\Users\owner\AppData\Local\Temp";
    /// A stable, user-chosen home for a portable copy: legitimately registrable.
    const PORTABLE_HOME: &str = r"D:\Games\Arc Power\Arc-Power_Portable.exe";
    const FIXED_DRIVE: u32 = 3;

    fn fixed(letter: char) -> u32 {
        assert!(letter.is_ascii_uppercase());
        FIXED_DRIVE
    }

    fn plan(kind: BuildKind, current: &str, wrapper: Option<&str>) -> LogonPlan {
        plan_logon(
            kind,
            Path::new(current),
            wrapper.map(Path::new),
            Some(Path::new(TEMP)),
            fixed,
        )
    }

    fn task_xml(command: &str, arguments: &str, enabled: &str) -> String {
        format!(
            "<Task><Triggers><LogonTrigger><Enabled>true</Enabled></LogonTrigger></Triggers>\
             <Actions><Exec><Command>{command}</Command><Arguments>{arguments}</Arguments></Exec></Actions>\
             <Settings><Enabled>{enabled}</Enabled></Settings></Task>"
        )
    }

    #[test]
    fn run_values_and_queries_are_parsed_exactly() {
        let exec = Path::new(INSTALLED);
        let value = build_run_value(exec);
        assert_eq!(value, r#""C:\Program Files\Arc Power\Arc Power.exe""#);
        assert_eq!(normalized_path(&value), INSTALLED);
    }

    #[test]
    fn the_installed_build_registers_its_own_stable_executable() {
        // The installed build runs from its own fixed program path. It must
        // ignore a portable wrapper marker and keep that path, which is the
        // only one that survives an update.
        let installed = plan(BuildKind::Installed, INSTALLED, Some(PORTABLE_HOME));
        assert_eq!(installed.executable, PathBuf::from(INSTALLED));
        assert_eq!(installed.refusal, None);
        // A development build behaves the same way for its Run value.
        assert_eq!(plan(BuildKind::Dev, INSTALLED, None).executable, PathBuf::from(INSTALLED));
    }

    #[test]
    fn a_portable_copy_at_a_fixed_path_registers_normally() {
        // Portability is not the problem: the user's own portable exe is a
        // stable path, so it may own startup like any other copy.
        let portable = plan(BuildKind::Portable, PORTABLE_HOME, None);
        assert_eq!(portable.executable, PathBuf::from(PORTABLE_HOME));
        assert_eq!(portable.refusal, None);
        assert!(registration_wanted(true, false, false));
    }

    #[test]
    fn a_portable_build_registers_its_wrapper_not_the_extraction_folder() {
        // The self-extractor runs the binary from %TEMP% and sets
        // PORTABLE_EXECUTABLE_FILE to the file the user launched. Registering
        // current_exe() would point every logon at a folder that is deleted on
        // exit, so the wrapper must win.
        let portable = plan(BuildKind::Portable, EXTRACTED, Some(PORTABLE_HOME));
        assert_eq!(portable.executable, PathBuf::from(PORTABLE_HOME));
        assert_eq!(portable.refusal, None);
    }

    #[test]
    fn the_guard_refuses_only_disposable_locations() {
        let cases = [
            // A build artifact folder: the exact failure from the field report.
            (r"D:\builds\dist\arcpower-1.4.0-native-20261205-fresh\Arc-Power_Portable.exe", DisposableLocation::BuildArtifact),
            (r"D:\projects\arc-power\dist-tauri\Arc Power.exe", DisposableLocation::BuildArtifact),
            (r"D:\projects\arc-power\tauri-dist\Arc Power.exe", DisposableLocation::BuildArtifact),
            (r"D:\projects\arc-power\preview-dist\Arc Power.exe", DisposableLocation::BuildArtifact),
            // The temp folder, including "run from a zip" extractions.
            (r"C:\Users\owner\AppData\Local\Temp\Arc Power\Arc Power.exe", DisposableLocation::Temp),
        ];
        for (path, expected) in cases {
            let refused = plan(BuildKind::Portable, path, Some(path));
            assert_eq!(refused.refusal, Some(expected), "accepted {path}");
            assert!(expected.refusal().contains("will not register to start with Windows"));
        }
        // A fixed folder that merely contains "dist" in a longer name is fine.
        for path in [
            r"D:\Games\Arc Power\Arc-Power_Portable.exe",
            r"D:\Games\distribution-notes\Arc Power.exe",
            r"D:\Apps\arcpower-tools\Arc Power.exe",
        ] {
            assert_eq!(plan(BuildKind::Portable, path, None).refusal, None, "refused {path}");
        }
        // Removable and network locations are refused when the drive reports
        // it; a mapped drive is caught by the same call.
        for (drive_type, expected) in [
            (2u32, DisposableLocation::Removable),
            (4u32, DisposableLocation::Network),
        ] {
            let refused = plan_logon(
                BuildKind::Portable,
                Path::new(r"E:\Arc Power\Arc Power.exe"),
                None,
                Some(Path::new(TEMP)),
                |_| drive_type,
            );
            assert_eq!(refused.refusal, Some(expected));
        }
        let unc = plan_logon(
            BuildKind::Installed,
            Path::new(INSTALLED),
            Some(Path::new(r"\\server\share\Arc Power\Arc Power.exe")),
            Some(Path::new(TEMP)),
            fixed,
        );
        assert_eq!(unc.executable, PathBuf::from(INSTALLED));
        assert_eq!(unc.refusal, None);
        let network = plan_logon(
            BuildKind::Portable,
            Path::new(r"\\server\share\Arc Power\Arc Power.exe"),
            None,
            Some(Path::new(TEMP)),
            fixed,
        );
        assert_eq!(network.refusal, Some(DisposableLocation::Network));
        // The refusal text is the user-facing hint, not an internal code.
        assert!(DisposableLocation::BuildArtifact.refusal().contains("temporary or build folder"));
        assert_eq!(DisposableLocation::BuildArtifact.as_str(), "build-folder");
        assert_eq!(DisposableLocation::Temp.as_str(), "temp");
    }

    #[test]
    fn task_matching_tolerates_every_spelling_of_the_same_executable() {
        let exec = Path::new(INSTALLED);
        for command in [
            r#""C:\Program Files\Arc Power\Arc Power.exe""#,
            r"C:\Program Files\Arc Power\Arc Power.exe",
            r"\\?\C:\Program Files\Arc Power\Arc Power.exe",
            r"C:\Program Files\Arc Power\Arc Power.exe\",
            r#""c:\program files\arc power\arc power.exe""#,
        ] {
            assert!(task_registration_matches(&task_xml(command, "", "true"), exec), "rejected {command}");
        }
        // A different executable is still a mismatch, as are arguments and a
        // disabled task.
        assert!(!task_registration_matches(&task_xml(r#""C:\Other\Arc Power.exe""#, "", "true"), exec));
        assert!(!task_registration_matches(&task_xml(r#""C:\Program Files\Arc Power\Arc Power.exe""#, "--minimized", "true"), exec));
        assert!(!task_registration_matches(&task_xml(r#""C:\Program Files\Arc Power\Arc Power.exe""#, "", "false"), exec));
        assert!(!task_registration_matches(&task_xml("", "", "true"), exec));
    }

    #[test]
    fn reconcile_repairs_a_missing_or_moved_registration() {
        // Already pointing at this build: nothing to do.
        assert_eq!(reconcile_plan(true, true, TargetState::Present, true, true), ReconcilePlan::Settled);
        // Missing registration plus intent: create it at this build.
        assert_eq!(reconcile_plan(false, false, TargetState::Present, true, true), ReconcilePlan::Repair);
        // Nothing registered and no intent: leave the machine alone.
        assert_eq!(reconcile_plan(false, false, TargetState::Present, false, true), ReconcilePlan::Settled);
        // A moved install or a previous dist folder: re-point it at this build.
        assert_eq!(reconcile_plan(true, false, TargetState::Present, true, true), ReconcilePlan::Repair);
        // A live entry that names another executable is re-pointed too, which is
        // what repairs a replaced per-release folder.
        assert_eq!(reconcile_plan(true, false, TargetState::Present, false, true), ReconcilePlan::Repair);
        // The registered file is gone and this build cannot register from where
        // it runs: remove the dead entry rather than copy a disposable path.
        assert_eq!(reconcile_plan(true, false, TargetState::Missing, true, false), ReconcilePlan::Remove);
        // A live entry owned elsewhere is left alone when this build cannot
        // register and does not want to.
        assert_eq!(reconcile_plan(true, false, TargetState::Present, false, false), ReconcilePlan::Settled);
    }

    #[test]
    fn reconcile_never_removes_a_live_registration() {
        // Sweep every input combination. `Removed` may only describe a saved
        // target whose file is gone; a live registration is never deleted,
        // least of all one this build cannot replace from a disposable folder.
        for bits in 0u8..32 {
            let entry_exists = bits & 1 != 0;
            let matches = bits & 2 != 0;
            let target_state = if bits & 4 != 0 { TargetState::Missing } else { TargetState::Present };
            let target_missing = target_state == TargetState::Missing;
            let intended = bits & 8 != 0;
            let can_register = bits & 16 != 0;
            let plan = reconcile_plan(entry_exists, matches, target_state, intended, can_register);
            assert!(!(plan == ReconcilePlan::Remove && !target_missing),
                "removed a live registration: entry={entry_exists} matches={matches} missing={target_missing} intended={intended} can_register={can_register}");
            assert_eq!(plan == ReconcilePlan::Remove,
                !matches && (entry_exists || intended) && !can_register && target_missing,
                "Removed is exactly the dead-target refusal: entry={entry_exists} matches={matches} missing={target_missing} intended={intended} can_register={can_register}");
        }
        // The third state is never "dead": an unreadable target is unknown
        // evidence, so the sweep above must not extend to it.
        for bits in 0u8..16 {
            let entry_exists = bits & 1 != 0;
            let matches = bits & 2 != 0;
            let intended = bits & 4 != 0;
            let can_register = bits & 8 != 0;
            let plan = reconcile_plan(entry_exists, matches, TargetState::Unknown, intended, can_register);
            assert_ne!(plan, ReconcilePlan::Remove,
                "removed a registration whose target could not be probed: entry={entry_exists} matches={matches} intended={intended} can_register={can_register}");
            if !can_register {
                assert_eq!(plan, ReconcilePlan::Settled,
                    "an unknown target settles the refusal: entry={entry_exists} matches={matches} intended={intended}");
            }
        }
    }

    #[test]
    fn only_a_proven_missing_target_authorizes_removal() {
        // Present and missing are definite answers; a permission error, an
        // unreachable share or a transient IO failure is UNKNOWN, and an
        // unknown target is never deleted.
        let present = target_file("state-present", true);
        let missing = target_file("state-missing", false);
        assert_eq!(saved_target_state(Some(present.trim_matches('"'))), TargetState::Present);
        assert_eq!(saved_target_state(Some(missing.trim_matches('"'))), TargetState::Missing);
        let _ = std::fs::remove_file(present.trim_matches('"'));
        // A NUL byte makes fs::metadata fail with InvalidInput, not NotFound:
        // indeterminate, never "the file is gone".
        assert_eq!(target_state("unreadable\0target"), TargetState::Unknown);
        assert_eq!(saved_target_state(None), TargetState::Unknown);
        // The planner removes only the proven-missing case it always removed.
        assert_eq!(reconcile_plan(true, false, TargetState::Missing, true, false), ReconcilePlan::Remove);
        assert_eq!(reconcile_plan(true, false, TargetState::Unknown, true, false), ReconcilePlan::Settled);
        assert_eq!(reconcile_plan(true, false, TargetState::Unknown, false, false), ReconcilePlan::Settled);
    }

    fn target_file(name: &str, exists: bool) -> String {
        let path = std::env::temp_dir().join(format!("arc-startup-{name}-{:032x}.exe", rand::random::<u128>()));
        if exists { std::fs::write(&path, b"stub").unwrap(); }
        format!("\"{}\"", path.to_string_lossy())
    }

    fn registration(entry_exists: bool, value_exists: bool, target: Option<String>) -> Registration {
        Registration { entry_exists, value_exists, target }
    }

    #[test]
    fn reconcile_reports_a_live_previous_owner_only() {
        let exec = Path::new(INSTALLED);
        // The saved entry still names a file that exists: this repair takes the
        // shared task from another live copy of Arc Power.
        let live = target_file("live", true);
        assert!(displaced_live_copy(&registration(true, false, Some(live.clone())), exec));
        // A relocation leaves a dead path behind; repairing it displaces
        // nobody and must never be reported as a repossession.
        let missing = target_file("missing", false);
        assert!(!displaced_live_copy(&registration(true, false, Some(missing)), exec));
        // Nothing to displace: the entry already names us, no entry exists, or
        // there is no target text at all.
        assert!(!displaced_live_copy(&registration(true, true, Some(live.clone())), exec));
        assert!(!displaced_live_copy(&registration(false, false, Some(live.clone())), exec));
        assert!(!displaced_live_copy(&registration(true, false, None), exec));
        let _ = std::fs::remove_file(live.trim_matches('"'));
    }

    #[test]
    fn repairing_our_own_registration_displaces_nobody() {
        // A task that names this executable but does not match it - disabled,
        // or carrying arguments - is our own broken registration. Repairing it
        // takes the shared task from nobody, so the notice must stay silent:
        // "another copy of Arc Power owned the task" would be false.
        let ours = target_file("ours", true);
        let bare = ours.trim_matches('"').to_owned();
        let exec = Path::new(&bare);
        for spelling in [
            ours.clone(),
            bare.to_ascii_lowercase(),
            format!(r"\\?\{bare}"),
            format!("{bare}\\"),
        ] {
            assert!(!displaced_live_copy(&registration(true, false, Some(spelling.clone())), exec),
                "our own registration was reported as another copy: {spelling}");
        }
        // A different live copy is still one; a dead or absent target is not.
        let other = target_file("other", true);
        assert!(displaced_live_copy(&registration(true, false, Some(other.clone())), exec));
        let missing = target_file("missing", false);
        assert!(!displaced_live_copy(&registration(true, false, Some(missing.clone())), exec));
        assert!(!displaced_live_copy(&registration(true, false, None), exec));
        for file in [ours, other, missing] { let _ = std::fs::remove_file(file.trim_matches('"')); }
    }

    #[test]
    fn settled_and_moved_repairs_are_not_repossessions() {
        let _guard = REPOSSESSION_TEST_LOCK.lock().unwrap();
        REPOSSESSED.store(false, Ordering::SeqCst);
        note_registration_repossessed(&ReconcileOutcome::Settled);
        assert!(!registration_repossessed(), "a settled session notices nothing");
        note_registration_repossessed(&ReconcileOutcome::Repaired { live_other: false });
        assert!(!registration_repossessed(), "a moved install displaces nobody");
        note_registration_repossessed(&ReconcileOutcome::Removed);
        assert!(!registration_repossessed(), "removing a dead entry displaces nobody");
        // Dev has no boot path, exactly like bootApply, so the field is absent.
        assert_eq!(repossession_field(BuildKind::Dev, true), None);
        assert_eq!(repossession_field(BuildKind::Portable, false), None);
        assert_eq!(repossession_field(BuildKind::Installed, true), Some(json!(true)));
        note_registration_repossessed(&ReconcileOutcome::Repaired { live_other: true });
        assert!(registration_repossessed(), "a displaced live copy is a repossession");
        // Leave the process-wide flag clean for the rest of the suite.
        REPOSSESSED.store(false, Ordering::SeqCst);
    }

    #[test]
    fn legacy_cleanup_is_attempted_even_when_task_removal_fails() {
        // Removing ArcPowerBootApply needs elevation; the Run-value cleanup
        // does not, so an unelevated failure must not skip it.
        let mut cleaned = 0;
        let failure = retire_legacy_registrations_with(
            || Err("boot-setup: administrator privileges are required to remove ArcPowerBootApply".into()),
            || cleaned += 1,
        );
        assert_eq!(cleaned, 1, "cleanup runs even when task removal fails");
        assert!(failure.unwrap_err().contains("administrator privileges"));
        // Success keeps the original order: task first, then the older names.
        let order = std::cell::RefCell::new(Vec::new());
        assert_eq!(retire_legacy_registrations_with(
            || { order.borrow_mut().push("remove"); Ok(()) },
            || order.borrow_mut().push("cleanup"),
        ), Ok(()));
        assert_eq!(*order.borrow(), vec!["remove", "cleanup"]);
    }

    #[test]
    fn startup_registration_is_shared_by_both_toggles() {
        assert!(registration_wanted(true, false, false));
        assert!(registration_wanted(false, true, true));
        assert!(!registration_wanted(false, true, false));
        assert!(!registration_wanted(false, false, false));
        assert!(registration_wanted(true, false, false));
    }

    #[test]
    fn task_xml_extracts_command_and_arguments() {
        let xml = r#"<Task><Actions><Exec><Command>&quot;C:\Arc Power.exe&quot;</Command><Arguments></Arguments></Exec></Actions><Settings><Enabled>true</Enabled></Settings></Task>"#;
        assert_eq!(xml_text(xml, "Command").as_deref(), Some(r#""C:\Arc Power.exe""#));
        assert_eq!(xml_text(xml, "Arguments").as_deref(), Some(""));
        assert_eq!(xml_text(xml, "Enabled").as_deref(), Some("true"));
        let disabled_task = r#"<Task><Triggers><LogonTrigger><Enabled>true</Enabled></LogonTrigger></Triggers><Settings><Enabled>false</Enabled></Settings></Task>"#;
        assert!(!task_enabled(disabled_task));
        let enabled_task = r#"<Task><Triggers><LogonTrigger><Enabled>false</Enabled></LogonTrigger></Triggers><Settings><Enabled>true</Enabled></Settings></Task>"#;
        assert!(task_enabled(enabled_task));
    }

    #[test]
    fn read_only_run_query_is_bounded() {
        let registration = read_run(Path::new(INSTALLED)).unwrap();
        let _ = registration.entry_exists;
    }

    #[test]
    #[ignore = "live registry Run-value probe"]
    fn live_absent_value_delete_is_treated_as_clean() {
        // The path behind "startup-set: Run cleanup failed" on every profile
        // activation: the Run value is normally absent for packaged builds.
        // This is now a registry call, so no locale or code page is involved.
        let name = "ArcPower__Absent_Test";
        assert_eq!(run_value(name).expect("reading must succeed"), None);
        remove_run_value(name).expect("removing an absent value is success");
        assert_eq!(run_value(name).expect("reading must succeed"), None);
    }

    #[test]
    #[ignore = "live registry Run-value round trip"]
    fn live_run_value_round_trip_preserves_type_and_text() {
        let name = "ArcPower__RoundTrip_Test";
        let _ = remove_run_value(name);
        write_run_value(name, "\"C:\\Arc Power.exe\"").expect("write");
        assert_eq!(run_value(name).expect("read").as_deref(), Some("\"C:\\Arc Power.exe\""));
        remove_run_value(name).expect("remove");
        assert_eq!(run_value(name).expect("read"), None);

        // The reset rollback must put REG_EXPAND_SZ back exactly as it was.
        write_legacy_run_value(name, "REG_EXPAND_SZ", "%TEMP%\\Arc Power.exe").expect("write expand");
        assert_eq!(read_legacy_run_value(name), Ok(Some(("REG_EXPAND_SZ".to_owned(), "%TEMP%\\Arc Power.exe".to_owned()))));
        remove_run_value(name).expect("remove");
        assert_eq!(read_legacy_run_value(name), Ok(None));
    }

    #[test]
    fn console_output_decoding_keeps_utf8_and_utf16() {
        // Valid UTF-8 (modern console CP 65001) must pass through unchanged.
        assert_eq!(decode_console("Grüße".as_bytes()), "Grüße");
        assert_eq!(decode_console(b"plain ascii"), "plain ascii");
        // UTF-16LE with a BOM (the reliable form) decodes any script.
        let utf16: Vec<u8> = "Ошибка".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut bom = vec![0xff, 0xfe];
        bom.extend_from_slice(&utf16);
        assert_eq!(decode_console(&bom), "Ошибка");
        // Without a BOM only the ASCII shape is detectable; the rest is OEM.
        let ascii16: Vec<u8> = "Error".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode_console(&ascii16), "Error");
        // Bytes that are not UTF-8 must not panic and must not come back empty.
        assert!(!decode_console(&[0x8f, 0xe0, 0xa8]).is_empty());
    }

    #[test]
    fn missing_entries_are_detected_by_exit_code_not_localized_text() {
        // `reg`/`schtasks` print a localized message; only the exit code is
        // dependable ("FEHLER: Das System kann die angegebene Datei nicht finden.").
        assert!(exit_code_is_missing(Some(1)));
        assert!(!exit_code_is_missing(Some(0)));
        assert!(!exit_code_is_missing(Some(2)));
        assert!(!exit_code_is_missing(None));
    }

    #[test]
    #[ignore = "live reg/schtasks query in this machine's display language"]
    fn live_missing_registration_entries_are_absent() {
        // These two names are never registered, and the command's message is
        // localized; before the exit-code fix both returned Err on German
        // Windows instead of "absent".
        assert_eq!(read_legacy_run_value("ArcPower__Absent_Test"), Ok(None));
        assert_eq!(read_legacy_task_xml("ArcPower__Absent_Test"), Ok(None));
        // The real startup task may exist on this machine; querying it must
        // never fail just because the executable moved.
        let registration = read_task(Path::new(r"C:\nonexistent\Arc Power.exe"))
            .expect("querying the startup task must not fail");
        let _ = registration.entry_exists;
    }

    #[test]
    fn retire_legacy_registrations_is_a_packaged_only_step() {
        // Only a real packaged logon path may touch the legacy task. Dev keeps
        // the HKCU Run value, and a mock run has no Windows startup path at
        // all, so neither may reach Task Scheduler from here.
        assert!(!legacy_retirement_required(BuildKind::Dev, false));
        assert!(!legacy_retirement_required(BuildKind::Dev, true));
        assert!(!legacy_retirement_required(BuildKind::Installed, true));
        assert!(!legacy_retirement_required(BuildKind::Portable, true));
        assert!(legacy_retirement_required(BuildKind::Installed, false));
        assert!(legacy_retirement_required(BuildKind::Portable, false));
    }

    #[test]
    fn startup_warning_precedence_is_ordered() {
        // A disposable running location and a dead target are both actionable
        // and both outrank a legacy task that could not be retired, so the new
        // token must never mask them.
        assert_eq!(compose_warning(Some(DisposableLocation::BuildArtifact), true, true), Some("build-folder"));
        assert_eq!(compose_warning(None, true, true), Some("missing-target"));
        assert_eq!(compose_warning(None, false, true), Some("legacy-task"));
        assert_eq!(compose_warning(None, false, false), None);
        assert_eq!(compose_warning(None, true, false), Some("missing-target"));
        assert_eq!(compose_warning(Some(DisposableLocation::Temp), false, false), Some("temp"));
        assert_eq!(compose_warning(Some(DisposableLocation::Network), false, true), Some("network-drive"));
    }

    #[test]
    fn boot_apply_owner_reports_unelevated_without_claiming_an_apply() {
        // The Profiles card may only claim an apply the running process can
        // perform: an unelevated packaged launch writes nothing, so it reports
        // `none` with the reason instead of `native`.
        assert_eq!(boot_apply_field(true), json!({"owner": "native"}));
        assert_eq!(boot_apply_field(false), json!({"owner": "none", "reason": "unelevated"}));
        // Dev has no boot path at all, matching boot_diagnostic_owner in
        // main.rs, so the field is omitted; `registered` still tells the truth
        // about the Run value.
        let dev = startup_fields(BuildKind::Dev, true, true);
        assert!(!dev.contains_key("bootApply"));
        assert_eq!(dev.get("registered"), Some(&json!(true)));
        // A packaged build always reports the owner, elevated or not.
        let packaged = startup_fields(BuildKind::Portable, false, false);
        assert_eq!(packaged.get("bootApply"), Some(&json!({"owner": "none", "reason": "unelevated"})));
        assert_eq!(packaged.get("registered"), Some(&json!(false)));
        let elevated = startup_fields(BuildKind::Installed, true, true);
        assert_eq!(elevated.get("bootApply"), Some(&json!({"owner": "native"})));
        assert_eq!(elevated.get("registered"), Some(&json!(true)));
    }
}
