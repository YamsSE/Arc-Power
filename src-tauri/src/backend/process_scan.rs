//! Read-only process snapshots for the per-game session collector.
//!
//! The collector needs every catalogued game process that is running, not just
//! the foreground window's process, so it can keep a session alive while the
//! player alt-tabs. The snapshot exposes only the identity the session tracker
//! already uses: pid, executable path and creation FILETIME. It never reads
//! memory or modifies a process.
//!
//! The same enumeration also records each process's parent pid, so the
//! foreground host-descendant gate can answer from the snapshot instead of
//! taking its own ToolHelp snapshot on every tick. A short thread-local cache
//! shares one enumeration between the foreground probe and the running-process
//! read of a collector tick without carrying stale data into the next tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessSnapshot {
    pub pid: u32,
    pub exe_path: String,
    /// Raw Win32 FILETIME creation stamp, the same value the foreground
    /// identity carries; empty when the process could not be queried.
    pub creation_filetime: String,
}

#[cfg(windows)]
mod windows_scan {
    use super::ProcessSnapshot;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    /// Long enough to share one enumeration across a collector tick
    /// (foreground gate followed by the running-process read), short enough
    /// that every 1 s tick observes a fresh process list.
    const SNAPSHOT_CACHE_TTL: Duration = Duration::from_millis(250);

    pub(super) struct ScanData {
        pub(super) processes: Vec<ProcessSnapshot>,
        pub(super) parents: HashMap<u32, u32>,
    }

    struct CachedScan {
        at: Instant,
        data: Arc<ScanData>,
    }

    thread_local! {
        static CACHE: RefCell<Option<CachedScan>> = RefCell::new(None);
    }

    fn scan() -> ScanData {
        use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
        };
        use windows_sys::Win32::System::Threading::{
            GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        let mut entries: Vec<(u32, u32)> = Vec::new();
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot != INVALID_HANDLE_VALUE {
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut ok = unsafe { Process32FirstW(snapshot, &mut entry) };
            while ok != 0 {
                entries.push((entry.th32ProcessID, entry.th32ParentProcessID));
                ok = unsafe { Process32NextW(snapshot, &mut entry) };
            }
            unsafe { CloseHandle(snapshot); }
        }

        let mut parents = HashMap::with_capacity(entries.len());
        for (pid, parent) in &entries { parents.insert(*pid, *parent); }
        let mut processes = Vec::with_capacity(entries.len());
        let mut buffer = vec![0u16; 32768];
        for (pid, _) in entries {
            if pid == 0 { continue; }
            let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if process.is_null() { continue; }
            let mut length = buffer.len() as u32;
            let queried = unsafe { QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut length) };
            if queried == 0 {
                unsafe { CloseHandle(process); }
                continue;
            }
            let mut creation = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            let mut exit = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            let mut kernel = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            let mut user = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            let times = unsafe { GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user) };
            unsafe { CloseHandle(process); }
            let creation_filetime = if times == 0 {
                String::new()
            } else {
                (((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64).to_string()
            };
            processes.push(ProcessSnapshot {
                pid,
                exe_path: String::from_utf16_lossy(&buffer[..length as usize]),
                creation_filetime,
            });
        }
        ScanData { processes, parents }
    }

    pub(super) fn scan_data() -> Arc<ScanData> {
        let now = Instant::now();
        let reusable = CACHE.with(|cache| {
            let cache = cache.borrow();
            cache.as_ref().is_some_and(|cached| now.saturating_duration_since(cached.at) < SNAPSHOT_CACHE_TTL)
        });
        if reusable {
            return CACHE.with(|cache| cache.borrow().as_ref().expect("checked above").data.clone());
        }
        let data = Arc::new(scan());
        CACHE.with(|cache| *cache.borrow_mut() = Some(CachedScan { at: now, data: data.clone() }));
        data
    }
}

#[cfg(windows)]
pub fn snapshot() -> Vec<ProcessSnapshot> { windows_scan::scan_data().processes.clone() }

#[cfg(not(windows))]
pub fn snapshot() -> Vec<ProcessSnapshot> { Vec::new() }

/// True when `pid` is the host/broker or descends from one of `ancestors`,
/// using the same cached process snapshot as [`snapshot`].
#[cfg(windows)]
pub(crate) fn is_host_descendant(pid: u32, ancestors: &[u32]) -> bool {
    if pid == 0 || ancestors.is_empty() { return false; }
    let data = windows_scan::scan_data();
    let mut current = pid;
    for _ in 0..64 {
        let Some(parent) = data.parents.get(&current).copied() else { return false; };
        if ancestors.contains(&parent) { return true; }
        if parent == 0 || parent == current { return false; }
        current = parent;
    }
    false
}

#[cfg(not(windows))]
pub(crate) fn is_host_descendant(_pid: u32, _ancestors: &[u32]) -> bool { false }

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn snapshot_includes_the_current_process_with_its_creation_time() {
        let processes = super::snapshot();
        let current = processes.iter().find(|process| process.pid == std::process::id())
            .expect("the current process must be enumerated");
        assert!(!current.exe_path.is_empty());
        assert!(current.creation_filetime.parse::<u64>().is_ok());
    }

    #[test]
    fn snapshot_and_parent_lookup_are_read_only_and_reject_invalid_inputs() {
        let processes = super::snapshot();
        assert!(processes.iter().any(|process| process.pid == std::process::id()));
        assert!(!super::is_host_descendant(0, &[std::process::id()]));
        assert!(!super::is_host_descendant(std::process::id(), &[]));
        // The current process is not a descendant of itself.
        assert!(!super::is_host_descendant(std::process::id(), &[std::process::id()]));
    }
}
