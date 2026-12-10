//! Reboot-aware assessment of the Windows TDR (Timeout Detection and
//! Recovery) policy: `TdrLevel`, `TdrDelay` and `TdrDdiDelay` under
//! `HKLM\SYSTEM\CurrentControlSet\Control\GraphicsDrivers`.
//!
//! Phase 1 of the TDR policy task: pure, fixture-tested, and read once by the
//! host at launch. No detection result, run gate or renderer surface consumes
//! it yet, and no lane in this module touches a GPU.
//!
//! Windows loads the TDR policy with the display driver stack, so an edited
//! registry value does not take effect until the machine reboots. The
//! assessment is therefore **boot-aware**: the module records the values that
//! were live at this boot's first observation (`%APPDATA%\ArcPower\tdr-policy.json`,
//! written through a unique temporary file and an atomic `MoveFileExW`
//! replacement) and compares the current registry against them. A mismatch
//! makes the verdict "reboot pending", while the state still describes the
//! policy that is actually in force.
//!
//! Read-only by construction: the only registry surface here is
//! [`TdrRegistry::read`], so no code path in this module can write HKLM. The
//! privileged `tdr-delay` tweak in [`super::registry_catalog`] stays the sole
//! owner of the registry write.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Registry key holding the TDR policy values. Shared with `registry_catalog`'s
/// `tdr-delay` tweak, which owns the privileged write.
pub const TDR_KEY_PATH: &str = r"SYSTEM\CurrentControlSet\Control\GraphicsDrivers";

/// Windows default `TdrLevel`: TDR enabled.
pub const TDR_LEVEL_DEFAULT: u32 = 3;
/// Windows default `TdrDelay`, in seconds, when the value is absent.
pub const TDR_DELAY_DEFAULT_SEC: u32 = 2;
/// Windows default `TdrDdiDelay`, in seconds, when the value is absent.
pub const TDR_DDI_DELAY_DEFAULT_SEC: u32 = 5;
/// Longest device timeout a verdict accepts as safe. Anything above it can reset
/// the GPU driver in the middle of a long compute run.
pub const TDR_SAFE_MAX_DELAY_SEC: u32 = 5;
/// How far the recorded boot epoch may drift before the record is treated as
/// another boot's. Wall-clock corrections inside a boot stay below this.
pub const BOOT_EPOCH_TOLERANCE_MS: u64 = 120_000;
/// The effective policy is not safe.
pub const CODE_UNSAFE: &str = "tdr-policy-unsafe";
/// The effective policy is safe but the live registry differs; a reboot applies it.
pub const CODE_REBOOT_PENDING: &str = "tdr-reboot-pending";
/// The policy could not be assessed. Tuning stays blocked.
pub const CODE_UNKNOWN: &str = "tdr-policy-unknown";

/// State file name inside the application data root.
pub const STATE_FILE_NAME: &str = "tdr-policy.json";

/// The three registry values that make up the Windows TDR policy. `None` means
/// the value is absent, which Windows answers with its documented default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TdrValues {
    pub level: Option<u32>,
    pub delay_sec: Option<u32>,
    pub ddi_delay_sec: Option<u32>,
}

impl TdrValues {
    /// Safe ⇔ (`TdrLevel` absent or 3) and (`TdrDelay` absent or ≤ 5 s) and
    /// (`TdrDdiDelay` absent or ≤ 5 s). An absent value is the Windows default,
    /// which is always inside the envelope; `0` is a valid, shorter timeout.
    pub fn is_safe(&self) -> bool {
        let level_ok = self.level.is_none_or(|level| level == TDR_LEVEL_DEFAULT);
        let delay_ok = self.delay_sec.is_none_or(|delay| delay <= TDR_SAFE_MAX_DELAY_SEC);
        let ddi_ok = self.ddi_delay_sec.is_none_or(|delay| delay <= TDR_SAFE_MAX_DELAY_SEC);
        level_ok && delay_ok && ddi_ok
    }

    /// The policy Windows actually loads: an absent value means the documented
    /// default. Two observations that differ only by absence vs an explicit
    /// default are the SAME policy, so a boot comparison must normalise both
    /// before calling the difference a pending change.
    fn with_defaults(&self) -> TdrValues {
        TdrValues {
            level: Some(self.level.unwrap_or(TDR_LEVEL_DEFAULT)),
            delay_sec: Some(self.delay_sec.unwrap_or(TDR_DELAY_DEFAULT_SEC)),
            ddi_delay_sec: Some(self.ddi_delay_sec.unwrap_or(TDR_DDI_DELAY_DEFAULT_SEC)),
        }
    }

    /// Why the values leave the safe envelope, in registry order. Empty when safe.
    fn unsafe_reasons(&self) -> Vec<String> {
        let mut reasons = Vec::new();
        if let Some(level) = self.level.filter(|level| *level != TDR_LEVEL_DEFAULT) {
            reasons.push(format!("TdrLevel={level} (expected {TDR_LEVEL_DEFAULT})"));
        }
        if let Some(delay) = self.delay_sec.filter(|delay| *delay > TDR_SAFE_MAX_DELAY_SEC) {
            reasons.push(format!("TdrDelay={delay}s (> {TDR_SAFE_MAX_DELAY_SEC}s)"));
        }
        if let Some(delay) = self.ddi_delay_sec.filter(|delay| *delay > TDR_SAFE_MAX_DELAY_SEC) {
            reasons.push(format!("TdrDdiDelay={delay}s (> {TDR_SAFE_MAX_DELAY_SEC}s)"));
        }
        reasons
    }

    /// Human-readable values, naming the Windows default for each absent entry.
    fn summary(&self) -> String {
        let level = match self.level {
            Some(level) => format!("TdrLevel={level}"),
            None => format!("TdrLevel=default ({TDR_LEVEL_DEFAULT})"),
        };
        let delay = match self.delay_sec {
            Some(delay) => format!("TdrDelay={delay}s"),
            None => format!("TdrDelay=default ({TDR_DELAY_DEFAULT_SEC}s)"),
        };
        let ddi = match self.ddi_delay_sec {
            Some(delay) => format!("TdrDdiDelay={delay}s"),
            None => format!("TdrDdiDelay=default ({TDR_DDI_DELAY_DEFAULT_SEC}s)"),
        };
        format!("{level}, {delay}, {ddi}")
    }
}

/// Assessment outcome. Only `Safe` unblocks long-run tuning; `Unknown` fails
/// closed and must never be treated as `Safe`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TdrState {
    Safe,
    Unsafe,
    Unknown,
}

impl TdrState {
    /// Stable label shared by the state file, logs and the renderer.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Safe => "safe",
            Self::Unsafe => "unsafe",
            Self::Unknown => "unknown",
        }
    }
}

