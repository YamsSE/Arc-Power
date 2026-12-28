//! Native Windows common-item pickers for recording folders, game
//! executables, and JSON profile transfer. The picker runs on the thread that owns the owner HWND (the
//! Tauri main thread); Windows common dialogs are thread-affine, and a
//! cross-thread owner can hang or crash the host. A dedicated STA worker is
//! only the fallback when the main thread cannot initialize COM.
pub(crate) const DEFAULT_PROFILE_EXPORT_FILENAME: &str = "Arc-Power-Profile.json";

/// A path issued by a native common dialog. Its field is private so native
/// file helpers cannot be handed an arbitrary renderer-supplied export path.
#[allow(dead_code)] // Issued by the native pickers; consumed by profile transfer channels.
#[derive(Clone, Debug)]
pub(crate) struct NativeDialogPath {
    path: std::path::PathBuf,
}

#[allow(dead_code)] // Dialog capability helpers shared with the profile transfer pickers.
impl NativeDialogPath {
    fn from_picker(path: String) -> Self {
        Self { path: std::path::PathBuf::from(path) }
    }

    pub(crate) fn as_path(&self) -> &std::path::Path {
        &self.path
    }

    #[cfg(test)]
    pub(crate) fn from_test_path(path: std::path::PathBuf) -> Self {
        Self { path }
    }
}

fn json_dialog_default(default_path: Option<&str>, save: bool) -> String {
    match default_path.filter(|path| !path.trim().is_empty()) {
        Some(path) => path.to_owned(),
        None if save => DEFAULT_PROFILE_EXPORT_FILENAME.to_owned(),
        None => String::new(),
    }
}
#[cfg(windows)]
mod imp {
    use super::{json_dialog_default, NativeDialogPath};
    use std::ffi::c_void;
    use std::io::Write;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::Mutex;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree,
        CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
    use windows::Win32::UI::Controls::Dialogs::{CommDlgExtendedError, GetOpenFileNameW,
        GetSaveFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
        OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW};
    use windows::Win32::UI::Shell::{BROWSEINFOW, BIF_RETURNONLYFSDIRS,
        SHBrowseForFolderW, SHGetPathFromIDListW};
    use windows::Win32::UI::WindowsAndMessaging::IsWindow;

    const COM_UNAVAILABLE: &str = "dialog-main-thread-com-unavailable";

