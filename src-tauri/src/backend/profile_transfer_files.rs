//! Native file I/O for profile transfer. Import reads are bounded while
//! reading, and export destinations are capabilities issued by the native
//! dialog rather than paths supplied by the renderer.
use super::{dialogs::NativeDialogPath, store_file::atomic_replace};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::Path,
};

pub const MAX_PROFILE_TRANSFER_BYTES: u64 = 5 * 1024 * 1024;
const UTF8_BOM: &[u8] = &[0xef, 0xbb, 0xbf];
const TEMPORARY_ATTEMPTS: usize = 16;

fn error(context: &str, cause: impl std::fmt::Display) -> String {
    format!("{context}: {cause}")
}

/// Read one native-dialog-selected import as UTF-8, accepting and removing a
/// single optional BOM. The extra byte is read through `Take`, so an oversized
/// file is rejected during I/O rather than trusted from metadata alone.
pub(crate) fn read_import_text(path: &Path) -> Result<String, String> {
    if path.as_os_str().is_empty() {
        return Err("Profile import path must not be empty".into());
    }
    let metadata = fs::metadata(path)
        .map_err(|cause| error("Cannot inspect profile import file", cause))?;
    if !metadata.is_file() {
        return Err("Profile import path is not a regular file".into());
    }
    let file = File::open(path)
        .map_err(|cause| error("Cannot open profile import file", cause))?;
    read_import_text_from(file)
}

fn read_import_text_from(reader: impl Read) -> Result<String, String> {
    let mut bytes = Vec::new();
    let mut limited = reader.take(MAX_PROFILE_TRANSFER_BYTES + 1);
    limited
        .read_to_end(&mut bytes)
        .map_err(|cause| error("Cannot read profile import file", cause))?;
    if bytes.len() as u64 > MAX_PROFILE_TRANSFER_BYTES {
        return Err("Profile import exceeds the 5 MiB limit".into());
    }
    let content = bytes.strip_prefix(UTF8_BOM).unwrap_or(bytes.as_slice());
    String::from_utf8(content.to_vec())
        .map_err(|_| "Profile import is not valid UTF-8".to_owned())
}

/// Write exactly the supplied JSON bytes to a native-dialog-issued export
/// destination. The private field of `NativeDialogPath` prevents this helper
/// from becoming a renderer-callable arbitrary-path filesystem bridge.
pub(crate) fn write_export_json(
    destination: &NativeDialogPath,
    json_bytes: &[u8],
) -> Result<(), String> {
    write_export_json_inner(
        destination.as_path(),
        json_bytes,
        atomic_replace,
        |path| fs::read(path).map_err(|cause| cause.to_string()),
    )
}