/// The assessment of one observation. `effective` carries the boot-time values
/// the verdict is computed from; `observed` carries the live registry read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TdrVerdict {
    pub state: TdrState,
    pub code: Option<&'static str>,
    pub reboot_pending: bool,
    pub effective: Option<TdrValues>,
    pub observed: Option<TdrValues>,
    pub reasons: Vec<String>,
    pub detail: String,
}

impl TdrVerdict {
    fn unknown(observed: Option<TdrValues>, reason: String) -> Self {
        Self {
            state: TdrState::Unknown,
            code: Some(CODE_UNKNOWN),
            reboot_pending: false,
            effective: None,
            observed,
            detail: format!(
                "TDR policy cannot be assessed: {reason}. Long-run tuning stays blocked until it can be assessed."
            ),
            reasons: vec![reason],
        }
    }

    fn assessed(effective: TdrValues, observed: TdrValues, reboot_pending: bool) -> Self {
        let safe = effective.is_safe();
        let reasons = effective.unsafe_reasons();
        let mut detail = if safe {
            format!("TDR policy is safe: {}.", effective.summary())
        } else {
            format!(
                "TDR policy is unsafe: {}; Windows may reset the GPU driver while a long run is in flight.",
                reasons.join("; ")
            )
        };
        if reboot_pending {
            detail.push_str(
                " The live registry differs from the values Windows loaded at boot, so the change takes effect after a reboot.",
            );
        }
        let code = if !safe {
            Some(CODE_UNSAFE)
        } else if reboot_pending {
            Some(CODE_REBOOT_PENDING)
        } else {
            None
        };
        Self {
            state: if safe { TdrState::Safe } else { TdrState::Unsafe },
            code,
            reboot_pending,
            effective: Some(effective),
            observed: Some(observed),
            reasons,
            detail,
        }
    }
}

/// Anything that can produce a verdict. Phase 2 will hold one of these per host
/// so run starts and requests share a single assessment surface.
pub trait TdrSource: Send + Sync {
    fn verdict(&self) -> TdrVerdict;

    /// The run-start assessment seam. A source that caches returns the cached
    /// verdict; a source that cannot cache simply re-reads. Either way a run
    /// start evaluates the policy exactly once.
    fn cached(&self) -> TdrVerdict {
        self.verdict()
    }

    /// Drop any cached verdict so the next [`Self::cached`] reassesses.
    ///
    /// The host holds one source for the process lifetime, so without this a
    /// registry edit made in-session (the consented `tdr-delay` tweak or its
    /// revert) would not reach the NEXT run's `observed`/`rebootPending`. A
    /// source that does not cache has nothing to drop.
    fn invalidate(&self) {}
}

/// Live registry read. The trait exposes no write, so nothing reachable from
/// this module can modify HKLM.
pub trait TdrRegistry: Send + Sync {
    /// `Ok(values)` with `None` for each absent value; `Err` when the policy
    /// cannot be read at all. A partial read is an error, never a default.
    fn read(&self) -> Result<TdrValues, String>;
}

/// Injectable time source: milliseconds since boot plus wall-clock milliseconds
/// since the Unix epoch, so a boot epoch is `wall - uptime`.
pub trait TdrClock: Send + Sync {
    fn uptime_ms(&self) -> u64;
    fn wall_ms(&self) -> u64;
}

/// Persistence seam for the boot-time record. It speaks JSON text so the state
/// schema stays private to this module.
pub trait TdrStateStore: Send + Sync {
    /// `Ok(None)` when no record exists; `Err` when a record exists but cannot
    /// be read.
    fn read(&self) -> Result<Option<String>, String>;
    fn write(&self, json: &str) -> Result<(), String>;
}

/// The persisted boot-time record: the values Windows loaded at this boot's
/// first observation, plus that boot's identity.
///
/// Every field is required, and an absent registry value is written as an
/// explicit null. A record that omits one of the three policy fields is
/// therefore incomplete rather than "all absent": absent is the Windows
/// default, which is what the safe rule trusts, so a truncated record must
/// never inherit it. Serde also renders a missing Option key as None, so
/// presence is checked by parse_record before the record is trusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TdrStateFile {
    boot_time_ms: u64,
    level: Option<u32>,
    delay_sec: Option<u32>,
    ddi_delay_sec: Option<u32>,
    observed_at_ms: u64,
}

impl TdrStateFile {
    fn values(&self) -> TdrValues {
        TdrValues {
            level: self.level,
            delay_sec: self.delay_sec,
            ddi_delay_sec: self.ddi_delay_sec,
        }
    }

    fn from_observation(boot_time_ms: u64, observed: TdrValues, observed_at_ms: u64) -> Self {
        Self {
            boot_time_ms,
            level: observed.level,
            delay_sec: observed.delay_sec,
            ddi_delay_sec: observed.ddi_delay_sec,
            observed_at_ms,
        }
    }
}

/// Keys every record must carry. Option values deserialize a missing key to
/// None exactly like an explicit null, so presence is checked separately: a
/// truncated record must not become the all-absent (safe) defaults.
const REQUIRED_RECORD_FIELDS: [&str; 5] =
    ["bootTimeMs", "level", "delaySec", "ddiDelaySec", "observedAtMs"];

/// Parse a persisted record, rejecting any document that omits a required key.
fn parse_record(json: &str) -> Result<TdrStateFile, String> {
    let value: Value = serde_json::from_str(json).map_err(|error| error.to_string())?;
    let object = value
        .as_object()
        .ok_or_else(|| "the record is not a JSON object".to_string())?;
    for field in REQUIRED_RECORD_FIELDS {
        if !object.contains_key(field) {
            return Err(format!("the record is missing {field}"));
        }
    }
    serde_json::from_value(value).map_err(|error| error.to_string())
}

/// `%APPDATA%\ArcPower\tdr-policy.json`.
pub fn state_file_path(root: &Path) -> PathBuf {
    root.join(STATE_FILE_NAME)
}

/// Whether a missing or unusable record is fatal for this call.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MissingRecord {
    /// Per-run assessment: fail closed (`Unknown`), never `Safe`.
    FailClosed,
    /// Launch snapshot: the host is the boot's authoritative observation point,
    /// so a missing or unusable record is replaced with this boot's live values.
    RecordThisBoot,
}

/// Boot-aware TDR policy assessor.
pub struct TdrPolicy {
    registry: Box<dyn TdrRegistry>,
    clock: Box<dyn TdrClock>,
    store: Box<dyn TdrStateStore>,
    cache: Mutex<Option<TdrVerdict>>,
}

impl TdrPolicy {
    pub fn new(
        registry: Box<dyn TdrRegistry>,
        clock: Box<dyn TdrClock>,
        store: Box<dyn TdrStateStore>,
    ) -> Self {
        Self { registry, clock, store, cache: Mutex::new(None) }
    }

