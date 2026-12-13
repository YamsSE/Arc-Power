//! RGB MVP vendor-app seam (native, Windows).
//!
//! Supported boards get exactly one outcome here: open the board maker's
//! own RGB application when a matching executable is found under that
//! vendor's Program Files root, otherwise open the vendor's fixed page.
//! This module performs no GPU, display, or device access of any kind and
//! never writes RGB state; all it can do is ask the shell to open a target
//! the host resolved itself. The renderer supplies only one of three
//! vendor keys - never a path or a URL - and no path or URL ever returns
//! to it: status answers only `{"installed": bool}` and open answers only
//! `{"opened": "app" | "page"}`.
//!
//! The scan is bounded (depth, entry count, and path length caps below),
//! skips reparse points, and considers `.exe` files only. The opener is
//! injected in tests so unit tests can never launch a real application.

use super::wire::{decode, WireValue};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// One vendor's fixed launch facts. Every value is host-owned; nothing a
/// renderer sends can change a root, a page, or a match token.
#[derive(Clone, Copy, Debug)]
pub struct VendorSpec {
    pub key: &'static str,
    /// Directory name directly under the Program Files root.
    pub root_name: &'static str,
    /// Fixed vendor page opened when no app is found. HTTPS only, on one
    /// of `hosts`, with a non-empty path (enforced by the validator).
    pub page_url: &'static str,
    pub hosts: &'static [&'static str],
    /// The discriminating filename token (one token of the app name) an
    /// executable stem must contain in its tokenized stem.
    pub match_token: &'static str,
}

const INTEL_SPEC: VendorSpec = VendorSpec {
    key: "intel",
    root_name: "Intel",
    page_url: "https://www.intel.com/content/www/us/en/download/743675/intel-arc-rgb-controller.html",
    hosts: &["intel.com", "www.intel.com"],
    match_token: "rgb",
};

const ASROCK_SPEC: VendorSpec = VendorSpec {
    key: "asrock",
    root_name: "ASRock",
    page_url: "https://www.asrock.com/support/download.asp",
    hosts: &["asrock.com", "www.asrock.com"],
    match_token: "polychrome",
};

const ACER_SPEC: VendorSpec = VendorSpec {
    key: "acer",
    root_name: "Acer",
    page_url: "https://www.acer.com/us-en/support/drivers",
    hosts: &["acer.com", "www.acer.com"],
    match_token: "bifrost",
};

const VENDOR_SPECS: &[VendorSpec] = &[INTEL_SPEC, ASROCK_SPEC, ACER_SPEC];

/// The one vendor a payload may name, or None for any other key.
pub fn vendor_spec(key: &str) -> Option<&'static VendorSpec> {
    VENDOR_SPECS.iter().find(|spec| spec.key == key)
}

/// Scan bounds for the vendor-app search. Kept as values (not literals
/// scattered through the walk) so tests can pin the mechanism with a
/// smaller budget while production uses these caps.
#[derive(Clone, Copy, Debug)]
pub struct ScanLimits {
    pub max_depth: usize,
    pub max_entries: usize,
    pub max_path_chars: usize,
}

const DEFAULT_LIMITS: ScanLimits = ScanLimits { max_depth: 3, max_entries: 400, max_path_chars: 260 };

/// Exactly one string argument naming a known vendor. Unknown keys, extra
/// arguments, and non-string payloads are all errors.
fn parse_vendor_key(args: &Value, channel: &str) -> Result<&'static VendorSpec, String> {
    let WireValue::Array(items) = decode(args)? else {
        return Err(format!("{channel} expects one vendor argument"));
    };
    if items.len() != 1 {
        return Err(format!("{channel} expects one vendor argument"));
    }
    let WireValue::String(key) = &items[0] else {
        return Err(format!("{channel}: vendor must be a string"));
    };
    vendor_spec(key).ok_or_else(|| format!("{channel}: unknown vendor"))
}