    /// Diagnostic trail for the recording/game picker. A hard crash in the
    /// shell namespace otherwise leaves no evidence; the last line names the
    /// step that was running.
    fn log(message: &str) {
        let Some(appdata) = std::env::var_os("APPDATA") else { return; };
        let directory = std::path::PathBuf::from(appdata).join("ArcPower");
        let _ = std::fs::create_dir_all(&directory);
        let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true)
            .open(directory.join("dialog.log")) else { return; };
        let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs()).unwrap_or(0);
        let _ = writeln!(file, "{seconds} {message}");
    }

    /// The main window HWND used as the dialog owner. It is valid only while
    /// the main window lives; `IsWindow` guards every use.
    static OWNER: AtomicIsize = AtomicIsize::new(0);
    type Task = Box<dyn FnOnce() + Send + 'static>;
    type Dispatcher = Box<dyn Fn(Task) -> bool + Send + Sync>;
    /// Post a task to the thread that owns the owner HWND. `main.rs` installs
    /// the Tauri `run_on_main_thread` closure; keeping the callback generic
    /// stops the backend library from linking the full webview runtime.
    static DISPATCH: Mutex<Option<Dispatcher>> = Mutex::new(None);

    #[allow(dead_code)] // JSON variants serve the profile transfer open/save pickers.
    #[derive(Clone, Copy)]
    enum PickerKind {
        Folder,
        Executable,
        JsonOpen,
        JsonSave,
    }

    pub fn set_owner(hwnd: isize) { OWNER.store(hwnd, Ordering::SeqCst); }

    /// Register the host dispatcher so the picker can run on the owner thread.
    pub fn set_dispatcher(dispatcher: impl Fn(Task) -> bool + Send + Sync + 'static) {
        if let Ok(mut slot) = DISPATCH.lock() { *slot = Some(Box::new(dispatcher)); }
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// The modern IFileOpenDialog folder mode crashes inside `Show` on systems
    /// with a third-party shell namespace/provider. The classic shell browser
    /// uses a separate code path and is the stable folder picker.
    fn browse_folder(owner: Option<HWND>, dialog_title: &str) -> Result<Option<String>, String> {
        unsafe {
            let mut display = [0u16; 260];
            let title = wide(dialog_title);
            let info = BROWSEINFOW {
                hwndOwner: owner.unwrap_or_default(),
                pidlRoot: std::ptr::null_mut(),
                pszDisplayName: PWSTR(display.as_mut_ptr()),
                lpszTitle: PCWSTR::from_raw(title.as_ptr()),
                ulFlags: BIF_RETURNONLYFSDIRS,
                lpfn: None,
                lParam: LPARAM(0),
                iImage: 0,
            };
            log(&format!("browse start owner={}", owner.is_some()));
            let pidl = SHBrowseForFolderW(&info);
            if pidl.is_null() { log("browse canceled"); return Ok(None); }
            let mut path = [0u16; 260];
            let got_path = SHGetPathFromIDListW(pidl, &mut path).as_bool();
            CoTaskMemFree(Some(pidl as *const c_void));
            if !got_path {
                log("browse no filesystem path");
                return Err("dialog: the selected folder has no filesystem path".into());
            }
            let length = path.iter().position(|unit| *unit == 0).unwrap_or(path.len());
            let selected = String::from_utf16_lossy(&path[..length]);
            log("browse selected");
            Ok(if selected.is_empty() { None } else { Some(selected) })
        }
    }

    fn browse_here(owner: Option<HWND>, dialog_title: &str) -> Result<Option<String>, String> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| browse_folder(owner, dialog_title)))
            .unwrap_or_else(|_| { log("browse panic"); Err("dialog: picker panicked".to_owned()) })
    }

    /// The modern IFileOpenDialog file mode is the same shell path that crashes
    /// the folder picker, which is why manual game add failed. The classic
    /// comdlg32 file browser is a separate, stable code path (the file-dialog
    /// equivalent of the SHBrowseForFolderW fix).
    fn browse_file(owner: Option<HWND>, default_path: Option<&str>) -> Result<Option<String>, String> {
        unsafe {
            let mut buffer = [0u16; 32768];
            if let Some(path) = default_path.filter(|path| !path.trim().is_empty()) {
                let path = wide(path);
                let length = path.len().saturating_sub(1).min(buffer.len() - 1);
                buffer[..length].copy_from_slice(&path[..length]);
            }
            let mut filter: Vec<u16> = "Executable files (*.exe)"
                .encode_utf16().chain(std::iter::once(0))
                .chain("*.exe".encode_utf16()).chain(std::iter::once(0))
                .chain("All files (*.*)".encode_utf16()).chain(std::iter::once(0))
                .chain("*.*".encode_utf16()).chain(std::iter::once(0))
                .chain(std::iter::once(0))
                .collect();
            let title = wide("Select a game executable");
            let mut directory = match default_path.filter(|path| !path.trim().is_empty()) {
                Some(path) => wide(path),
                None => Vec::new(),
            };
            let mut settings = OPENFILENAMEW {
                lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
                hwndOwner: owner.unwrap_or_default(),
                lpstrFilter: PCWSTR(filter.as_mut_ptr()),
                nFilterIndex: 1,
                lpstrFile: PWSTR(buffer.as_mut_ptr()),
                nMaxFile: buffer.len() as u32,
                lpstrInitialDir: if directory.is_empty() { PCWSTR::null() } else { PCWSTR(directory.as_mut_ptr()) },
                lpstrTitle: PCWSTR::from_raw(title.as_ptr()),
                Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_HIDEREADONLY,
                ..Default::default()
            };
            log(&format!("file browse start owner={}", owner.is_some()));
            if !GetOpenFileNameW(&mut settings).as_bool() {
                let code = CommDlgExtendedError();
                if code.0 == 0 { log("file browse canceled"); return Ok(None); }
                log(&format!("file browse failed 0x{:04x}", code.0));
                return Err(format!("dialog: the game executable picker failed (0x{:04x})", code.0));
            }
            let length = buffer.iter().position(|unit| *unit == 0).unwrap_or(0);
            let selected = String::from_utf16_lossy(&buffer[..length]);
            log("file browse selected");
            Ok(if selected.is_empty() { None } else { Some(selected) })
        }
    }

    fn browse_file_here(owner: Option<HWND>, default_path: Option<&str>) -> Result<Option<String>, String> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| browse_file(owner, default_path)))
            .unwrap_or_else(|_| { log("file browse panic"); Err("dialog: picker panicked".to_owned()) })
    }

    /// JSON pickers use the same classic comdlg32 path as the executable
    /// picker, but have their own filter, extension, and save-flag contract.
    fn browse_json(
        owner: Option<HWND>,
        default_path: Option<&str>,
        save: bool,
    ) -> Result<Option<String>, String> {
        let default_path = json_dialog_default(default_path, save);
        unsafe {
            let mut buffer = [0u16; 32768];
            if !default_path.is_empty() {
                let path = wide(&default_path);
                let length = path.len().saturating_sub(1).min(buffer.len() - 1);
                buffer[..length].copy_from_slice(&path[..length]);
            }
            let mut filter: Vec<u16> = "JSON files (*.json)"
                .encode_utf16().chain(std::iter::once(0))
                .chain("*.json".encode_utf16()).chain(std::iter::once(0))
                .chain("All files (*.*)".encode_utf16()).chain(std::iter::once(0))
                .chain("*.*".encode_utf16()).chain(std::iter::once(0))
                .chain(std::iter::once(0))
                .collect();
            let title = wide(if save {
                "Export Arc Power profiles"
            } else {
                "Select an Arc Power profile export"
            });
            let default_extension = wide("json");
            let mut directory = std::path::Path::new(&default_path)
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .map(|path| wide(&path.to_string_lossy()))
                .unwrap_or_default();
            let flags = if save {
                OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST
                    | OFN_NOCHANGEDIR | OFN_HIDEREADONLY
            } else {
                OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST
                    | OFN_NOCHANGEDIR | OFN_HIDEREADONLY
            };
            let mut settings = OPENFILENAMEW {
                lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
                hwndOwner: owner.unwrap_or_default(),
                lpstrFilter: PCWSTR(filter.as_mut_ptr()),
                nFilterIndex: 1,
                lpstrFile: PWSTR(buffer.as_mut_ptr()),
                nMaxFile: buffer.len() as u32,
                lpstrInitialDir: if directory.is_empty() {
                    PCWSTR::null()
                } else {
                    PCWSTR(directory.as_mut_ptr())
                },
                lpstrTitle: PCWSTR::from_raw(title.as_ptr()),
                lpstrDefExt: PCWSTR::from_raw(default_extension.as_ptr()),
                Flags: flags,
                ..Default::default()
            };
            let operation = if save { "save" } else { "open" };
            log(&format!("json {operation} browse start owner={}", owner.is_some()));
            let succeeded = if save {
                GetSaveFileNameW(&mut settings).as_bool()
            } else {
                GetOpenFileNameW(&mut settings).as_bool()
            };
            if !succeeded {
                let code = CommDlgExtendedError();
                if code.0 == 0 {
                    log(&format!("json {operation} browse canceled"));
                    return Ok(None);
                }
                log(&format!("json {operation} browse failed 0x{:04x}", code.0));
                return Err(format!(
                    "dialog: the JSON {operation} picker failed (0x{:04x})",
                    code.0
                ));
            }
            let length = buffer.iter().position(|unit| *unit == 0).unwrap_or(0);
            let selected = String::from_utf16_lossy(&buffer[..length]);
            log(&format!("json {operation} browse selected"));
            Ok(if selected.is_empty() { None } else { Some(selected) })
        }
    }

    fn browse_json_here(
        owner: Option<HWND>,
        default_path: Option<&str>,
        save: bool,
    ) -> Result<Option<String>, String> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            browse_json(owner, default_path, save)
        }))
        .unwrap_or_else(|_| {
            log("json browse panic");
            Err("dialog: JSON picker panicked".to_owned())
        })
    }
    fn owner_handle() -> Option<HWND> {
        let owner = OWNER.load(Ordering::SeqCst);
        if owner == 0 { return None; }
        let hwnd = HWND(owner as *mut c_void);
        unsafe { IsWindow(Some(hwnd)).as_bool().then_some(hwnd) }
    }

    fn pick_worker(kind: PickerKind, default_path: Option<String>, dialog_title: String) -> Result<Option<String>, String> {
        log("worker-fallback");
        std::thread::spawn(move || {
            let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            if initialized.is_err() {
                return Err(format!("dialog: COM initialization failed: {}", initialized.message()));
            }
            // The owner HWND belongs to the main thread; never pass it from
            // this worker. The dialog is still top-level and modal to itself.
            let selected = match kind {
                PickerKind::Folder => browse_here(None, &dialog_title),
                PickerKind::Executable => browse_file_here(None, default_path.as_deref()),
                PickerKind::JsonOpen => browse_json_here(None, default_path.as_deref(), false),
                PickerKind::JsonSave => browse_json_here(None, default_path.as_deref(), true),
            };
            unsafe { CoUninitialize(); }
            selected
        }).join().map_err(|_| "dialog: picker thread panicked".to_owned())?
    }

    fn pick(kind: PickerKind, default_path: Option<String>, dialog_title: &str) -> Result<Option<String>, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let task_path = default_path.clone();
        let task_title = dialog_title.to_owned();
        let task: Task = Box::new(move || {
            let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            if initialized.is_err() {
                log(&format!("main-thread COM unavailable: {}", initialized.message()));
                let _ = tx.send(Err(COM_UNAVAILABLE.to_owned()));
                return;
            }
            let selected = match kind {
                PickerKind::Folder => browse_here(owner_handle(), &task_title),
                PickerKind::Executable => browse_file_here(owner_handle(), task_path.as_deref()),
                PickerKind::JsonOpen => browse_json_here(owner_handle(), task_path.as_deref(), false),
                PickerKind::JsonSave => browse_json_here(owner_handle(), task_path.as_deref(), true),
            };
            unsafe { CoUninitialize(); }
            let _ = tx.send(selected);
        });
        let dispatched = DISPATCH.lock().ok()
            .and_then(|slot| slot.as_ref().map(|dispatcher| dispatcher(task)))
            .unwrap_or(false);
        if dispatched {
            match rx.recv() {
                Ok(Ok(selected)) => return Ok(selected),
                Ok(Err(error)) if error == COM_UNAVAILABLE => {}
                Ok(Err(error)) => return Err(error),
                Err(_) => return Err("dialog: picker did not return".to_owned()),
            }
        }
        pick_worker(kind, default_path, dialog_title.to_owned())
    }

    pub fn pick_folder(default_path: Option<&str>) -> Result<Option<String>, String> {
        pick(PickerKind::Folder, default_path.map(str::to_owned), "Select a recording folder")
    }
    pub fn pick_folder_titled(default_path: Option<&str>, dialog_title: &str) -> Result<Option<String>, String> {
        pick(PickerKind::Folder, default_path.map(str::to_owned), dialog_title)
    }
    pub fn pick_executable(default_path: Option<&str>) -> Result<Option<String>, String> {
        pick(PickerKind::Executable, default_path.map(str::to_owned), "Select a game executable")
    }
    #[allow(dead_code)] // Called by profile_transfer_channels for profiles-import-file.
    pub(crate) fn pick_json_open(default_path: Option<&str>) -> Result<Option<NativeDialogPath>, String> {
        pick(
            PickerKind::JsonOpen,
            default_path.map(str::to_owned),
            "Select an Arc Power profile export",
        )
        .map(|selected| selected.map(NativeDialogPath::from_picker))
    }
    #[allow(dead_code)] // Called by profile_transfer_channels for profiles-export-file.
    pub(crate) fn pick_json_save(default_path: Option<&str>) -> Result<Option<NativeDialogPath>, String> {
        let default_path = json_dialog_default(default_path, true);
        pick(
            PickerKind::JsonSave,
            Some(default_path),
            "Export Arc Power profiles",
        )
        .map(|selected| selected.map(NativeDialogPath::from_picker))
    }
}

