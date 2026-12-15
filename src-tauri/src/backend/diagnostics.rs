//! Human-readable diagnostic snapshot copied from an error toast. It never
//! includes profile contents or credentials: version, platform, GPU rows,
//! startup registration state and the tails of the operational logs.

use serde::Serialize;
use serde_json::Value;
use std::fmt::Write as _;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const LOG_FILES: &[&str] = &["webview.log", "dialog.log", "recording.log", "rebar-diagnostic.log", "graphics-diagnostic.log"];
const TAIL_LINES: usize = 40;
const TAIL_BYTES: u64 = 8192;

fn bounded_text(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VfDiagnosticPoint {
    pub idx: usize,
    pub req_norm_f_mhz: i64,
    pub req_norm_v_mv: i64,
    pub eff_norm_f_mhz: i64,
    pub eff_norm_v_mv: i64,
    pub delta_f_mhz: i64,
    pub delta_v_mv: i64,
    pub tolerance_f_mhz: i64,
    pub tolerance_v_mv: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VfRollbackDiagnostic {
    pub attempted: bool,
    pub setter_count: usize,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VfDiagnostic {
    pub code: String,
    pub phase: String,
    pub points: Vec<VfDiagnosticPoint>,
    pub flags: Vec<String>,
    pub setter_count: usize,
    pub rollback: VfRollbackDiagnostic,
    pub verify_reason: String,
    pub proof_source: String,
}

impl VfDiagnostic {
    pub fn new(code: &str) -> Self {
        Self {
            code: bounded_text(code, 64),
            phase: bounded_text("verify", 64),
            points: Vec::new(),
            flags: Vec::new(),
            setter_count: 0,
            rollback: VfRollbackDiagnostic {
                attempted: false,
                setter_count: 0,
                reason: String::new(),
            },
            verify_reason: String::new(),
            proof_source: "setter".to_string(),
        }
    }

    pub fn push_flag(&mut self, flag: String) {
        let flag = bounded_text(&flag, 64);
        if !flag.is_empty() && !self.flags.contains(&flag) && self.flags.len() < 64 {
            self.flags.push(flag);
        }
    }

    pub fn set_points(&mut self, points: Vec<VfDiagnosticPoint>) {
        self.points = points.into_iter().take(10).collect();
    }

    pub fn set_verify_reason(&mut self, reason: impl AsRef<str>) {
        self.verify_reason = bounded_text(reason.as_ref(), 256);
    }

    pub fn set_rollback_reason(&mut self, reason: impl AsRef<str>) {
        self.rollback.reason = bounded_text(reason.as_ref(), 256);
    }
}

pub fn text(kind: super::native_system::BuildKind, root: &Path, elevated: bool) -> String {
    let startup = match super::startup::registration_present(kind) {
        Ok(present) => format!("registered={present}"),
        Err(error) => format!("error: {error}"),
    };
    let gpus = super::gpu_devices::list_devices_merged()
        .as_array().cloned().unwrap_or_default();
    render(kind, root, &startup, &gpus, elevated)
}

fn render(kind: super::native_system::BuildKind, root: &Path, startup: &str, gpus: &[Value], elevated: bool) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Arc Power {} ({})", env!("CARGO_PKG_VERSION"), kind.as_str());
    match windows_version() {
        Some((product, display, build)) => {
            let _ = writeln!(out, "{product} {display} (build {build}) {}", std::env::consts::ARCH);
        }
        None => {
            let _ = writeln!(out, "{} {}", std::env::consts::OS, std::env::consts::ARCH);
        }
    }
    let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs()).unwrap_or(0);
    let _ = writeln!(out, "Captured at unix {seconds}");
    let _ = writeln!(out, "Startup: {startup}");
    let _ = writeln!(out, "Elevation: {}", if elevated { "administrator" } else { "not elevated" });
    write_registry_tweaks(&mut out, elevated);
    if gpus.is_empty() {
        let _ = writeln!(out, "GPU: none reported");
    }
    for gpu in gpus {
        let name = gpu["name"].as_str().unwrap_or("unknown GPU");
        let driver = gpu["driverVersion"].as_str().unwrap_or("unknown");
        let key = gpu["deviceKey"].as_str().unwrap_or("no device key");
        let _ = writeln!(out, "GPU: {name} | driver {driver} | {key}");
    }
    for name in LOG_FILES {
        let path = root.join(name);
        match read_tail(&path) {
            Some(tail) if !tail.trim().is_empty() => {
                let _ = writeln!(out, "\n--- {name} (last {TAIL_LINES} lines) ---\n{tail}");
            }
            _ => {}
        }
    }
    out
}

/// The tweak engine, flattened for a bug report: whether this host can apply
/// at all, and the last attempt with its resolved steps, the failing step's
/// target and the raw executor error. A toast alone cannot be diagnosed.
fn write_registry_tweaks(out: &mut String, elevated: bool) {
    let capability = super::registry_catalog::apply_capability(super::registry_catalog::ApplyCapability {
        available: cfg!(windows),
        elevated,
    });
    let _ = writeln!(out, "Registry tweaks: apply={} reason={}",
        if capability["available"] == Value::Bool(true) { "available" } else { "unavailable" },
        capability["reason"].as_str().unwrap_or("unknown"));
    let Some(record) = super::registry_catalog::last_apply() else {
        let _ = writeln!(out, "Last registry apply: none this session");
        return;
    };
    let result = &record["result"];
    let _ = writeln!(out, "\n--- last registry apply ---");
    let _ = writeln!(out, "entry={} action={} ok={} canceled={} timedOut={} indeterminate={}",
        record["entryId"].as_str().unwrap_or("unknown"),
        record["action"].as_str().unwrap_or("unknown"),
        result["ok"].as_bool().unwrap_or(false),
        result["canceled"].as_bool().unwrap_or(false),
        result["timedOut"].as_bool().unwrap_or(false),
        result["indeterminate"].as_bool().unwrap_or(false));
    let _ = writeln!(out, "message: {}", result["message"].as_str().unwrap_or(""));
    for step in result["perStep"].as_array().into_iter().flatten() {
        let _ = writeln!(out, "  step {} {} - {}",
            step["step"].as_u64().unwrap_or(0) + 1,
            step["status"].as_str().unwrap_or("unknown"),
            step["label"].as_str().unwrap_or(""));
        if let Some(error) = step["error"].as_str() {
            let _ = writeln!(out, "    error: {error}");
        }
    }
}

fn windows_version() -> Option<(String, String, String)> {
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_LOCAL_MACHINE;
        use winreg::RegKey;
        let key = RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion").ok()?;
        let product = key.get_value::<String, _>("ProductName").ok()?;
        let display = key.get_value::<String, _>("DisplayVersion").unwrap_or_default();
        let build = key.get_value::<String, _>("CurrentBuild").unwrap_or_default();
        Some((product, display, build))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

fn read_tail(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(TAIL_BYTES))).ok()?;
    let mut buffer = Vec::new();
    file.read_to_end(&mut buffer).ok()?;
    let text = String::from_utf8_lossy(&buffer).into_owned();
    let lines: Vec<&str> = text.lines().collect();
    Some(lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn snapshot_names_the_build_gpu_and_log_tail() {
        let root = std::env::temp_dir().join(format!("arcpower-diagnostics-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let log: String = (0..60).map(|index| format!("line {index}\n")).collect();
        std::fs::write(root.join("dialog.log"), log).unwrap();
        let gpus = vec![json!({"name":"Intel Arc B580","driverVersion":"0x1","deviceKey":"pci:test"})];
        let text = render(super::super::native_system::BuildKind::Installed, &root, "registered=true", &gpus, true);
        assert!(text.contains(env!("CARGO_PKG_VERSION")));
        assert!(text.contains("Intel Arc B580"));
        assert!(text.contains("driver 0x1"));
        assert!(text.contains("registered=true"));
        assert!(text.contains("line 59"), "the newest lines are included");
        assert!(!text.contains("line 0\n"), "only the tail is included");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn snapshot_names_the_elevation_and_the_last_tweak_failure() {
        let root = std::env::temp_dir().join(format!("arcpower-diagnostics-tweaks-{}", std::process::id()));
        super::super::registry_catalog::record_last_apply("tdr-delay", "enable", &json!({
            "ok": false,
            "canceled": false,
            "message": "Partial apply: 0 of 4 step(s) landed; step 1 \"TdrDelay: current value recorded before applying\" failed: Access is denied. (os error 5). 3 step(s) not run. Nothing was written, so Revert is a no-op.",
            "perStep": [
                {
                    "step": 0,
                    "ok": false,
                    "status": "failed",
                    "label": "TdrDelay: current value recorded before applying",
                    "error": "Cannot read the snapshot marker for TdrDelay in HKLM\\SOFTWARE\\ArcPower\\Tweaks\\tdr-delay: Access is denied. (os error 5)"
                },
                {
                    "step": 1,
                    "ok": false,
                    "status": "not-run",
                    "label": "TdrDdiDelay: current value recorded before applying"
                }
            ]
        }));
        let text = render(super::super::native_system::BuildKind::Installed, &root, "registered=true", &[], false);
        assert!(text.contains("Elevation: not elevated"), "{text}");
        assert!(text.contains("Registry tweaks: apply=available"), "{text}");
        assert!(text.contains("entry=tdr-delay action=enable ok=false"), "{text}");
        assert!(text.contains("step 1 failed - TdrDelay: current value recorded before applying"), "{text}");
        assert!(text.contains("error: Cannot read the snapshot marker for TdrDelay"), "{text}");
        assert!(text.contains("Access is denied. (os error 5)"), "{text}");
        assert!(text.contains("step 2 not-run - TdrDdiDelay"), "{text}");
    }

    #[test]
    fn the_support_bundle_tails_the_graphics_diagnostic_log() {
        // B4: a graphics failure filed only in memory is invisible to support;
        // the snapshot must read the dedicated file, and the ReBAR log stays.
        assert!(
            LOG_FILES.contains(&"graphics-diagnostic.log"),
            "graphics-diagnostic.log must ride the support bundle: {LOG_FILES:?}"
        );
        assert!(LOG_FILES.contains(&"rebar-diagnostic.log"));
    }

    #[test]
    fn missing_logs_are_skipped_without_failing() {
        let root = std::env::temp_dir().join(format!("arcpower-diagnostics-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let text = render(super::super::native_system::BuildKind::Dev, &root, "registered=false", &[], false);
        assert!(text.contains("GPU: none reported"));
        assert!(text.contains("Startup: registered=false"));
        assert!(!text.contains("webview.log"), "no log section without log files");
    }
}
