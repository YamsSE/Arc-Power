//! Windows staging-file primitives. Not connected to uninstall.

#[cfg(windows)]
use std::{fs::{File, OpenOptions}, io, os::windows::fs::{MetadataExt, OpenOptionsExt}, path::Path};

// Values from the local Windows SDK winnt.h/WinBase.h. The standard library's
// OpenOptionsExt passes these to CreateFileW.
#[cfg(windows)]
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
#[cfg(windows)]
const FILE_SHARE_READ: u32 = 0x1;

#[cfg(windows)]
fn is_regular_leaf(attributes: u32) -> bool {
    attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) == 0
}

/// Opens a read-only leaf without following a leaf reparse point and disallows
/// write/delete sharing while held. This is NOT protected staging: ancestors
/// may still be reparse points, hard links and ACLs are not validated, and a
/// pathname must not be trusted from untrusted input. Never launch this handle
/// or enable uninstall on the strength of this check alone.
#[cfg(windows)]
pub(crate) fn open_leaf_image(path: &Path) -> io::Result<File> {
    if !path.is_absolute() { return Err(io::Error::new(io::ErrorKind::InvalidInput, "image path must be absolute")); }
    let file = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || !is_regular_leaf(metadata.file_attributes()) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "image is not a regular non-reparse file"));
    }
    Ok(file)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::{fs, io::{Read, Write}, time::{SystemTime, UNIX_EPOCH}};

    #[test]
    fn opened_file_is_read_only_and_sharing_blocks_writers() {
        let id = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("arc-worker-fixture-{}-{id}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let path = root.join("image.bin");
        fs::OpenOptions::new().write(true).create_new(true).open(&path).unwrap().write_all(b"fixture").unwrap();
        let mut file = open_leaf_image(&path).unwrap();
        let mut bytes = Vec::new(); file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"fixture");
        assert!(fs::OpenOptions::new().write(true).open(&path).is_err());
        assert!(open_leaf_image(&root).is_err());
        drop(file);
        assert_eq!(fs::read(&path).unwrap(), b"fixture");
        fs::remove_file(&path).unwrap();
        fs::remove_dir(&root).unwrap();
    }

    #[test]
    fn reparse_and_directory_attributes_are_rejected() {
        assert!(is_regular_leaf(0));
        assert!(!is_regular_leaf(0x400));
        assert!(!is_regular_leaf(0x10));
    }
}