#[cfg(windows)]
pub use imp::{pick_executable, pick_folder, pick_folder_titled, set_dispatcher, set_owner};
#[cfg(windows)]
#[allow(unused_imports)] // Re-export consumed by profile_transfer_channels.
pub(crate) use imp::{pick_json_open, pick_json_save};

#[cfg(not(windows))]
pub fn set_owner(_hwnd: isize) {}
#[cfg(not(windows))]
pub fn set_dispatcher(_dispatcher: impl Fn(Box<dyn FnOnce() + Send + 'static>) -> bool + Send + Sync + 'static) {}

#[cfg(not(windows))]
pub fn pick_folder(_default_path: Option<&str>) -> Result<Option<String>, String> { Ok(None) }
#[cfg(not(windows))]
pub fn pick_folder_titled(_default_path: Option<&str>, _dialog_title: &str) -> Result<Option<String>, String> { Ok(None) }
#[cfg(not(windows))]
pub fn pick_executable(_default_path: Option<&str>) -> Result<Option<String>, String> { Ok(None) }
#[cfg(not(windows))]
pub(crate) fn pick_json_open(_default_path: Option<&str>) -> Result<Option<NativeDialogPath>, String> { Ok(None) }
#[cfg(not(windows))]
pub(crate) fn pick_json_save(_default_path: Option<&str>) -> Result<Option<NativeDialogPath>, String> { Ok(None) }

#[cfg(test)]
mod tests {
    use super::{json_dialog_default, DEFAULT_PROFILE_EXPORT_FILENAME};

    #[test]
    fn export_dialog_uses_the_profile_json_default_and_preserves_a_choice() {
        assert_eq!(DEFAULT_PROFILE_EXPORT_FILENAME, "Arc-Power-Profile.json");
        assert_eq!(json_dialog_default(None, true), DEFAULT_PROFILE_EXPORT_FILENAME);
        assert_eq!(json_dialog_default(Some("  "), true), DEFAULT_PROFILE_EXPORT_FILENAME);
        assert_eq!(json_dialog_default(Some("chosen.json"), true), "chosen.json");
    }
}