/// A page URL is opened only when it is HTTPS, on an allowlisted host for
/// the vendor, carries no userinfo or port, and has a non-empty path. The
/// parsed-URL check (not a string prefix) rejects lookalike hosts such as
/// `www.asrock.com.evil.example` and userinfo tricks.
fn validate_vendor_url(url: &str, hosts: &[&str]) -> Result<(), String> {
    let parsed = url::Url::parse(url).map_err(|_| "rgb-vendor-open: invalid vendor page".to_owned())?;
    let host_ok = parsed.host_str().is_some_and(|host| hosts.contains(&host));
    if parsed.scheme() != "https"
        || !host_ok
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
        || parsed.path().len() <= 1
    {
        return Err("rgb-vendor-open: invalid vendor page".into());
    }
    Ok(())
}

fn validate_vendor_page_url(spec: &VendorSpec) -> Result<(), String> {
    validate_vendor_url(spec.page_url, spec.hosts)
}

/// Split a filename stem into lowercase word tokens on non-alphanumerics
/// and camel-case boundaries, so `PolychromeSYNC` yields
/// ["polychrome", "sync"] and `IntelArcRGBController` yields
/// ["intel", "arc", "rgb", "controller"].
fn stem_tokens(file_name: &str) -> Vec<String> {
    let stem = Path::new(file_name)
        .file_stem()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    let chars: Vec<char> = stem.chars().collect();
    let mut tokens = Vec::new();
    let mut current = String::new();
    for (index, ch) in chars.iter().enumerate() {
        let boundary = if index == 0 || current.is_empty() {
            false
        } else {
            let prev = chars[index - 1];
            let prev_is_lower_or_digit = prev.is_lowercase() || prev.is_ascii_digit();
            let next_is_lower = chars.get(index + 1).is_some_and(|next| next.is_lowercase());
            (!ch.is_alphanumeric())
                || (prev_is_lower_or_digit && ch.is_uppercase())
                || (prev.is_uppercase() && ch.is_uppercase() && next_is_lower)
        };
        if boundary && !current.is_empty() {
            tokens.push(std::mem::take(&mut current).to_lowercase());
        }
        if ch.is_alphanumeric() {
            current.push(*ch);
        } else if !current.is_empty() {
            tokens.push(std::mem::take(&mut current).to_lowercase());
        }
    }
    if !current.is_empty() {
        tokens.push(current.to_lowercase());
    }
    tokens
}

/// An `.exe` file (case-insensitive extension) whose stem tokens contain
/// the vendor's discriminating token. Matching runs over the tokenized
/// stem concatenated back together, so camel compounds whose token is
/// itself camel-spelled (`BiFrost`, `PolychromeSYNC`) still match their
/// single-word token, while unrelated names (`ArcControl`) do not match
/// a token they never spell (`rgb`).
fn candidate_matches(spec: &VendorSpec, file_name: &str) -> bool {
    let is_exe = Path::new(file_name)
        .extension()
        .is_some_and(|ext| ext.to_string_lossy().eq_ignore_ascii_case("exe"));
    if !is_exe {
        return false;
    }
    let tokens = stem_tokens(file_name);
    tokens.iter().any(|token| token == spec.match_token) || tokens.concat().contains(spec.match_token)
}

fn path_too_long(path: &Path, limits: &ScanLimits) -> bool {
    path.to_string_lossy().chars().count() > limits.max_path_chars
}

fn walk(dir: &Path, depth: usize, remaining: &mut usize, spec: &VendorSpec, limits: &ScanLimits) -> Option<PathBuf> {
    if depth > limits.max_depth {
        return None;
    }
    let mut entries: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(read) => read.filter_map(|entry| entry.ok().map(|entry| entry.path())).collect(),
        Err(_) => return None,
    };
    // Deterministic order: the entry budget is spent the same way on
    // every run, and tests can rely on which entries are reached first.
    entries.sort();
    for path in entries {
        if *remaining == 0 {
            return None;
        }
        *remaining -= 1;
        if path_too_long(&path, limits) {
            continue;
        }
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        // Skip reparse points (symlinks/junctions surface here as
        // symlinks): the scan must only walk real directories the
        // vendor installer created.
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            if depth < limits.max_depth {
                if let Some(found) = walk(&path, depth + 1, remaining, spec, limits) {
                    return Some(found);
                }
            }
        } else if metadata.is_file() {
            let name = path.file_name().map(|value| value.to_string_lossy().into_owned()).unwrap_or_default();
            if candidate_matches(spec, &name) {
                return Some(path);
            }
        }
    }
    None
}

