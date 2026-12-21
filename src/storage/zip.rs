//! Reads a zip file's table of contents (names and sizes, no unpacking) and
//! checks whether every file in it already sits in a folder next to it.
//!
//! A folder with the same name is not enough: each entry must exist at the
//! same relative path with the same size. Names that try to climb out of the
//! folder (`..`) or are absolute make the zip "not verifiable".

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZipEntry {
    /// Relative path with `\` separators.
    pub name: String,
    pub size: u64,
    pub is_dir: bool,
}

fn u16_at(b: &[u8], i: usize) -> Option<u64> {
    b.get(i..i + 2).map(|s| u16::from_le_bytes([s[0], s[1]]) as u64)
}
fn u32_at(b: &[u8], i: usize) -> Option<u64> {
    b.get(i..i + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as u64)
}
fn u64_at(b: &[u8], i: usize) -> Option<u64> {
    b.get(i..i + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap_or([0; 8])))
}

/// The entries listed in the zip's central directory.
pub fn entries(path: &Path) -> Result<Vec<ZipEntry>, String> {
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    if len < 22 {
        return Err("not a zip".into());
    }
    let tail_len = len.min(22 + 65_535 + 20);
    f.seek(SeekFrom::Start(len - tail_len)).map_err(|e| e.to_string())?;
    let mut tail = vec![0u8; tail_len as usize];
    f.read_exact(&mut tail).map_err(|e| e.to_string())?;
    let eocd = (0..=tail.len() - 22).rev().find(|&i| tail[i..i + 4] == [0x50, 0x4b, 0x05, 0x06]).ok_or("not a zip")?;
    let mut count = u16_at(&tail, eocd + 10).ok_or("bad zip")?;
    let mut cd_size = u32_at(&tail, eocd + 12).ok_or("bad zip")?;
    let mut cd_off = u32_at(&tail, eocd + 16).ok_or("bad zip")?;
    if count == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_off == 0xFFFF_FFFF {
        // ZIP64: the locator sits right before the classic end record.
        let loc = eocd.checked_sub(20).ok_or("bad zip64")?;
        if tail[loc..loc + 4] != [0x50, 0x4b, 0x06, 0x07] {
            return Err("bad zip64".into());
        }
        let rec_off = u64_at(&tail, loc + 8).ok_or("bad zip64")?;
        f.seek(SeekFrom::Start(rec_off)).map_err(|e| e.to_string())?;
        let mut rec = [0u8; 56];
        f.read_exact(&mut rec).map_err(|e| e.to_string())?;
        if rec[..4] != [0x50, 0x4b, 0x06, 0x06] {
            return Err("bad zip64".into());
        }
        count = u64_at(&rec, 32).ok_or("bad zip64")?;
        cd_size = u64_at(&rec, 40).ok_or("bad zip64")?;
        cd_off = u64_at(&rec, 48).ok_or("bad zip64")?;
    }
    if cd_size > 256 << 20 || cd_off + cd_size > len {
        return Err("zip table too big".into());
    }
    f.seek(SeekFrom::Start(cd_off)).map_err(|e| e.to_string())?;
    let mut cd = vec![0u8; cd_size as usize];
    f.read_exact(&mut cd).map_err(|e| e.to_string())?;

    let mut out = Vec::with_capacity(count.min(1 << 20) as usize);
    let mut i = 0usize;
    while i + 46 <= cd.len() && out.len() < count as usize {
        if cd[i..i + 4] != [0x50, 0x4b, 0x01, 0x02] {
            return Err("bad zip table".into());
        }
        let flags = u16_at(&cd, i + 8).unwrap_or(0);
        let mut size = u32_at(&cd, i + 24).unwrap_or(0);
        let comp = u32_at(&cd, i + 20).unwrap_or(0);
        let name_len = u16_at(&cd, i + 28).unwrap_or(0) as usize;
        let extra_len = u16_at(&cd, i + 30).unwrap_or(0) as usize;
        let comment_len = u16_at(&cd, i + 32).unwrap_or(0) as usize;
        let name_raw = cd.get(i + 46..i + 46 + name_len).ok_or("bad zip table")?;
        let extra = cd.get(i + 46 + name_len..i + 46 + name_len + extra_len).unwrap_or(&[]);
        let mut name = if flags & 0x800 != 0 || name_raw.is_ascii() { String::from_utf8_lossy(name_raw).to_string() } else { String::new() };
        // Extra fields: ZIP64 sizes (0x0001) and Info-ZIP's UTF-8 name (0x7075).
        let mut j = 0;
        while j + 4 <= extra.len() {
            let id = u16_at(extra, j).unwrap_or(0);
            let n = u16_at(extra, j + 2).unwrap_or(0) as usize;
            let body = extra.get(j + 4..j + 4 + n).unwrap_or(&[]);
            if id == 0x0001 && size == 0xFFFF_FFFF {
                size = u64_at(body, 0).unwrap_or(size);
            } else if id == 0x0001 && comp == 0xFFFF_FFFF {
                // Only the compressed size was too big; nothing we need.
            } else if id == 0x7075 && body.len() > 5 {
                name = String::from_utf8_lossy(&body[5..]).to_string();
            }
            j += 4 + n;
        }
        if name.is_empty() {
            // Old code-page names we can't decode reliably.
            return Err("names in an unknown code page".into());
        }
        let is_dir = name.ends_with('/') || name.ends_with('\\');
        out.push(ZipEntry { name: name.replace('/', "\\").trim_end_matches('\\').to_string(), size, is_dir });
        i += 46 + name_len + extra_len + comment_len;
    }
    Ok(out)
}

