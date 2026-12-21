//! Fast folder listing (FindFirstFileExW with the basic info level and large
//! fetches), drive lists, free space and file identities.
//!
//! Links (junctions, symlinks) are reported but never followed by anything in
//! `storage`; cloud placeholders (OneDrive files not on this PC) are skipped
//! and not counted, because they take no space here.

use crate::util::{from_wide, wide};
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, FILETIME, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, GetDiskFreeSpaceExW,
    GetDriveTypeW, GetFileInformationByHandle, GetLogicalDrives, BY_HANDLE_FILE_INFORMATION, FIND_FIRST_EX_LARGE_FETCH,
    WIN32_FIND_DATAW,
};

pub const ATTR_READONLY: u32 = 0x1;
pub const ATTR_HIDDEN: u32 = 0x2;
pub const ATTR_SYSTEM: u32 = 0x4;
pub const ATTR_DIRECTORY: u32 = 0x10;
pub const ATTR_REPARSE: u32 = 0x400;
const ATTR_OFFLINE: u32 = 0x1000;
const ATTR_RECALL_ON_OPEN: u32 = 0x4_0000;
const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;

/// One name in a folder.
#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub attrs: u32,
    pub size: u64,
    /// Last write, Unix seconds.
    pub mtime: u64,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.attrs & ATTR_DIRECTORY != 0
    }
    pub fn is_link(&self) -> bool {
        self.attrs & ATTR_REPARSE != 0
    }
    /// A cloud file whose content isn't on this PC.
    pub fn is_placeholder(&self) -> bool {
        self.attrs & (ATTR_OFFLINE | ATTR_RECALL_ON_OPEN | ATTR_RECALL_ON_DATA_ACCESS) != 0
    }
    pub fn lower(&self) -> String {
        self.name.to_lowercase()
    }
}

pub fn filetime_unix(ft: FILETIME) -> u64 {
    let t = (ft.dwHighDateTime as u64) << 32 | ft.dwLowDateTime as u64;
    t.saturating_sub(116_444_736_000_000_000) / 10_000_000
}

/// `\\?\` form so long paths work.
pub fn verbatim(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    if s.starts_with(r"\\?\") {
        s
    } else if let Some(unc) = s.strip_prefix(r"\\") {
        format!(r"\\?\UNC\{unc}")
    } else {
        format!(r"\\?\{s}")
    }
}

/// Everything directly inside `dir` ("." and ".." left out).
pub fn list(dir: &Path) -> std::io::Result<Vec<Entry>> {
    let pattern = wide(&format!("{}\\*", verbatim(dir).trim_end_matches('\\')));
    let mut out = Vec::new();
    unsafe {
        let mut fd: WIN32_FIND_DATAW = std::mem::zeroed();
        let h = FindFirstFileExW(pattern.as_ptr(), FindExInfoBasic, &mut fd as *mut _ as *mut _, FindExSearchNameMatch, std::ptr::null(), FIND_FIRST_EX_LARGE_FETCH);
        if h == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::from_raw_os_error(GetLastError() as i32));
        }
        loop {
            let name = from_wide(&fd.cFileName);
            if name != "." && name != ".." {
                out.push(Entry {
                    name,
                    attrs: fd.dwFileAttributes,
                    size: (fd.nFileSizeHigh as u64) << 32 | fd.nFileSizeLow as u64,
                    mtime: filetime_unix(fd.ftLastWriteTime),
                });
            }
            if FindNextFileW(h, &mut fd) == 0 {
                break;
            }
        }
        FindClose(h);
    }
    Ok(out)
}

/// (files, bytes, newest modified time) under `dir`. Links and cloud
/// placeholders are not counted; unreadable folders are skipped.
pub fn tree_size(dir: &Path, progress: Option<&super::Progress>) -> (u64, u64, u64) {
    let (mut files, mut bytes, mut newest) = (0u64, 0u64, 0u64);
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        if progress.is_some_and(|p| p.cancelled()) {
            break;
        }
        let Ok(entries) = list(&d) else { continue };
        for e in entries {
            if e.is_link() {
                continue;
            }
            if e.is_dir() {
                stack.push(d.join(&e.name));
            } else if !e.is_placeholder() {
                files += 1;
                bytes += e.size;
                newest = newest.max(e.mtime);
                if let Some(p) = progress {
                    p.add_file(e.size);
                }
            }
        }
    }
    (files, bytes, newest)
}