/// Bounded search for the vendor app under one vendor root.
fn find_vendor_app_with_limits(root: &Path, spec: &VendorSpec, limits: &ScanLimits) -> Option<PathBuf> {
    let mut remaining = limits.max_entries;
    walk(root, 0, &mut remaining, spec, limits)
}

/// The vendor root under Program Files, when the environment provides it.
fn default_root(spec: &VendorSpec) -> Option<PathBuf> {
    std::env::var_os("ProgramFiles").map(|base| PathBuf::from(base).join(spec.root_name))
}

fn find_vendor_app(spec: &VendorSpec) -> Option<PathBuf> {
    let root = default_root(spec)?;
    find_vendor_app_with_limits(&root, spec, &DEFAULT_LIMITS)
}

/// Presence answer for the status channel. Only a boolean ever leaves
/// this function - the resolved path stays host-side.
fn status_with<F: Fn(&VendorSpec) -> Option<PathBuf>>(spec: &VendorSpec, resolver: &F) -> Value {
    let installed = resolver(spec).is_some_and(|path| path.is_file());
    json!({"installed": installed})
}

/// Open flow with the resolver and opener injected: an existing resolved
/// executable wins; otherwise the validated fixed vendor page opens.
/// Tests inject both sides, so no test reaches the real shell.
fn open_with<F, G>(spec: &VendorSpec, resolver: &F, opener: &G) -> Result<Value, String>
where
    F: Fn(&VendorSpec) -> Option<PathBuf>,
    G: Fn(&str) -> Result<(), String>,
{
    if let Some(path) = resolver(spec) {
        if path.is_file() {
            let target = path.to_str().ok_or("rgb-vendor-open: invalid vendor app path")?;
            opener(target)?;
            return Ok(json!({"opened": "app"}));
        }
    }
    validate_vendor_page_url(spec)?;
    opener(spec.page_url)?;
    Ok(json!({"opened": "page"}))
}