    /// The production wiring: live registry, system clock, and the state file
    /// inside `root`.
    pub fn system(root: &Path) -> Self {
        #[cfg(windows)]
        let registry: Box<dyn TdrRegistry> = Box::new(WinregTdrRegistry);
        #[cfg(not(windows))]
        let registry: Box<dyn TdrRegistry> = Box::new(UnsupportedTdrRegistry);
        Self::new(
            registry,
            Box::new(SystemTdrClock),
            Box::new(FileTdrStateStore::new(state_file_path(root))),
        )
    }

    /// Re-reads the live registry and compares it with this boot's recorded
    /// values. Fails closed when the record is missing or unusable.
    pub fn verdict(&self) -> TdrVerdict {
        self.assess(MissingRecord::FailClosed)
    }

    /// Launch-time snapshot: records this boot's values when no usable record
    /// exists, then reports the verdict. A same-boot record is preserved so a
    /// registry edit made earlier in this boot still reads as reboot-pending.
    pub fn launch_snapshot(&self) -> TdrVerdict {
        self.assess(MissingRecord::RecordThisBoot)
    }

    /// Per-run-start cache: the first caller assesses, later callers reuse the
    /// verdict until [`Self::invalidate`] or [`Self::refresh`].
    pub fn cached(&self) -> TdrVerdict {
        if let Ok(cache) = self.cache.lock() {
            if let Some(verdict) = cache.as_ref() {
                return verdict.clone();
            }
        }
        let verdict = self.verdict();
        if let Ok(mut cache) = self.cache.lock() {
            *cache = Some(verdict.clone());
        }
        verdict
    }

    /// Drops the cached verdict so the next [`Self::cached`] assesses again.
    pub fn invalidate(&self) {
        if let Ok(mut cache) = self.cache.lock() {
            *cache = None;
        }
    }

    /// Re-assesses now and caches the result.
    pub fn refresh(&self) -> TdrVerdict {
        self.invalidate();
        self.cached()
    }

    fn assess(&self, missing: MissingRecord) -> TdrVerdict {
        let wall_ms = self.clock.wall_ms();
        let boot_time_ms = wall_ms.saturating_sub(self.clock.uptime_ms());
        let observed = match self.registry.read() {
            Ok(values) => values,
            Err(error) => {
                return TdrVerdict::unknown(
                    None,
                    format!("the live TDR registry could not be read ({error})"),
                );
            }
        };

        let mut record: Option<TdrStateFile> = None;
        let mut problem: Option<String> = None;
        match self.store.read() {
            Ok(Some(json)) => match parse_record(&json) {
                Ok(state) => record = Some(state),
                Err(error) => {
                    problem = Some(format!("the TDR policy state file is corrupt ({error})"));
                }
            },
            Ok(None) => problem = Some("the TDR policy state file is missing".to_string()),
            Err(error) => {
                problem = Some(format!("the TDR policy state file could not be read ({error})"));
            }
        }

        if let Some(record) = record {
            if boot_time_ms.abs_diff(record.boot_time_ms) <= BOOT_EPOCH_TOLERANCE_MS {
                // Same boot: the registry values loaded at boot are still in
                // force, so the verdict comes from them, not from the edit.
                let effective = record.values();
                // Compare the policy Windows actually applies, not the raw
                // spelling: an absent value and its documented default are the
                // same policy and must not read as a pending change.
                let reboot_pending = effective.with_defaults() != observed.with_defaults();
                return TdrVerdict::assessed(effective, observed, reboot_pending);
            }
            // A recorded epoch more than two minutes away belongs to another
            // boot: the live values are this boot's effective policy.
        } else if let Some(problem) = problem {
            if missing == MissingRecord::FailClosed {
                return TdrVerdict::unknown(Some(observed), problem);
            }
            // Launch: a derived cache that cannot be read is replaced from the
            // live registry instead of blocking tuning for the whole boot.
        }

        self.persist(&TdrStateFile::from_observation(boot_time_ms, observed, wall_ms));
        TdrVerdict::assessed(observed, observed, false)
    }

    fn persist(&self, record: &TdrStateFile) {
        let json = match serde_json::to_string(record) {
            Ok(json) => json,
            Err(error) => {
                eprintln!("[tdr] policy state could not be serialized: {error}");
                return;
            }
        };
        if let Err(error) = self.store.write(&json) {
            // Not fatal: the verdict describes the observation just made, and
            // the next launch re-derives this boot's record from live values.
            eprintln!("[tdr] policy state file could not be written: {error}");
        }
    }
}

impl TdrSource for TdrPolicy {
    fn verdict(&self) -> TdrVerdict {
        TdrPolicy::verdict(self)
    }

    fn cached(&self) -> TdrVerdict {
        TdrPolicy::cached(self)
    }

    fn invalidate(&self) {
        TdrPolicy::invalidate(self)
    }
}

/// Launch-time snapshot of the real policy in `root`. Read-only against the
/// registry; the only write is the state file.
pub fn launch_snapshot(root: &Path) -> TdrVerdict {
    TdrPolicy::system(root).launch_snapshot()
}

/// Milliseconds since boot (`GetTickCount64`) and wall-clock milliseconds.
pub struct SystemTdrClock;

impl TdrClock for SystemTdrClock {
    fn uptime_ms(&self) -> u64 {
        #[cfg(windows)]
        {
            // SAFETY: GetTickCount64 takes no arguments, cannot fail, and
            // returns milliseconds since the system started.
            unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
        }
        #[cfg(not(windows))]
        {
            0
        }
    }

    fn wall_ms(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0)
    }
}

/// Read-only `winreg` access to the TDR policy key.
#[cfg(windows)]
pub struct WinregTdrRegistry;

#[cfg(windows)]
impl TdrRegistry for WinregTdrRegistry {
    fn read(&self) -> Result<TdrValues, String> {
        use winreg::{enums::HKEY_LOCAL_MACHINE, RegKey};
        let key = RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey(TDR_KEY_PATH)
            .map_err(|error| format!("cannot open HKLM\\{TDR_KEY_PATH}: {error}"))?;
        Ok(TdrValues {
            level: read_dword(&key, "TdrLevel")?,
            delay_sec: read_dword(&key, "TdrDelay")?,
            ddi_delay_sec: read_dword(&key, "TdrDdiDelay")?,
        })
    }
}

/// One `REG_DWORD`. Absent is `Ok(None)`; any other failure, including a value
/// stored with the wrong type, is an error so the caller fails closed.
#[cfg(windows)]
fn read_dword(key: &winreg::RegKey, name: &str) -> Result<Option<u32>, String> {
    match key.get_value::<u32, _>(name) {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("cannot read {name}: {error}")),
    }
}

/// Non-Windows builds have no TDR policy; the verdict fails closed.
#[cfg(not(windows))]
pub struct UnsupportedTdrRegistry;

