//! Windows-only experimental fixture, never compiled into production.
//! This tests cooperative locking only, not trusted parent paths, cross-session
//! access, ACLs, UAC, or safety against a non-cooperating writer.

use std::{os::windows::{ffi::OsStrExt, io::{AsRawHandle, FromRawHandle, OwnedHandle}}, path::Path, time::{Duration, Instant}};
use windows_sys::Win32::{
    Foundation::{ERROR_LOCK_VIOLATION, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{CreateFileW, GetFileInformationByHandleEx, GetFileType, LockFileEx, UnlockFileEx,
        FileAttributeTagInfo, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_DISK,
        LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, OPEN_ALWAYS},
    System::IO::OVERLAPPED,
};

const LOCK_FILE: &str = ".session-store-fixture.lock";

#[derive(Debug)]
enum LockError { Busy, UnsafeFile, Io(std::io::Error) }

struct LockGuard(OwnedHandle);
impl Drop for LockGuard {
    fn drop(&mut self) {
        let mut offset: OVERLAPPED = unsafe { std::mem::zeroed() };
        unsafe { UnlockFileEx(self.0.as_raw_handle() as _, 0, 1, 0, &mut offset); }
    }
}

fn lock(root: &Path, timeout: Duration) -> Result<LockGuard, LockError> {
    // This fixture is deliberately limited to existing temporary roots. The
    // pathname checks do not make a hostile mutable parent safe.
    let temp = std::env::temp_dir();
    let valid_name = root.file_name().and_then(|s| s.to_str()).and_then(|s| s.strip_prefix("arc-session-lock-fixture-"))
        .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()));
    if !root.is_absolute() || root.parent() != Some(temp.as_path()) || !valid_name || !root.is_dir() {
        return Err(LockError::UnsafeFile);
    }
    super::super::store_file::reject_reparse_components(root).map_err(|_| LockError::UnsafeFile)?;
    let path = root.join(LOCK_FILE);
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // No delete sharing, so an open lock file cannot be replaced while held.
    let raw = unsafe { CreateFileW(wide.as_ptr(), GENERIC_READ | GENERIC_WRITE,
        FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_ALWAYS,
        FILE_FLAG_OPEN_REPARSE_POINT, std::ptr::null_mut()) };
    if raw == INVALID_HANDLE_VALUE { return Err(LockError::Io(std::io::Error::last_os_error())); }
    let handle = unsafe { OwnedHandle::from_raw_handle(raw as _) };
    let mut info: FILE_ATTRIBUTE_TAG_INFO = unsafe { std::mem::zeroed() };
    let valid = unsafe { GetFileType(raw) == FILE_TYPE_DISK && GetFileInformationByHandleEx(raw,
        FileAttributeTagInfo, &mut info as *mut _ as _, std::mem::size_of_val(&info) as u32) != 0 };
    if !valid { return Err(LockError::Io(std::io::Error::last_os_error())); }
    if info.FileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) != 0 {
        return Err(LockError::UnsafeFile);
    }
    let start = Instant::now();
    loop {
        let mut offset: OVERLAPPED = unsafe { std::mem::zeroed() };
        let acquired = unsafe { LockFileEx(raw, LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0, 1, 0, &mut offset) };
        if acquired != 0 { return Ok(LockGuard(handle)); }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_LOCK_VIOLATION as i32) { return Err(LockError::Io(error)); }
        let remaining = timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() { return Err(LockError::Busy); }
        std::thread::sleep(remaining.min(Duration::from_millis(5)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::{BufRead, BufReader, Read, Write}, process::{Child, Command, Stdio}, sync::mpsc, time::Duration};

    struct Temp(std::path::PathBuf);
    impl Temp {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("arc-session-lock-fixture-{:032x}", rand::random::<u128>()));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }
    impl Drop for Temp { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }
    struct ChildGuard(Child);
    impl Drop for ChildGuard { fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); } }

    #[test]
    fn child_holder() {
        let Some(root) = std::env::var_os("ARC_SESSION_LOCK_FIXTURE_ROOT") else { return };
        let root = std::path::PathBuf::from(root);
        assert!(root.starts_with(std::env::temp_dir()));
        let _guard = lock(&root, Duration::from_secs(2)).unwrap();
        println!("ARC_FIXTURE_LOCKED");
        std::io::stdout().flush().unwrap();
        let mut byte = [0u8; 1];
        let _ = std::io::stdin().read(&mut byte);
    }

    #[test]
    fn separate_process_times_out_then_recovers_after_termination() {
        let root = Temp::new();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["child_holder", "--nocapture"])
            .env("ARC_SESSION_LOCK_FIXTURE_ROOT", &root.0)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
            .spawn().unwrap();
        let mut child = ChildGuard(child);
        let stdout = child.0.stdout.take().unwrap();
        let (send, recv) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if line.unwrap_or_default().contains("ARC_FIXTURE_LOCKED") { let _ = send.send(()); return; }
            }
        });
        recv.recv_timeout(Duration::from_secs(10)).expect("child did not acquire fixture lock");
        assert!(matches!(lock(&root.0, Duration::from_millis(50)), Err(LockError::Busy)));
        assert!(fs::remove_file(root.0.join(LOCK_FILE)).is_err());
        let other = Temp::new();
        drop(lock(&other.0, Duration::from_secs(1)).unwrap());
        child.0.kill().unwrap();
        child.0.wait().unwrap();
        let _recovered = lock(&root.0, Duration::from_secs(2)).unwrap();
    }

    #[test]
    fn lock_file_is_persistent_and_reparse_target_is_rejected() {
        let root = Temp::new();
        drop(lock(&root.0, Duration::from_secs(1)).unwrap());
        let path = root.0.join(LOCK_FILE);
        assert!(path.is_file());
        fs::remove_file(&path).unwrap();
        let target = root.0.join("target");
        fs::write(&target, b"untouched").unwrap();
        if let Err(error) = std::os::windows::fs::symlink_file(&target, &path) {
            eprintln!("fixture lock-file reparse test SKIPPED: {error}");
        } else {
            assert!(lock(&root.0, Duration::from_secs(1)).is_err());
            assert_eq!(fs::read(target).unwrap(), b"untouched");
            eprintln!("fixture lock-file reparse test RAN");
        }
    }

    #[test]
    fn junction_lock_path_is_rejected_without_touching_target() {
        let root = Temp::new();
        let target = root.0.join("target-dir");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("witness"), b"untouched").unwrap();
        let path = root.0.join(LOCK_FILE);
        use std::os::windows::process::CommandExt;
        let created = Command::new("cmd.exe").arg("/C").raw_arg(format!("mklink /J \"{}\" \"{}\"", path.display(), target.display())).output();
        match created {
            Ok(result) if result.status.success() => {
                assert!(lock(&root.0, Duration::from_secs(1)).is_err());
                assert_eq!(fs::read(target.join("witness")).unwrap(), b"untouched");
                eprintln!("fixture lock junction test RAN");
            }
            result => eprintln!("fixture lock junction test SKIPPED: {result:?}"),
        }
    }
}