fn safe_name(n: &str) -> bool {
    !n.is_empty() && !n.starts_with('\\') && !n.contains(':') && !n.split('\\').any(|c| c == ".." || c == ".")
}

/// Files that matter for the comparison (Mac metadata is left out: many
/// unzip tools skip it).
fn files(entries: &[ZipEntry]) -> Vec<&ZipEntry> {
    entries.iter().filter(|e| !e.is_dir && !e.name.starts_with("__MACOSX\\") && !e.name.ends_with(".DS_Store")).collect()
}

fn all_present(base: &Path, files: &[&ZipEntry], strip: usize) -> bool {
    base.is_dir()
        && files.iter().all(|e| {
            let rel: Vec<&str> = e.name.split('\\').skip(strip).collect();
            !rel.is_empty() && super::fsx::stat(&base.join(rel.join("\\"))).is_some_and(|(size, _, dir)| !dir && size == e.size)
        })
}

/// The folder this zip was already unzipped into, if every file in it is
/// there with the same size. Tries "Extract here" and "Extract All" layouts.
pub fn unzipped_into(zip: &Path) -> Option<PathBuf> {
    let list = entries(zip).ok()?;
    if !list.iter().all(|e| safe_name(&e.name)) {
        return None;
    }
    let files = files(&list);
    if files.is_empty() {
        return None;
    }
    let parent = zip.parent()?;
    let stem = zip.file_stem()?.to_string_lossy().to_string();
    let same_dir = parent.join(&stem);
    // One top folder shared by every entry ("photos/...")?
    let first = files[0].name.split('\\').next().unwrap_or("").to_string();
    let common_top = files.iter().all(|e| e.name.split('\\').count() > 1 && e.name.split('\\').next() == Some(first.as_str()));
    if all_present(&same_dir, &files, 0) {
        return Some(same_dir);
    }
    if common_top {
        if all_present(&same_dir, &files, 1) {
            return Some(same_dir);
        }
        let top = parent.join(&first);
        if all_present(parent, &files, 0) {
            return Some(top);
        }
    }
    None
}

/// Writes a zip with stored (uncompressed) entries. Tests only.
#[cfg(test)]
pub fn write_stored(path: &Path, files: &[(&str, &[u8])]) {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in files {
        let off = out.len() as u32;
        let n = name.as_bytes();
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // version, flags, method, time, date
        out.extend_from_slice(&0u32.to_le_bytes()); // crc (not checked here)
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(n.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(n);
        out.extend_from_slice(data);
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // made by, needed, flags, method, time, date
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(n.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // extra, comment, disk, int attr, ext attr
        central.extend_from_slice(&off.to_le_bytes());
        central.extend_from_slice(n);
    }
    let cd_off = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    std::fs::write(path, out).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn reads_entries_and_checks_unzipped_folders() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(r"target\test-fixtures\oco-zip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let zip = base.join("photos.zip");
        write_stored(&zip, &[("photos/", b""), ("photos/a.jpg", b"aaaa"), ("photos/sub/b.jpg", b"bb")]);
        let e = entries(&zip).unwrap();
        assert_eq!(e.len(), 3);
        assert_eq!(e[1], ZipEntry { name: r"photos\a.jpg".into(), size: 4, is_dir: false });
        assert!(e[0].is_dir);

        // Not unzipped yet.
        assert_eq!(unzipped_into(&zip), None);
        // "Extract here": base\photos\a.jpg ...
        fs::create_dir_all(base.join(r"photos\sub")).unwrap();
        fs::write(base.join(r"photos\a.jpg"), b"aaaa").unwrap();
        assert_eq!(unzipped_into(&zip), None, "one file is still missing");
        fs::write(base.join(r"photos\sub\b.jpg"), b"b").unwrap();
        assert_eq!(unzipped_into(&zip), None, "a file with a different size doesn't count");
        fs::write(base.join(r"photos\sub\b.jpg"), b"bb").unwrap();
        assert_eq!(unzipped_into(&zip), Some(base.join("photos")));

        // "Extract All" layout: base\stuff\stuff\x.txt for stuff.zip containing stuff/x.txt
        let z2 = base.join("stuff.zip");
        write_stored(&z2, &[("stuff/x.txt", b"xyz")]);
        fs::create_dir_all(base.join(r"stuff\stuff")).unwrap();
        fs::write(base.join(r"stuff\stuff\x.txt"), b"xyz").unwrap();
        assert_eq!(unzipped_into(&z2), Some(base.join("stuff")));

        // Names that climb out are never trusted.
        let z3 = base.join("evil.zip");
        write_stored(&z3, &[("../x.txt", b"xyz")]);
        assert_eq!(unzipped_into(&z3), None);
        assert!(entries(&base.join(r"photos\a.jpg")).is_err(), "not a zip");
        let _ = fs::remove_dir_all(&base);
    }
}