#[cfg(not(windows))]
impl TdrRegistry for UnsupportedTdrRegistry {
    fn read(&self) -> Result<TdrValues, String> {
        Err("the TDR policy is only readable on Windows".to_string())
    }
}

/// Atomic JSON file store for the boot-time record.
pub struct FileTdrStateStore {
    path: PathBuf,
}

impl FileTdrStateStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl TdrStateStore for FileTdrStateStore {
    fn read(&self) -> Result<Option<String>, String> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(format!("cannot read {}: {error}", self.path.display()));
            }
        };
        let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf][..]).unwrap_or(&bytes);
        let text = String::from_utf8(bytes.to_vec())
            .map_err(|error| format!("{} is not UTF-8: {error}", self.path.display()))?;
        Ok(Some(text))
    }

    fn write(&self, json: &str) -> Result<(), String> {
        let mut bytes = json.as_bytes().to_vec();
        bytes.push(b'\n');
        write_atomically(&self.path, &bytes)
    }
}

/// Unique temporary file in the destination directory, flushed and synced,
/// then replaced with `MoveFileExW` (`MOVEFILE_REPLACE_EXISTING |
/// MOVEFILE_WRITE_THROUGH`). A reader therefore sees either the previous record
/// or the new one, never a partial write.
fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let directory = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    fs::create_dir_all(directory)
        .map_err(|error| format!("cannot create {}: {error}", directory.display()))?;
    super::store_file::reject_reparse_components(directory)?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(STATE_FILE_NAME);
    let temporary = directory.join(format!(
        ".{file_name}.{}.{:032x}.tmp",
        std::process::id(),
        rand::random::<u128>()
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|error| format!("cannot create {}: {error}", temporary.display()))?;
        file.write_all(bytes)
            .map_err(|error| format!("cannot write {}: {error}", temporary.display()))?;
        file.flush()
            .map_err(|error| format!("cannot flush {}: {error}", temporary.display()))?;
        file.sync_all()
            .map_err(|error| format!("cannot sync {}: {error}", temporary.display()))?;
        drop(file);
        super::store_file::atomic_replace(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// Wall clock at this boot's start. `wall - uptime` reproduces it exactly,
    /// so every same-boot case below compares equal to the recorded epoch.
    const BOOT_WALL_MS: u64 = 1_765_000_000_000;
    const SAME_BOOT_WALL_MS: u64 = BOOT_WALL_MS + 600_000;
    const SAME_BOOT_UPTIME_MS: u64 = 600_000;

    fn values(level: Option<u32>, delay_sec: Option<u32>, ddi_delay_sec: Option<u32>) -> TdrValues {
        TdrValues { level, delay_sec, ddi_delay_sec }
    }

    fn safe_values() -> TdrValues {
        values(Some(3), Some(2), Some(5))
    }

    fn state_text(boot_time_ms: u64, values: TdrValues) -> String {
        let record = TdrStateFile::from_observation(boot_time_ms, values, boot_time_ms.saturating_add(500));
        serde_json::to_string(&record).unwrap()
    }

    #[derive(Clone, Copy)]
    struct FixedClock {
        wall_ms: u64,
        uptime_ms: u64,
    }

    impl TdrClock for FixedClock {
        fn uptime_ms(&self) -> u64 {
            self.uptime_ms
        }
        fn wall_ms(&self) -> u64 {
            self.wall_ms
        }
    }

    /// Injected registry. Read-only is structural: `TdrRegistry` has one method,
    /// `read`, and the real implementation only calls `open_subkey`/`get_value`.
    /// `writes` is a standing tripwire, not a behavioural observation: it can
    /// only move if a write seam is ever added here and driven from the
    /// assessment, which is exactly the change that must fail these tests.
    #[derive(Clone)]
    struct RecordingRegistry {
        values: Result<TdrValues, String>,
        reads: Arc<AtomicUsize>,
        writes: Arc<AtomicUsize>,
    }

    impl RecordingRegistry {
        fn new(values: Result<TdrValues, String>) -> Self {
            Self { values, reads: Arc::new(AtomicUsize::new(0)), writes: Arc::new(AtomicUsize::new(0)) }
        }
        fn reads(&self) -> usize {
            self.reads.load(Ordering::SeqCst)
        }
        fn writes(&self) -> usize {
            self.writes.load(Ordering::SeqCst)
        }
    }

    impl TdrRegistry for RecordingRegistry {
        fn read(&self) -> Result<TdrValues, String> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.values.clone()
        }
    }

    #[derive(Clone)]
    enum StoreSlot {
        Missing,
        Unreadable,
        Json(String),
    }

    #[derive(Clone)]
    struct MemStore {
        slot: Arc<Mutex<StoreSlot>>,
        writes: Arc<AtomicUsize>,
    }

    impl MemStore {
        fn new(slot: StoreSlot) -> Self {
            Self { slot: Arc::new(Mutex::new(slot)), writes: Arc::new(AtomicUsize::new(0)) }
        }
        fn missing() -> Self {
            Self::new(StoreSlot::Missing)
        }
        fn unreadable() -> Self {
            Self::new(StoreSlot::Unreadable)
        }
        fn from_json(json: &str) -> Self {
            Self::new(StoreSlot::Json(json.to_string()))
        }
        fn writes(&self) -> usize {
            self.writes.load(Ordering::SeqCst)
        }
        fn content(&self) -> Option<String> {
            match &*self.slot.lock().unwrap() {
                StoreSlot::Json(text) => Some(text.clone()),
                _ => None,
            }
        }
    }

    impl TdrStateStore for MemStore {
        fn read(&self) -> Result<Option<String>, String> {
            match &*self.slot.lock().unwrap() {
                StoreSlot::Missing => Ok(None),
                StoreSlot::Unreadable => Err("injected read failure".to_string()),
                StoreSlot::Json(text) => Ok(Some(text.clone())),
            }
        }
        fn write(&self, json: &str) -> Result<(), String> {
            self.writes.fetch_add(1, Ordering::SeqCst);
            *self.slot.lock().unwrap() = StoreSlot::Json(json.to_string());
            Ok(())
        }
    }

    fn policy(
        registry: &RecordingRegistry,
        store: &MemStore,
        wall_ms: u64,
        uptime_ms: u64,
    ) -> TdrPolicy {
        TdrPolicy::new(
            Box::new(registry.clone()),
            Box::new(FixedClock { wall_ms, uptime_ms }),
            Box::new(store.clone()),
        )
    }

    fn same_boot_policy(registry: &RecordingRegistry, store: &MemStore) -> TdrPolicy {
        policy(registry, store, SAME_BOOT_WALL_MS, SAME_BOOT_UPTIME_MS)
    }

    /// Same-boot policy over an arbitrary registry seam.
    fn policy_with(registry: Box<dyn TdrRegistry>, store: &MemStore) -> TdrPolicy {
        TdrPolicy::new(
            registry,
            Box::new(FixedClock { wall_ms: SAME_BOOT_WALL_MS, uptime_ms: SAME_BOOT_UPTIME_MS }),
            Box::new(store.clone()),
        )
    }

    /// A registry a test can edit between two run starts, standing in for the
    /// consented `tdr-delay` write/revert.
    #[derive(Clone)]
    struct EditableRegistry {
        values: Arc<Mutex<TdrValues>>,
        reads: Arc<AtomicUsize>,
    }

    impl EditableRegistry {
        fn new(values: TdrValues) -> Self {
            Self { values: Arc::new(Mutex::new(values)), reads: Arc::new(AtomicUsize::new(0)) }
        }
        fn set(&self, values: TdrValues) {
            *self.values.lock().unwrap() = values;
        }
        fn reads(&self) -> usize {
            self.reads.load(Ordering::SeqCst)
        }
    }

    impl TdrRegistry for EditableRegistry {
        fn read(&self) -> Result<TdrValues, String> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Ok(*self.values.lock().unwrap())
        }
    }

    fn assert_no_writes(registry: &RecordingRegistry, store: &MemStore, context: &str) {
        assert_eq!(store.writes(), 0, "{context}: the state file must not be rewritten");
        assert_eq!(registry.writes(), 0, "{context}: no HKLM write path exists");
    }

    // ---- shared golden fixture ------------------------------------------------

    #[derive(Deserialize)]
    struct Fixture {
        cases: Vec<FixtureCase>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct FixtureCase {
        id: String,
        #[serde(default)]
        description: String,
        now: FixtureNow,
        #[serde(default)]
        observed: Option<TdrValues>,
        #[serde(default)]
        observed_error: Option<String>,
        state: FixtureState,
        #[serde(default)]
        mode: Option<String>,
        expect: FixtureExpect,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct FixtureNow {
        wall_ms: u64,
        uptime_ms: u64,
    }

    #[derive(Deserialize)]
    struct FixtureState {
        kind: String,
        #[serde(default)]
        file: Option<Value>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct FixtureExpect {
        state: String,
        #[serde(default)]
        code: Option<String>,
        reboot_pending: bool,
        #[serde(default)]
        effective: Option<TdrValues>,
        #[serde(default)]
        observed: Option<TdrValues>,
        writes: u64,
        #[serde(default)]
        reasons: Option<Vec<String>>,
        #[serde(default)]
        detail_includes: Vec<String>,
        #[serde(default)]
        file_after: Option<Value>,
    }

    fn fixture_cases() -> Vec<FixtureCase> {
        let fixture: Fixture =
            serde_json::from_str(include_str!("fixtures/tdr-policy-cases.json")).unwrap();
        fixture.cases
    }

    fn store_for(state: &FixtureState) -> MemStore {
        match state.kind.as_str() {
            "missing" => MemStore::missing(),
            "unreadable" => MemStore::unreadable(),
            "corrupt" => MemStore::from_json("{ this is not the state file"),
            "present" => MemStore::from_json(
                &serde_json::to_string(state.file.as_ref().expect("a present state needs a file")).unwrap(),
            ),
            other => panic!("unknown fixture state kind {other}"),
        }
    }

    #[test]
    fn golden_cases_match_the_shared_fixture() {
        let cases = fixture_cases();
        let expected = [
            "all-absent-safe",
            "delay-5-safe",
            "delay-6-unsafe",
            "delay-60-unsafe",
            "level-0-unsafe",
            "level-3-safe",
            "ddi-60-unsafe",
            "level-0xffffffff-unsafe",
            "delay-0-safe",
            "corrupt-state-file-unknown",
            "missing-state-file-unknown",
            "unreadable-state-file-unknown",
            "record-missing-policy-fields-unknown",
            "record-missing-single-field-unknown",
            "registry-error-unknown",
            "safe-effective-unsafe-live-same-boot",
            "unsafe-effective-safe-live-same-boot",
            "new-boot-rollover-recomputes",
            "boot-record-within-tolerance-same-boot",
            "boot-record-beyond-tolerance-new-boot",
            "launch-records-missing-state-file",
            "launch-preserves-same-boot-effective",
            "launch-replaces-corrupt-state-file",
            "launch-repairs-record-missing-fields",
            "absent-record-matches-explicit-default-live",
            "explicit-default-record-matches-absent-live",
            "explicit-default-record-still-sees-a-real-change",
        ];
        let ids: Vec<&str> = cases.iter().map(|case| case.id.as_str()).collect();
        assert_eq!(ids, expected.to_vec(), "the golden set is the contract; deleting a case must fail");
        for case in &cases {
            let store = store_for(&case.state);
            let registry = RecordingRegistry::new(match &case.observed_error {
                Some(error) => Err(error.clone()),
                None => Ok(case.observed.unwrap_or_default()),
            });
            let assessed = policy(&registry, &store, case.now.wall_ms, case.now.uptime_ms);
            let verdict = match case.mode.as_deref().unwrap_or("verdict") {
                "launch" => assessed.launch_snapshot(),
                "verdict" => assessed.verdict(),
                other => panic!("unknown fixture mode {other}"),
            };
            let context = format!("{} ({})", case.id, case.description);
            assert_eq!(verdict.state.as_str(), case.expect.state, "{context}: state");
            assert_eq!(verdict.code, case.expect.code.as_deref(), "{context}: code");
            assert_eq!(verdict.reboot_pending, case.expect.reboot_pending, "{context}: rebootPending");
            assert_eq!(verdict.effective, case.expect.effective, "{context}: effective");
            assert_eq!(
                verdict.observed,
                case.expect.observed.or(case.observed),
                "{context}: observed"
            );
            assert_eq!(u64::try_from(store.writes()).unwrap(), case.expect.writes, "{context}: state file writes");
            assert_eq!(registry.writes(), 0, "{context}: the assessment never writes the registry");
            if let Some(reasons) = &case.expect.reasons {
                assert_eq!(&verdict.reasons, reasons, "{context}: reasons");
            }
            for needle in &case.expect.detail_includes {
                assert!(
                    verdict.detail.contains(needle),
                    "{context}: detail {:?} lacks {needle:?}",
                    verdict.detail
                );
            }
            if let Some(expected) = &case.expect.file_after {
                let written: Value = serde_json::from_str(&store.content().expect("state file written")).unwrap();
                assert_eq!(&written, expected, "{context}: state file after the call");
            }
        }
    }

    // ---- boot-epoch handling --------------------------------------------------

    #[test]
    fn boot_epoch_rollover_recomputes_from_live_and_clears_pending() {
        // The record belongs to the previous boot, where the tweak was applied.
        let previous = state_text(BOOT_WALL_MS - 3_600_000, values(Some(3), Some(60), Some(60)));
        let store = MemStore::from_json(&previous);
        let registry = RecordingRegistry::new(Ok(safe_values()));

        let verdict = same_boot_policy(&registry, &store).verdict();

        assert_eq!(verdict.state, TdrState::Safe, "the live values are this boot's policy");
        assert_eq!(verdict.code, None);
        assert!(!verdict.reboot_pending, "a new boot clears the pending flag");
        assert_eq!(verdict.effective, Some(safe_values()));
        assert_eq!(store.writes(), 1, "the new boot's record is persisted");

        let written: Value = serde_json::from_str(&store.content().unwrap()).unwrap();
        assert_eq!(
            written,
            json!({
                "bootTimeMs": BOOT_WALL_MS,
                "level": 3,
                "delaySec": 2,
                "ddiDelaySec": 5,
                "observedAtMs": SAME_BOOT_WALL_MS,
            })
        );
    }

    #[test]
    fn the_boot_record_within_the_two_minute_tolerance_is_the_same_boot() {
        let near = state_text(BOOT_WALL_MS + 119_000, safe_values());
        let store = MemStore::from_json(&near);
        let registry = RecordingRegistry::new(Ok(values(Some(3), Some(60), Some(5))));
        let verdict = same_boot_policy(&registry, &store).verdict();
        assert_eq!(verdict.effective, Some(safe_values()));
        assert!(verdict.reboot_pending);
        assert_no_writes(&registry, &store, "119 s is a clock correction");

        let far = state_text(BOOT_WALL_MS - 121_000, values(Some(3), Some(60), Some(60)));
        let store = MemStore::from_json(&far);
        let registry = RecordingRegistry::new(Ok(safe_values()));
        let verdict = same_boot_policy(&registry, &store).verdict();
        assert_eq!(verdict.state, TdrState::Safe);
        assert!(!verdict.reboot_pending, "121 s away is another boot");
        assert_eq!(store.writes(), 1);
    }

    // ---- unusable records and reads ------------------------------------------

    #[test]
    fn unusable_state_records_are_unknown_never_safe() {
        let cases = [
            (MemStore::missing(), "missing"),
            (MemStore::unreadable(), "could not be read"),
            (MemStore::from_json("{ this is not the state file"), "corrupt"),
            // A truncated record is corrupt even though it parses as JSON.
            (MemStore::from_json(r#"{"bootTimeMs":1765000000000}"#), "corrupt"),
        ];
        for (store, needle) in cases {
            let registry = RecordingRegistry::new(Ok(safe_values()));
            let verdict = same_boot_policy(&registry, &store).verdict();
            assert_eq!(verdict.state, TdrState::Unknown, "{needle}");
            assert_eq!(verdict.code, Some(CODE_UNKNOWN), "{needle}");
            assert_eq!(verdict.effective, None, "{needle}: an unknown verdict claims no policy");
            assert_eq!(verdict.observed, Some(safe_values()), "{needle}: the live read is still reported");
            assert!(verdict.detail.contains(needle), "{needle}: {}", verdict.detail);
            assert_no_writes(&registry, &store, needle);
        }
    }

    #[test]
    fn a_record_missing_a_policy_field_fails_closed() {
        // Only the identity fields. Every policy value would otherwise default
        // to "absent", which is the Windows default and therefore safe.
        let incomplete = r#"{"bootTimeMs":1765000000000,"observedAtMs":1765000000500}"#;
        let live = values(Some(3), Some(60), Some(60));
        let store = MemStore::from_json(incomplete);
        let registry = RecordingRegistry::new(Ok(live));

        let verdict = same_boot_policy(&registry, &store).verdict();

        assert_eq!(verdict.state, TdrState::Unknown, "an incomplete record is not all-absent");
        assert_eq!(verdict.code, Some(CODE_UNKNOWN));
        assert_eq!(verdict.effective, None, "a partial record never becomes the safe default");
        assert_eq!(verdict.observed, Some(live), "the live read is still reported");
        assert_no_writes(&registry, &store, "a record without policy fields");

        // Dropping any single field is enough to make the record unusable.
        for field in ["level", "delaySec", "ddiDelaySec"] {
            let mut record = json!({
                "bootTimeMs": BOOT_WALL_MS,
                "level": 3,
                "delaySec": 2,
                "ddiDelaySec": 5,
                "observedAtMs": BOOT_WALL_MS + 500,
            });
            record.as_object_mut().unwrap().remove(field);
            let store = MemStore::from_json(&record.to_string());
            let registry = RecordingRegistry::new(Ok(safe_values()));
            let verdict = same_boot_policy(&registry, &store).verdict();
            assert_eq!(verdict.state, TdrState::Unknown, "missing {field}");
            assert_eq!(verdict.code, Some(CODE_UNKNOWN), "missing {field}");
            assert_eq!(verdict.effective, None, "missing {field}");
            assert_no_writes(&registry, &store, field);
        }
    }

    #[test]
    fn an_explicitly_null_record_keeps_the_windows_defaults() {
        // Present-and-null is the written form of "this value is absent".
        let record = json!({
            "bootTimeMs": BOOT_WALL_MS,
            "level": null,
            "delaySec": null,
            "ddiDelaySec": null,
            "observedAtMs": BOOT_WALL_MS + 500,
        });
        let store = MemStore::from_json(&record.to_string());
        let registry = RecordingRegistry::new(Ok(values(None, None, None)));

        let verdict = same_boot_policy(&registry, &store).verdict();

        assert_eq!(verdict.state, TdrState::Safe);
        assert_eq!(verdict.code, None);
        assert_eq!(verdict.effective, Some(values(None, None, None)));
        assert_no_writes(&registry, &store, "an explicit all-null record");
    }

    #[test]
    fn launch_repairs_a_record_missing_policy_fields() {
        // The launch is this boot's authoritative observation, so an unusable
        // derived record is replaced instead of blocking tuning for the boot.
        let incomplete = r#"{"bootTimeMs":1765000000000,"observedAtMs":1765000000500}"#;
        let store = MemStore::from_json(incomplete);
        let registry = RecordingRegistry::new(Ok(values(Some(3), Some(60), Some(60))));

        let verdict = same_boot_policy(&registry, &store).launch_snapshot();

        assert_eq!(verdict.state, TdrState::Unsafe);
        assert_eq!(verdict.code, Some(CODE_UNSAFE));
        assert_eq!(verdict.effective, Some(values(Some(3), Some(60), Some(60))));
        assert_eq!(store.writes(), 1);
        let written: Value = serde_json::from_str(&store.content().unwrap()).unwrap();
        assert_eq!(written["delaySec"], json!(60));
    }

    #[test]
    fn an_unreadable_registry_is_unknown_without_a_live_read() {
        let store = MemStore::from_json(&state_text(BOOT_WALL_MS, safe_values()));
        let registry = RecordingRegistry::new(Err("Access is denied".to_string()));

        let verdict = same_boot_policy(&registry, &store).verdict();

        assert_eq!(verdict.state, TdrState::Unknown);
        assert_eq!(verdict.code, Some(CODE_UNKNOWN));
        assert_eq!(verdict.observed, None, "no values were read");
        assert!(verdict.detail.contains("Access is denied"), "{}", verdict.detail);
        assert_no_writes(&registry, &store, "a failed registry read");
    }

    #[test]
    fn launch_records_the_boot_policy_when_no_record_exists() {
        let store = MemStore::missing();
        let registry = RecordingRegistry::new(Ok(values(Some(3), Some(60), Some(60))));

        let verdict = same_boot_policy(&registry, &store).launch_snapshot();

        assert_eq!(verdict.state, TdrState::Unsafe);
        assert_eq!(verdict.code, Some(CODE_UNSAFE));
        assert!(!verdict.reboot_pending);
        assert_eq!(store.writes(), 1);
        let written: Value = serde_json::from_str(&store.content().unwrap()).unwrap();
        assert_eq!(written["bootTimeMs"], json!(BOOT_WALL_MS));
        assert_eq!(written["delaySec"], json!(60));
    }

    #[test]
    fn launch_replaces_an_unusable_record_and_verdict_fails_closed() {
        let corrupt = MemStore::from_json("{ this is not the state file");
        let registry = RecordingRegistry::new(Ok(safe_values()));
        let verdict = same_boot_policy(&registry, &corrupt).verdict();
        assert_eq!(verdict.state, TdrState::Unknown);
        assert_eq!(corrupt.writes(), 0, "a per-run assessment never repairs the record");

        let repaired = MemStore::from_json("{ this is not the state file");
        let registry = RecordingRegistry::new(Ok(safe_values()));
        let verdict = same_boot_policy(&registry, &repaired).launch_snapshot();
        assert_eq!(verdict.state, TdrState::Safe);
        assert_eq!(repaired.writes(), 1);
    }

    // ---- verdict semantics ----------------------------------------------------

    #[test]
    fn the_state_uses_the_boot_values_not_the_live_registry() {
        let store = MemStore::from_json(&state_text(BOOT_WALL_MS, safe_values()));
        let live = values(Some(0), Some(60), Some(60));
        let registry = RecordingRegistry::new(Ok(live));

        let verdict = same_boot_policy(&registry, &store).verdict();

        assert_eq!(verdict.state, TdrState::Safe, "Windows still runs the boot-time policy");
        assert_eq!(verdict.code, Some(CODE_REBOOT_PENDING));
        assert!(verdict.reboot_pending, "the unsafe edit is reported instead of applied");
        assert_eq!(verdict.effective, Some(safe_values()));
        assert_eq!(verdict.observed, Some(live));
        assert_eq!(verdict.reasons, Vec::<String>::new());
        assert!(verdict.detail.contains("after a reboot"), "{}", verdict.detail);
        assert_no_writes(&registry, &store, "same boot");
    }

    #[test]
    fn code_precedence_is_unsafe_then_reboot_pending_then_unknown() {
        // Effective unsafe beats a pending change, even when live is safe.
        let store = MemStore::from_json(&state_text(BOOT_WALL_MS, values(Some(0), Some(60), Some(60))));
        let registry = RecordingRegistry::new(Ok(safe_values()));
        let verdict = same_boot_policy(&registry, &store).verdict();
        assert_eq!(verdict.state, TdrState::Unsafe);
        assert_eq!(verdict.code, Some(CODE_UNSAFE));
        assert!(verdict.reboot_pending);

        // Effective safe, live differs: pending, not unsafe.
        let store = MemStore::from_json(&state_text(BOOT_WALL_MS, safe_values()));
        let registry = RecordingRegistry::new(Ok(values(Some(3), Some(60), Some(60))));
        let verdict = same_boot_policy(&registry, &store).verdict();
        assert_eq!(verdict.code, Some(CODE_REBOOT_PENDING));
        assert!(verdict.reasons.is_empty(), "reasons explain the effective policy, which is safe");
        assert!(verdict.detail.contains("after a reboot"), "{}", verdict.detail);

        // Effective safe, live equal: no code at all.
        let store = MemStore::from_json(&state_text(BOOT_WALL_MS, safe_values()));
        let registry = RecordingRegistry::new(Ok(safe_values()));
        let verdict = same_boot_policy(&registry, &store).verdict();
        assert_eq!(verdict.code, None);

        // No usable record: unknown wins over the safe live read.
        let store = MemStore::missing();
        let registry = RecordingRegistry::new(Ok(safe_values()));
        let verdict = same_boot_policy(&registry, &store).verdict();
        assert_eq!(verdict.code, Some(CODE_UNKNOWN));
        assert_eq!(verdict.state, TdrState::Unknown);
    }

    #[test]
    fn absent_and_explicit_documented_defaults_are_one_policy() {
        // Boot recorded the Windows defaults explicitly; the live read trimmed
        // them back to absent. Windows applies the same policy either way.
        let store = MemStore::from_json(&state_text(BOOT_WALL_MS, safe_values()));
        let registry = RecordingRegistry::new(Ok(values(None, None, None)));
        let verdict = same_boot_policy(&registry, &store).verdict();
        assert_eq!(verdict.state, TdrState::Safe);
        assert!(!verdict.reboot_pending, "absent is the documented default, not an edit");
        assert_eq!(verdict.code, None);
        assert_no_writes(&registry, &store, "defaults in a different spelling");

        // The reverse spelling: the record is absent, the live read is explicit.
        let store = MemStore::from_json(&state_text(BOOT_WALL_MS, values(None, None, None)));
        let registry = RecordingRegistry::new(Ok(safe_values()));
        let verdict = same_boot_policy(&registry, &store).verdict();
        assert!(!verdict.reboot_pending);
        assert_eq!(verdict.code, None);

        // A genuine edit is still seen: absence means 2 s, not 6 s.
        let store = MemStore::from_json(&state_text(BOOT_WALL_MS, values(None, None, None)));
        let registry = RecordingRegistry::new(Ok(values(Some(3), Some(6), Some(5))));
        let verdict = same_boot_policy(&registry, &store).verdict();
        assert!(verdict.reboot_pending, "2 s -> 6 s is a real pending change");
        assert_eq!(verdict.code, Some(CODE_REBOOT_PENDING));
        // The rule matrix is unchanged: the effective policy is still safe.
        assert_eq!(verdict.state, TdrState::Safe);
    }

    #[test]
    fn safe_envelope_boundaries() {
        let cases = [
            (values(None, None, None), true, "all absent is the Windows default"),
            (values(Some(3), Some(0), Some(0)), true, "0 s is a shorter timeout"),
            (values(Some(3), Some(5), Some(5)), true, "5 s is the envelope edge"),
            (values(Some(3), Some(6), Some(5)), false, "6 s exceeds it"),
            (values(Some(3), Some(2), Some(6)), false, "a long DDI timeout exceeds it"),
            (values(Some(0), Some(2), Some(5)), false, "level 0 disables TDR"),
            (values(Some(u32::MAX), Some(2), Some(5)), false, "0xFFFFFFFF is not level 3"),
            (values(Some(u32::MAX), None, None), false, "0xFFFFFFFF alone is unsafe"),
            (values(Some(4), None, None), false, "only level 3 enables TDR"),
            (values(None, Some(u32::MAX), None), false, "an unlimited delay is unsafe"),
        ];
        for (values, safe, why) in cases {
            assert_eq!(values.is_safe(), safe, "{values:?}: {why}");
        }

        let store = MemStore::from_json(&state_text(BOOT_WALL_MS, values(Some(u32::MAX), None, None)));
        let registry = RecordingRegistry::new(Ok(values(Some(u32::MAX), None, None)));
        let verdict = same_boot_policy(&registry, &store).verdict();
        assert_eq!(verdict.state, TdrState::Unsafe);
        assert_eq!(verdict.code, Some(CODE_UNSAFE));
        assert_eq!(verdict.reasons, vec!["TdrLevel=4294967295 (expected 3)"]);
    }

    // ---- write accounting and caching ----------------------------------------

    #[test]
    fn a_stable_boot_never_writes_the_state_file_or_the_registry() {
        let store = MemStore::from_json(&state_text(BOOT_WALL_MS, values(Some(3), Some(5), Some(5))));
        let registry = RecordingRegistry::new(Ok(values(Some(3), Some(5), Some(5))));
        let assessed = same_boot_policy(&registry, &store);

        for _ in 0..5 {
            assert_eq!(assessed.verdict().state, TdrState::Safe);
            assert_eq!(assessed.cached().state, TdrState::Safe);
        }

        assert_no_writes(&registry, &store, "a stable boot");
        // Five direct assessments plus the cache's first computation.
        assert_eq!(registry.reads(), 6);
    }

    #[test]
    fn the_run_start_cache_reads_once_until_refreshed() {
        let store = MemStore::from_json(&state_text(BOOT_WALL_MS, safe_values()));
        let registry = RecordingRegistry::new(Ok(safe_values()));
        let assessed = same_boot_policy(&registry, &store);

        assert_eq!(assessed.cached().state, TdrState::Safe);
        assert_eq!(registry.reads(), 1);
        assert_eq!(assessed.cached().state, TdrState::Safe);
        assert_eq!(registry.reads(), 1, "the cached verdict is reused");

        assessed.invalidate();
        assert_eq!(assessed.cached().state, TdrState::Safe);
        assert_eq!(registry.reads(), 2);
        assessed.refresh();
        assert_eq!(registry.reads(), 3);
    }

    #[test]
    fn invalidating_the_run_start_cache_sees_an_in_session_registry_edit() {
        // This boot loaded the safe policy; the record pins that.
        let store = MemStore::from_json(&state_text(BOOT_WALL_MS, safe_values()));
        let registry = EditableRegistry::new(safe_values());
        let assessed = policy_with(Box::new(registry.clone()), &store);

        let first = TdrSource::cached(&assessed);
        assert_eq!(first.observed, Some(safe_values()));
        assert!(!first.reboot_pending);
        assert_eq!(registry.reads(), 1);

        // The consented `tdr-delay` tweak is written in this same process and
        // boot. The run-start cache still answers with the earlier observation.
        registry.set(values(Some(3), Some(60), Some(60)));
        assert_eq!(TdrSource::cached(&assessed).observed, Some(safe_values()));
        assert_eq!(registry.reads(), 1, "a cached verdict is not re-read");

        // The next run start invalidates first, so its verdict reflects the edit.
        TdrSource::invalidate(&assessed);
        let second = TdrSource::cached(&assessed);
        assert_eq!(second.observed, Some(values(Some(3), Some(60), Some(60))));
        assert!(second.reboot_pending, "the in-session edit is a pending boot change");
        assert_eq!(second.state, TdrState::Safe, "this boot still runs the safe policy");
        assert_eq!(second.code, Some(CODE_REBOOT_PENDING));
        assert_eq!(second.effective, Some(safe_values()), "effective stays boot-scoped");
        assert_eq!(registry.reads(), 2);
        assert_eq!(store.writes(), 0, "a same-boot assessment never rewrites the record");
    }

    // ---- file store -----------------------------------------------------------

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("arc-tdr-policy-{:032x}", rand::random::<u128>()));
            fs::create_dir(&path).unwrap();
            Self(path)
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
    fn the_state_file_round_trips_atomically_and_keeps_the_boot_values() {
        let temp = Temp::new();
        let path = state_file_path(&temp.0);
        let registry = RecordingRegistry::new(Ok(values(Some(3), Some(5), None)));
        let assessed = TdrPolicy::new(
            Box::new(registry.clone()),
            Box::new(FixedClock { wall_ms: SAME_BOOT_WALL_MS, uptime_ms: SAME_BOOT_UPTIME_MS }),
            Box::new(FileTdrStateStore::new(&path)),
        );

        let verdict = assessed.launch_snapshot();
        assert_eq!(verdict.state, TdrState::Safe);
        assert_eq!(verdict.code, None);

        let written: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            written,
            json!({
                "bootTimeMs": BOOT_WALL_MS,
                "level": 3,
                "delaySec": 5,
                "ddiDelaySec": null,
                "observedAtMs": SAME_BOOT_WALL_MS,
            })
        );
        let leftovers: Vec<String> = fs::read_dir(&temp.0)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "the atomic write left {leftovers:?}");

        // A later launch in this boot keeps the recorded values and reports only
        // the difference; it writes neither the registry nor the record.
        let changed = RecordingRegistry::new(Ok(values(Some(3), Some(60), Some(60))));
        let relaunched = TdrPolicy::new(
            Box::new(changed.clone()),
            Box::new(FixedClock { wall_ms: SAME_BOOT_WALL_MS, uptime_ms: SAME_BOOT_UPTIME_MS }),
            Box::new(FileTdrStateStore::new(&path)),
        );
        let verdict = relaunched.launch_snapshot();
        assert!(verdict.reboot_pending);
        assert_eq!(verdict.code, Some(CODE_REBOOT_PENDING));
        let reread: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(reread["delaySec"], json!(5), "the boot record keeps the value Windows loaded");
        assert_eq!(changed.writes(), 0);
    }
}