/// Fixed drive roots (`C:\`, `Z:\`...). `OCO_STORAGE_DRIVES` (`;`-separated
/// folders) replaces them for tests.
pub fn fixed_drives() -> Vec<PathBuf> {
    if let Ok(v) = std::env::var("OCO_STORAGE_DRIVES") {
        return v.split(';').map(PathBuf::from).filter(|p| p.is_absolute()).collect();
    }
    let mask = unsafe { GetLogicalDrives() };
    (0..26u32)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| format!("{}:\\", (b'A' + i as u8) as char))
        .filter(|root| unsafe { GetDriveTypeW(wide(root).as_ptr()) } == 3) // DRIVE_FIXED
        .map(PathBuf::from)
        .collect()
}

/// (total, free) bytes of the drive holding `root`.
pub fn disk_space(root: &Path) -> Option<(u64, u64)> {
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    let ok = unsafe { GetDiskFreeSpaceExW(wide(&root.to_string_lossy()).as_ptr(), &mut avail, &mut total, &mut free) };
    (ok != 0).then_some((total, free))
}

/// `C:\` for any path on drive C.
pub fn drive_root(p: &Path) -> Option<PathBuf> {
    let s = p.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let b = s.as_bytes();
    (b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic()).then(|| PathBuf::from(format!("{}:\\", (b[0] as char).to_ascii_uppercase())))
}

/// (volume serial, file index, link count): the same file reached through
/// two hard links has the same identity.
pub fn file_id(p: &Path) -> Option<(u32, u64, u32)> {
    unsafe {
        // FILE_READ_ATTRIBUTES, share everything, OPEN_EXISTING, BACKUP_SEMANTICS
        let h = CreateFileW(wide(&verbatim(p)).as_ptr(), 0x80, 7, std::ptr::null(), 3, 0x0200_0000, std::ptr::null_mut());
        if h == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        let ok = GetFileInformationByHandle(h, &mut info);
        CloseHandle(h);
        (ok != 0).then(|| (info.dwVolumeSerialNumber, (info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64, info.nNumberOfLinks))
    }
}

/// Size and modified time (Unix seconds) of a file, without following links.
pub fn stat(p: &Path) -> Option<(u64, u64, bool)> {
    use std::os::windows::fs::MetadataExt;
    let md = std::fs::symlink_metadata(p).ok()?;
    let mtime = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    Some((md.len(), mtime, md.file_attributes() & ATTR_DIRECTORY != 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbatim_and_drive_root() {
        assert_eq!(verbatim(Path::new(r"C:\a\b")), r"\\?\C:\a\b");
        assert_eq!(verbatim(Path::new(r"\\?\C:\a")), r"\\?\C:\a");
        assert_eq!(verbatim(Path::new(r"\\srv\share\x")), r"\\?\UNC\srv\share\x");
        assert_eq!(drive_root(Path::new(r"z:\Downloads\a.zip")), Some(PathBuf::from(r"Z:\")));
        assert_eq!(drive_root(Path::new(r"\\?\C:\x")), Some(PathBuf::from(r"C:\")));
        assert_eq!(drive_root(Path::new("relative")), None);
    }

    #[test]
    fn lists_a_folder_and_finds_hard_links() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(r"target\test-fixtures\oco-fsx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("sub")).unwrap();
        std::fs::write(base.join("a.bin"), vec![1u8; 1234]).unwrap();
        std::fs::write(base.join(r"sub\b.bin"), vec![2u8; 10]).unwrap();
        std::fs::hard_link(base.join("a.bin"), base.join("a-link.bin")).unwrap();
        let mut names: Vec<String> = list(&base).unwrap().into_iter().map(|e| e.name).collect();
        names.sort();
        assert_eq!(names, vec!["a-link.bin", "a.bin", "sub"]);
        let a = list(&base).unwrap().into_iter().find(|e| e.name == "a.bin").unwrap();
        assert_eq!(a.size, 1234);
        assert!(a.mtime > 1_600_000_000);
        assert_eq!(tree_size(&base, None), (3, 1234 * 2 + 10, tree_size(&base, None).2));
        let (v1, i1, links) = file_id(&base.join("a.bin")).unwrap();
        assert_eq!((v1, i1), file_id(&base.join("a-link.bin")).map(|(v, i, _)| (v, i)).unwrap());
        assert_eq!(links, 2);
        assert_ne!(i1, file_id(&base.join(r"sub\b.bin")).unwrap().1);
        assert!(list(&base.join("missing")).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }
}