/// The replacement and read-back seams keep failure behavior testable without
/// changing the production atomic_replace implementation or touching a real
/// user's profile. Production always supplies `store_file::atomic_replace`.
fn write_export_json_inner(
    destination: &Path,
    json_bytes: &[u8],
    replace: impl FnOnce(&Path, &Path) -> Result<(), String>,
    read_back: impl FnOnce(&Path) -> Result<Vec<u8>, String>,
) -> Result<(), String> {
    if destination.as_os_str().is_empty() {
        return Err("Profile export destination must not be empty".into());
    }
    if destination.as_os_str().to_string_lossy().contains('\0') {
        return Err("Profile export destination contains a NUL character".into());
    }
    if destination.file_name().is_none() {
        return Err("Profile export destination must name a regular file".into());
    }
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent_metadata = fs::metadata(parent)
        .map_err(|cause| error("Cannot inspect profile export directory", cause))?;
    if !parent_metadata.is_dir() {
        return Err("Profile export parent is not a directory".into());
    }
    match fs::metadata(destination) {
        Ok(metadata) if !metadata.is_file() => {
            return Err("Profile export destination is not a regular file".into());
        }
        Ok(_) => {}
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => {}
        Err(cause) => return Err(error("Cannot inspect profile export destination", cause)),
    }

    let mut created = None;
    for _ in 0..TEMPORARY_ATTEMPTS {
        let temporary = parent.join(format!(
            ".arc-power-{}-{:032x}.tmp",
            std::process::id(),
            rand::random::<u128>()
        ));
        match OpenOptions::new().write(true).create_new(true).open(&temporary) {
            Ok(file) => {
                created = Some((temporary, file));
                break;
            }
            Err(cause) if cause.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(cause) => {
                return Err(error(
                    "Cannot create exclusive profile export temporary file",
                    cause,
                ));
            }
        }
    }
    let (temporary, mut file) = created
        .ok_or_else(|| "Cannot allocate a unique profile export temporary file".to_owned())?;

    let result = (|| {
        file.write_all(json_bytes)
            .map_err(|cause| error("Cannot write profile export temporary file", cause))?;
        file.flush()
            .map_err(|cause| error("Cannot flush profile export temporary file", cause))?;
        file.sync_all()
            .map_err(|cause| error("Cannot sync profile export temporary file", cause))?;
        drop(file);
        replace(&temporary, destination)
            .map_err(|cause| error("Profile export atomic replacement failed", cause))?;
        let actual = read_back(destination)
            .map_err(|cause| error("Cannot read back profile export", cause))?;
        if actual.as_slice() != json_bytes {
            return Err("Profile export read-back verification failed: bytes differ".into());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::{
        read_import_text, read_import_text_from, write_export_json, write_export_json_inner,
        MAX_PROFILE_TRANSFER_BYTES,
    };
    use super::super::dialogs::NativeDialogPath;
    use std::{
        fs,
        io::Cursor,
        path::{Path, PathBuf},
    };

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "arc-profile-transfer-files-test-{:032x}",
                rand::random::<u128>()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn destination(path: &Path) -> NativeDialogPath {
        NativeDialogPath::from_test_path(path.to_path_buf())
    }

    fn assert_no_temporary_files(temp: &Temp) {
        let leftovers: Vec<_> = fs::read_dir(&temp.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| {
                let name = name.to_string_lossy();
                name.starts_with('.') && name.ends_with(".tmp")
            })
            .collect();
        assert!(leftovers.is_empty(), "temporary files left behind: {leftovers:?}");
    }

    #[test]
    fn read_accepts_utf8_and_strips_an_optional_bom() {
        let temp = Temp::new();
        let plain = temp.path("plain.json");
        fs::write(&plain, r#"{"message":"héllo"}"#.as_bytes()).unwrap();
        assert_eq!(read_import_text(&plain).unwrap(), r#"{"message":"héllo"}"#);

        let bom = temp.path("bom.json");
        let bytes = [vec![0xef, 0xbb, 0xbf], br#"{"ok":true}"#.to_vec()].concat();
        fs::write(&bom, bytes).unwrap();
        assert_eq!(read_import_text(&bom).unwrap(), r#"{"ok":true}"#);
    }

    #[test]
    fn read_accepts_empty_utf8_input() {
        let temp = Temp::new();
        let path = temp.path("empty.json");
        fs::write(&path, []).unwrap();
        assert_eq!(read_import_text(&path).unwrap(), "");
    }

    #[test]
    fn read_rejects_invalid_utf8_clearly() {
        let temp = Temp::new();
        let path = temp.path("invalid.json");
        fs::write(&path, [0xff, 0xfe, 0xfd]).unwrap();
        let error = read_import_text(&path).unwrap_err();
        assert!(error.contains("UTF-8"), "unexpected error: {error}");
    }

    #[test]
    fn read_accepts_exactly_five_mib() {
        let temp = Temp::new();
        let path = temp.path("exact.json");
        let bytes = vec![b'a'; MAX_PROFILE_TRANSFER_BYTES as usize];
        fs::write(&path, &bytes).unwrap();
        assert_eq!(read_import_text(&path).unwrap().len(), bytes.len());
    }

    #[test]
    fn read_rejects_five_mib_plus_one_while_reading() {
        let bytes = vec![b'a'; MAX_PROFILE_TRANSFER_BYTES as usize + 1];
        let error = read_import_text_from(Cursor::new(bytes)).unwrap_err();
        assert!(error.contains("5 MiB"), "unexpected error: {error}");
    }

    #[test]
    fn read_rejects_directory_and_missing_inputs_clearly() {
        let temp = Temp::new();
        let directory_error = read_import_text(&temp.0).unwrap_err();
        assert!(directory_error.contains("not a regular file"), "{directory_error}");
        let missing_error = read_import_text(&temp.path("missing.json")).unwrap_err();
        assert!(!missing_error.is_empty());
    }

    #[test]
    fn export_preserves_exact_bytes_and_atomically_overwrites() {
        let temp = Temp::new();
        let path = temp.path("Arc-Power-Profile.json");
        let first = r#"{
  "message": "héllo"
}
"#.as_bytes();
        let second = br#"{"replacement":true}"#;
        fs::write(&path, b"old bytes").unwrap();

        write_export_json(&destination(&path), first).unwrap();
        assert_eq!(fs::read(&path).unwrap(), first);
        assert_no_temporary_files(&temp);

        write_export_json(&destination(&path), second).unwrap();
        assert_eq!(fs::read(&path).unwrap(), second);
        assert_no_temporary_files(&temp);
    }

    #[test]
    fn export_temp_name_is_bounded_for_a_near_255_unit_destination() {
        const NTFS_COMPONENT_LIMIT: usize = 255;
        // `.arc-power-` (11) + maximum u32 PID (10) + `-` (1)
        // + random u128 hex (32) + `.tmp` (4).
        const FIXED_TEMP_COMPONENT_LIMIT: usize = 58;

        let temp = Temp::new();
        let destination_name = format!("{}.json", "a".repeat(235));
        assert_eq!(destination_name.encode_utf16().count(), 240);
        assert!(destination_name.encode_utf16().count() <= NTFS_COMPONENT_LIMIT);
        let path = temp.path(&destination_name);
        // The real MoveFileExW replacement needs a verbatim path for this
        // intentionally long full path; the component lengths remain 240/58.
        #[cfg(windows)]
        let path = PathBuf::from(format!(r"\\?\{}", path.display()));
        let original = b"original";
        let exported = br#"{"nearLimit":true}"#;
        fs::write(&path, original).unwrap();

        let mut observed_temp_units = None;
        let result = write_export_json_inner(
            &path,
            exported,
            |source, destination| {
                let component = source.file_name().unwrap().to_string_lossy();
                observed_temp_units = Some(component.encode_utf16().count());
                super::atomic_replace(source, destination)
            },
            |path| fs::read(path).map_err(|error| error.to_string()),
        );
        if let Err(error) = &result {
            assert_eq!(
                fs::read(&path).unwrap(),
                original,
                "failed export changed the original destination: {error}"
            );
        }
        result.unwrap();

        let observed = observed_temp_units.expect("replacement must observe the temporary name");
        assert!(
            observed <= FIXED_TEMP_COMPONENT_LIMIT,
            "temporary component has {observed} UTF-16 units; fixed-name maximum is 58"
        );
        assert!(observed <= NTFS_COMPONENT_LIMIT);
        assert_eq!(fs::read(&path).unwrap(), exported, "read-back bytes differ");
        assert_no_temporary_files(&temp);

        let failure = write_export_json_inner(
            &path,
            b"must not land",
            |_, _| Err("injected near-limit replacement failure".to_owned()),
            |_| panic!("read-back must not run after replacement failure"),
        );
        assert!(failure
            .unwrap_err()
            .contains("injected near-limit replacement failure"));
        assert_eq!(fs::read(&path).unwrap(), exported);
        assert_no_temporary_files(&temp);
    }
    #[test]
    fn export_rejects_a_directory_destination() {
        let temp = Temp::new();
        let error = write_export_json(&destination(&temp.0), br#"{"ok":true}"#).unwrap_err();
        assert!(error.contains("not a regular file"), "{error}");
        assert_no_temporary_files(&temp);
    }

    #[test]
    fn failed_replacement_cleans_the_temporary_file_and_preserves_the_original() {
        let temp = Temp::new();
        let path = temp.path("profile.json");
        fs::write(&path, b"original").unwrap();
        let result = write_export_json_inner(
            &path,
            b"replacement",
            |source, _| {
                assert_eq!(fs::read(source).unwrap(), b"replacement");
                Err("injected replacement failure".to_owned())
            },
            |_| Ok(b"replacement".to_vec()),
        );
        assert!(result.unwrap_err().contains("injected replacement failure"));
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert_no_temporary_files(&temp);
    }

    #[test]
    fn read_back_mismatch_is_an_error_and_cleans_the_temporary_file() {
        let temp = Temp::new();
        let path = temp.path("profile.json");
        let result = write_export_json_inner(
            &path,
            b"expected",
            |source, destination| fs::rename(source, destination).map_err(|error| error.to_string()),
            |_| Ok(b"different".to_vec()),
        );
        let error = result.unwrap_err();
        assert!(error.contains("read-back"), "unexpected error: {error}");
        assert_no_temporary_files(&temp);
    }
}