#[cfg(windows)]
fn shell_open(target: &str) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |value: &str| value.encode_utf16().chain(std::iter::once(0)).collect::<Vec<_>>();
    let operation = wide("open");
    let file = wide(target);
    let result = unsafe {
        ShellExecuteW(std::ptr::null_mut(), operation.as_ptr(), file.as_ptr(),
            std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL)
    };
    if (result as isize) <= 32 {
        Err("rgb-vendor-open: the system could not open the vendor app".into())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn shell_open(_target: &str) -> Result<(), String> {
    Err("rgb-vendor-open is only available on Windows".into())
}

/// The two native RGB vendor channels. Claimed unconditionally by the
/// service layer (no mock guard there): mock sessions and non-Windows
/// hosts get the same honest error shape as the other native channels
/// instead of falling through to the compatibility service.
pub fn invoke(channel: &str, args: &Value, mock_mode: bool) -> Result<Value, String> {
    let spec = parse_vendor_key(args, channel)?;
    if mock_mode {
        return Err(format!("{channel} is not available in mock mode"));
    }
    #[cfg(not(windows))]
    {
        let _ = spec;
        return Err(format!("{channel} is only available on Windows"));
    }
    #[cfg(windows)]
    {
        match channel {
            "rgb-vendor-status" => Ok(status_with(spec, &find_vendor_app)),
            "rgb-vendor-open" => open_with(spec, &find_vendor_app, &shell_open),
            other => Err(format!("{other}: unknown rgb vendor channel")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NONCE: AtomicU64 = AtomicU64::new(0);

    fn wire_args(value: &str) -> Value {
        json!({"t": "array", "v": [{"t": "string", "v": value}]})
    }

    fn temp_root(label: &str) -> PathBuf {
        let nonce = NONCE.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "arc-rgb-vendor-{}-{}-{}-{}",
            label,
            std::process::id(),
            nanos,
            nonce
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, b"fixture only").unwrap();
    }

    #[test]
    fn parse_accepts_exactly_one_known_vendor_key() {
        for key in ["intel", "asrock", "acer"] {
            assert_eq!(parse_vendor_key(&wire_args(key), "rgb-vendor-status").unwrap().key, key);
        }
    }

    #[test]
    fn parse_rejects_bad_payloads() {
        let base = "rgb-vendor-status";
        for payload in [
            json!({"t": "array", "v": []}),
            json!({"t": "array", "v": [{"t": "string", "v": "intel"}, {"t": "string", "v": "extra"}]}),
            json!({"t": "array", "v": [{"t": "number", "v": 1}]}),
            json!({"t": "array", "v": [{"t": "null"}]}),
            json!({"t": "array", "v": [{"t": "string", "v": "nvidia"}]}),
            json!({"t": "array", "v": [{"t": "string", "v": ""}]}),
            json!({"t": "array", "v": [{"t": "string", "v": "Intel"}]}),
            json!({"t": "null"}),
            json!({"t": "object", "v": []}),
            json!({"t": "array", "v": [{"t": "string", "v": "intel"}], "extra": true}),
        ] {
            assert!(parse_vendor_key(&payload, base).is_err(), "{payload}");
        }
    }

    #[test]
    fn invoke_in_mock_mode_errors_without_touching_the_shell() {
        assert!(invoke("rgb-vendor-status", &wire_args("intel"), true).unwrap_err().contains("mock"));
        assert!(invoke("rgb-vendor-open", &wire_args("asrock"), true).unwrap_err().contains("mock"));
        assert!(invoke("rgb-vendor-open", &wire_args("nvidia"), true).is_err());
        assert!(invoke("rgb-vendor-status", &json!({"t": "null"}), true).is_err());
    }

    #[test]
    fn vendor_page_constants_pass_the_validator() {
        for spec in VENDOR_SPECS {
            assert!(validate_vendor_page_url(spec).is_ok(), "{}", spec.key);
            assert!(spec.page_url.starts_with("https://"), "{}", spec.key);
            assert!(DEFAULT_LIMITS.max_depth == 3 && DEFAULT_LIMITS.max_entries == 400 && DEFAULT_LIMITS.max_path_chars == 260);
        }
    }

    #[test]
    fn page_validator_requires_https_allowlisted_host_and_path() {
        let hosts: &[&str] = &["asrock.com", "www.asrock.com"];
        for url in [
            "https://www.asrock.com/support/download.asp",
            "https://asrock.com/mb",
            "https://www.asrock.com/",
        ] {
            let expected = url != "https://www.asrock.com/";
            assert_eq!(validate_vendor_url(url, hosts).is_ok(), expected, "{url}");
        }
        for url in [
            "http://www.asrock.com/support",
            "https://www.asrock.com.evil.example/support",
            "https://evil.example/support",
            "https://github.com/YamsSE/Arc-Power",
            "https://www.asrock.com@evil.example/support",
            "https://user:pass@www.asrock.com/support",
            "https://www.asrock.com:8443/support",
            "https://www.asrock.com",
            "not a url",
            "",
        ] {
            assert!(validate_vendor_url(url, hosts).is_err(), "{url}");
        }
    }

    #[test]
    fn candidate_matching_uses_whole_stem_tokens() {
        assert!(candidate_matches(&ASROCK_SPEC, "PolychromeSYNC.exe"));
        assert!(candidate_matches(&ASROCK_SPEC, "ASRockPolychromeSYNC.exe"));
        assert!(candidate_matches(&ASROCK_SPEC, "polychrome.exe"));
        assert!(candidate_matches(&INTEL_SPEC, "IntelArcRGBController.exe"));
        assert!(candidate_matches(&ACER_SPEC, "BiFrostLighting.EXE"));
        for (spec, name) in [
            (&ASROCK_SPEC, "OtherApp.exe"),
            (&ASROCK_SPEC, "PolychromeSYNC.txt"),
            (&INTEL_SPEC, "ArcControl.exe"),
            (&INTEL_SPEC, "IntelArcControl.exe"),
            (&ACER_SPEC, "PredatorSense.exe"),
        ] {
            assert!(!candidate_matches(spec, name), "{name}");
        }
    }

    #[test]
    fn stem_tokens_split_camel_and_acronym_boundaries() {
        assert_eq!(stem_tokens("PolychromeSYNC.exe"), ["polychrome", "sync"]);
        assert_eq!(stem_tokens("IntelArcRGBController.exe"), ["intel", "arc", "rgb", "controller"]);
    }

    #[test]
    fn scan_finds_app_at_root_and_depth_three_but_not_depth_four() {
        let root = temp_root("scan");
        touch(&root.join("ASRock").join("PolychromeSYNC.exe"));
        let vendor_root = root.join("ASRock");
        assert!(find_vendor_app_with_limits(&vendor_root, &ASROCK_SPEC, &DEFAULT_LIMITS).is_some());

        let deep = temp_root("deep");
        touch(&deep.join("a").join("b").join("c").join("PolychromeSYNC.exe"));
        assert!(find_vendor_app_with_limits(&deep, &ASROCK_SPEC, &DEFAULT_LIMITS).is_some());

        let too_deep = temp_root("toodeep");
        touch(&too_deep.join("a").join("b").join("c").join("d").join("PolychromeSYNC.exe"));
        assert!(find_vendor_app_with_limits(&too_deep, &ASROCK_SPEC, &DEFAULT_LIMITS).is_none());

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&deep);
        let _ = std::fs::remove_dir_all(&too_deep);
    }

    #[test]
    fn scan_spends_the_entry_budget_in_sorted_order() {
        let root = temp_root("budget");
        for name in ["aaa.exe", "bbb.exe", "ccc.exe"] {
            touch(&root.join(name));
        }
        touch(&root.join("zzzPolychrome.exe"));
        let tight = ScanLimits { max_depth: 3, max_entries: 3, max_path_chars: 260 };
        assert!(find_vendor_app_with_limits(&root, &ASROCK_SPEC, &tight).is_none());
        assert!(find_vendor_app_with_limits(&root, &ASROCK_SPEC, &DEFAULT_LIMITS).is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scan_skips_non_exe_and_missing_roots_and_rejects_long_paths() {
        let root = temp_root("nonexe");
        touch(&root.join("PolychromeSYNC.txt"));
        assert!(find_vendor_app_with_limits(&root, &ASROCK_SPEC, &DEFAULT_LIMITS).is_none());
        assert!(find_vendor_app_with_limits(&root.join("missing"), &ASROCK_SPEC, &DEFAULT_LIMITS).is_none());
        let long = PathBuf::from("x".repeat(261));
        assert!(path_too_long(&long, &DEFAULT_LIMITS));
        assert!(!path_too_long(Path::new("short.exe"), &DEFAULT_LIMITS));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn open_with_injected_resolver_never_reaches_a_real_app() {
        let root = temp_root("open");
        let exe = root.join("PolychromeSYNC.exe");
        touch(&exe);
        let opened: RefCell<Vec<String>> = RefCell::new(Vec::new());
        let resolver = |_: &VendorSpec| Some(exe.clone());
        let opener = |target: &str| {
            opened.borrow_mut().push(target.to_owned());
            Ok(())
        };
        let value = open_with(&ASROCK_SPEC, &resolver, &opener).unwrap();
        assert_eq!(value, json!({"opened": "app"}));
        assert_eq!(opened.borrow().as_slice(), [exe.to_str().unwrap()]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn open_with_no_app_falls_back_to_the_fixed_page() {
        let opened: RefCell<Vec<String>> = RefCell::new(Vec::new());
        let opener = |target: &str| {
            opened.borrow_mut().push(target.to_owned());
            Ok(())
        };
        let none_resolver = |_: &VendorSpec| None::<PathBuf>;
        let value = open_with(&ASROCK_SPEC, &none_resolver, &opener).unwrap();
        assert_eq!(value, json!({"opened": "page"}));
        assert_eq!(opened.borrow().as_slice(), [ASROCK_SPEC.page_url]);

        // A resolver hit that is not an existing file also falls back.
        let stale = |_: &VendorSpec| Some(PathBuf::from("definitely-not-present-rgb-fixture.exe"));
        assert_eq!(open_with(&ASROCK_SPEC, &stale, &opener).unwrap(), json!({"opened": "page"}));

        let failing = |_: &str| Err("fixture open failure".to_owned());
        assert!(open_with(&ASROCK_SPEC, &none_resolver, &failing).unwrap_err().contains("fixture"));
    }

    #[test]
    fn status_with_injected_resolver_answers_only_installed() {
        let root = temp_root("status");
        let exe = root.join("PolychromeSYNC.exe");
        touch(&exe);
        assert_eq!(status_with(&ASROCK_SPEC, &|_| Some(exe.clone())), json!({"installed": true}));
        assert_eq!(status_with(&ASROCK_SPEC, &|_| None::<PathBuf>), json!({"installed": false}));
        let _ = std::fs::remove_dir_all(&root);
    }
}