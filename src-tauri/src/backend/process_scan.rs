//! Read-only process snapshots for the per-game session collector.
//!
//! The collector needs every catalogued game process that is running, not just
//! the foreground window's process, so it can keep a session alive while the
//! player alt-tabs. The snapshot exposes only the identity the session tracker
//! already uses: pid, executable path and creation FILETIME. It never reads
//! memory or modifies a process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessSnapshot {
    pub pid: u32,
    pub exe_path: String,
    /// Raw Win32 FILETIME creation stamp, the same value the foreground
    /// identity carries; empty when the process could not be queried.
    pub creation_filetime: String,
}

#[cfg(windows)]
pub fn snapshot() -> Vec<ProcessSnapshot> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::ProcessStatus::EnumProcesses;
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let mut pids = vec![0u32; 4096];
    let mut needed = 0u32;
    let ok = unsafe { EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut needed) };
    if ok == 0 { return Vec::new(); }
    let count = (needed as usize / 4).min(pids.len());
    let mut processes = Vec::with_capacity(count);
    let mut buffer = vec![0u16; 32768];
    for pid in pids.into_iter().take(count) {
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
    processes
}

#[cfg(not(windows))]
pub fn snapshot() -> Vec<ProcessSnapshot> { Vec::new() }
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
}