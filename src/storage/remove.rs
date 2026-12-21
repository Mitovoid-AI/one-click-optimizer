//! Removing what the Disk space pages found, three ways:
//! - Recycle Bin (default): you can restore from the bin. Space comes back
//!   when the bin is emptied. Items too big for a drive's bin go to the
//!   quarantine folder instead, so nothing is deleted for good by surprise.
//! - Quarantine: moved to `<drive>\OneClick Optimizer Quarantine\<date>` on
//!   the same drive (instant). Undo from History; deleted for good after
//!   `QUARANTINE_DAYS`.
//! - For good: deleted now. Space comes back now.
//!
//! Every item is checked again right before it goes (`check`).

use super::safety::Protected;
use super::{fsx, hash, norm, zip, Item, Verify, DAY};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub const QUARANTINE: &str = "OneClick Optimizer Quarantine";
pub const QUARANTINE_DAYS: u64 = 30;
/// `QUARANTINE` in lower case (for matching folder names).
pub const QUARANTINE_LOWER: &str = "oneclick optimizer quarantine";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    RecycleBin,
    Quarantine,
    Permanent,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::RecycleBin => "Recycle Bin",
            Mode::Quarantine => "Quarantine folder (undo for 30 days)",
            Mode::Permanent => "Delete for good",
        }
    }
    pub fn next(self) -> Mode {
        match self {
            Mode::RecycleBin => Mode::Quarantine,
            Mode::Quarantine => Mode::Permanent,
            Mode::Permanent => Mode::RecycleBin,
        }
    }
}

/// One item as the remover receives it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spec {
    pub path: String,
    pub is_dir: bool,
    pub bytes: u64,
    pub modified: u64,
    pub verify: Verify,
}

impl From<&Item> for Spec {
    fn from(it: &Item) -> Spec {
        Spec { path: it.path.to_string_lossy().to_string(), is_dir: it.is_dir, bytes: it.bytes, modified: it.modified, verify: it.verify.clone() }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub removed: u64,
    /// Size of what was handled (moved or deleted).
    pub bytes: u64,
    /// Space that came back right now (deleted for good).
    pub freed: u64,
    pub skipped: Vec<String>,
    /// Quarantine moves (from, to), for undo.
    pub moves: Vec<(String, String)>,
}

impl Report {
    pub fn text(&self, mode: Mode) -> String {
        let n = self.removed;
        let what = if n == 1 { "1 item".to_string() } else { format!("{n} items") };
        let mut s = match mode {
            Mode::RecycleBin => format!("moved {what} ({}) to the Recycle Bin; the space comes back when you empty it", crate::util::fmt_bytes(self.bytes)),
            Mode::Quarantine => format!("set aside {what} ({}) in the quarantine folder; undo from History & undo, or they are deleted for good in {QUARANTINE_DAYS} days", crate::util::fmt_bytes(self.bytes)),
            Mode::Permanent => format!("deleted {what}, {} freed", crate::util::fmt_bytes(self.freed)),
        };
        if !self.skipped.is_empty() {
            s.push_str(&format!("; {} left alone ({})", self.skipped.len(), self.skipped[0]));
        }
        s
    }
}

fn name_of(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().to_string())
}

/// Folder with nothing but empty folders inside?
pub fn is_empty_tree(dir: &Path) -> bool {
    match fsx::list(dir) {
        Ok(entries) => entries.iter().all(|e| e.is_dir() && !e.is_link() && is_empty_tree(&dir.join(&e.name))),
        Err(_) => false,
    }
}

/// Checks one item again right before it goes.
pub fn check(spec: &Spec, protected: &Protected) -> Result<(), String> {
    let path = Path::new(&spec.path);
    let name = name_of(path);
    if let Some(why) = protected.reason(path, spec.is_dir) {
        return Err(format!("{name}: {why}"));
    }
    let Some((size, mtime, is_dir)) = fsx::stat(path) else { return Err(format!("{name}: already gone")) };
    if is_dir != spec.is_dir {
        return Err(format!("{name}: changed since the scan"));
    }
    let unchanged = || if size == spec.bytes && mtime == spec.modified { Ok(()) } else { Err(format!("{name}: changed since the scan")) };
    match &spec.verify {
        Verify::Unchanged => unchanged(),
        Verify::SameAs { keep } => {
            let keep = Path::new(keep);
            if norm(keep) == norm(path) || !keep.is_file() {
                return Err(format!("{name}: the copy that stays is gone"));
            }
            match hash::same_bytes(path, keep) {
                Ok(true) => Ok(()),
                Ok(false) => Err(format!("{name}: no longer the same as the copy that stays")),
                Err(e) => Err(format!("{name}: couldn't compare ({e})")),
            }
        }
        Verify::Unzipped => {
            unchanged()?;
            zip::unzipped_into(path).map(|_| ()).ok_or_else(|| format!("{name}: its unzipped folder changed"))
        }
        Verify::Empty => {
            if is_empty_tree(path) {
                Ok(())
            } else {
                Err(format!("{name}: no longer empty"))
            }
        }
        Verify::Exists => Ok(()),
    }
}

// ------------------------------------------------------------ deleting

fn clear_readonly(p: &Path) {
    if let Ok(md) = std::fs::symlink_metadata(p) {
        let mut perm = md.permissions();
        if perm.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            let _ = std::fs::set_permissions(p, perm);
        }
    }
}

/// Deletes a folder's contents, removing links themselves (never what they
/// point to). Returns (bytes deleted, files that couldn't go).
fn remove_tree(dir: &Path) -> (u64, u64) {
    let (mut bytes, mut stuck) = (0, 0);
    let Ok(entries) = fsx::list(dir) else { return (0, 1) };
    for e in entries {
        let p = dir.join(&e.name);
        if e.is_link() {
            let r = if e.is_dir() { std::fs::remove_dir(&p) } else { std::fs::remove_file(&p) };
            if r.is_err() {
                stuck += 1;
            }
        } else if e.is_dir() {
            let (b, s) = remove_tree(&p);
            bytes += b;
            stuck += s;
            clear_readonly(&p);
            let _ = std::fs::remove_dir(&p);
        } else {
            let mut ok = std::fs::remove_file(&p).is_ok();
            if !ok {
                clear_readonly(&p);
                ok = std::fs::remove_file(&p).is_ok();
            }
            if ok {
                bytes += if e.is_placeholder() { 0 } else { e.size };
            } else {
                stuck += 1;
            }
        }
    }
    (bytes, stuck)
}

/// Takes ownership of a system leftover folder (admin only) so it can go.
fn take_ownership(dir: &Path) {
    let d = dir.to_string_lossy().to_string();
    let quiet = |args: &[&str]| {
        let _ = std::process::Command::new(args[0]).args(&args[1..]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
    };
    quiet(&["takeown", "/f", &d, "/r", "/a", "/d", "Y"]);
    quiet(&["icacls", &d, "/grant", "*S-1-5-32-544:F", "/t", "/c", "/q"]);
}

fn delete_for_good(spec: &Spec) -> Result<u64, String> {
    let path = Path::new(&spec.path);
    if spec.is_dir {
        let (mut bytes, mut stuck) = remove_tree(path);
        if stuck > 0 && crate::sys::is_elevated() {
            take_ownership(path);
            let (b, s) = remove_tree(path);
            bytes += b;
            stuck = s;
        }
        clear_readonly(path);
        let _ = std::fs::remove_dir(path);
        if stuck > 0 {
            return Err(format!("{}: {stuck} file(s) in use or locked were left", name_of(path)));
        }
        Ok(bytes)
    } else {
        if std::fs::remove_file(path).is_err() {
            clear_readonly(path);
            std::fs::remove_file(path).map_err(|e| format!("{}: {e}", name_of(path)))?;
        }
        Ok(spec.bytes)
    }
}

const FO_DELETE: u32 = 3;
const FOF_SILENT: u16 = 0x4;
const FOF_NOCONFIRMATION: u16 = 0x10;
const FOF_ALLOWUNDO: u16 = 0x40;
const FOF_NOERRORUI: u16 = 0x400;
const FOF_WANTNUKEWARNING: u16 = 0x4000;

fn to_bin(path: &Path) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::{SHFileOperationW, SHFILEOPSTRUCTW};
    let s = path.to_string_lossy().to_string();
    if s.len() >= 259 {
        return Err(format!("{}: the path is too long for the Recycle Bin (choose the quarantine folder)", name_of(path)));
    }
    // Double-NUL-terminated list.
    let mut from: Vec<u16> = s.encode_utf16().collect();
    from.extend_from_slice(&[0, 0]);
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = FO_DELETE;
    op.pFrom = from.as_ptr();
    // FOF_WANTNUKEWARNING: if Windows can't recycle it after all, ask rather
    // than delete it for good.
    op.fFlags = FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOF_WANTNUKEWARNING;
    let r = unsafe { SHFileOperationW(&mut op) };
    if r != 0 || op.fAnyOperationsAborted != 0 || path.exists() {
        return Err(format!("{}: the Recycle Bin refused it (in use?)", name_of(path)));
    }
    Ok(())
}

// --------------------------------------------------------------- quarantine

/// `<drive>\OneClick Optimizer Quarantine` for the drive of `path`
/// (`OCO_QUARANTINE_DIR` replaces it for tests).
pub fn quarantine_root(path: &Path) -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("OCO_QUARANTINE_DIR").map(PathBuf::from).filter(|p| p.is_absolute()) {
        return Some(d);
    }
    fsx::drive_root(path).map(|r| r.join(QUARANTINE))
}

/// "2026-12-21 153012" (UTC) for a batch folder, and back.
pub fn batch_name(unix: u64) -> String {
    let d = super::fmt_day(unix); // "21 Dec 2026"
    let mut parts = d.split(' ');
    let (day, mon, year) = (parts.next().unwrap_or("1"), parts.next().unwrap_or("Jan"), parts.next().unwrap_or("1970"));
    let m = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"].iter().position(|x| *x == mon).unwrap_or(0) + 1;
    let secs = unix % DAY;
    format!("{year}-{m:02}-{:02} {:02}{:02}{:02}", day.parse::<u32>().unwrap_or(1), secs / 3600, secs % 3600 / 60, secs % 60)
}

pub fn parse_batch(name: &str) -> Option<u64> {
    let (date, time) = name.split_once(' ')?;
    let mut d = date.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    if time.len() != 6 || !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return None;
    }
    let t: u64 = time.parse().ok()?;
    // Days from civil (Howard Hinnant).
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days as u64 * DAY + (t / 10_000) * 3600 + (t / 100 % 100) * 60 + t % 100)
}

const README: &str = "Files OneClick Optimizer set aside.\r\n\r\nEach dated folder is deleted for good 30 days after its date.\r\nTo get files back, use History & undo in OneClick Optimizer, or move them back yourself:\r\nthe folders inside each dated folder follow the original drive and path.\r\n";

fn quarantine(spec: &Spec, batch: &str) -> Result<(String, String), String> {
    let src = Path::new(&spec.path);
    let root = quarantine_root(src).ok_or_else(|| format!("{}: no drive letter", name_of(src)))?;
    let s = src.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let (drive, rest) = s.split_once(":\\").ok_or_else(|| format!("{}: no drive letter", name_of(src)))?;
    let mut dst = root.join(batch).join(drive.to_uppercase()).join(rest);
    let mut n = 2;
    while dst.exists() {
        dst = root.join(batch).join(drive.to_uppercase()).join(format!("{rest} ({n})"));
        n += 1;
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", name_of(src)))?;
    }
    let readme = root.join("README.txt");
    if !readme.exists() {
        let _ = std::fs::write(readme, README);
    }
    std::fs::rename(src, &dst).map_err(|e| format!("{}: couldn't move it ({e})", name_of(src)))?;
    Ok((spec.path.clone(), dst.to_string_lossy().to_string()))
}

/// Puts quarantined items back. Returns (restored, problems).
pub fn restore(moves: &[(String, String)]) -> (u64, Vec<String>) {
    let (mut ok, mut problems) = (0, Vec::new());
    for (src, dst) in moves {
        let (src, dst) = (Path::new(src), Path::new(dst));
        if src.exists() {
            problems.push(format!("{}: something new is in its old place", name_of(src)));
            continue;
        }
        if !dst.exists() {
            problems.push(format!("{}: no longer in the quarantine folder", name_of(src)));
            continue;
        }
        if let Some(parent) = src.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match std::fs::rename(dst, src) {
            Ok(()) => {
                ok += 1;
                // Tidy the now-empty folders inside the batch.
                let mut d = dst.parent();
                while let Some(dir) = d {
                    if dir.file_name().is_some_and(|n| n == QUARANTINE) || std::fs::remove_dir(dir).is_err() {
                        break;
                    }
                    d = dir.parent();
                }
            }
            Err(e) => problems.push(format!("{}: {e}", name_of(src))),
        }
    }
    (ok, problems)
}

/// Quarantine batches on this PC: (folder, date it was made, bytes).
pub fn batches(drives: &[PathBuf]) -> Vec<(PathBuf, u64, u64)> {
    let mut roots: Vec<PathBuf> = drives.iter().map(|d| d.join(QUARANTINE)).collect();
    if let Some(d) = std::env::var_os("OCO_QUARANTINE_DIR").map(PathBuf::from) {
        roots.push(d);
    }
    let mut out = Vec::new();
    for root in roots {
        let Ok(entries) = fsx::list(&root) else { continue };
        for e in entries.into_iter().filter(|e| e.is_dir() && !e.is_link()) {
            if let Some(made) = parse_batch(&e.name) {
                let dir = root.join(&e.name);
                let (_, bytes, _) = fsx::tree_size(&dir, None);
                out.push((dir, made, bytes));
            }
        }
    }
    out
}

/// Batches older than `QUARANTINE_DAYS`, ready to be deleted for good.
pub fn expired(drives: &[PathBuf], now: u64) -> Vec<Spec> {
    batches(drives)
        .into_iter()
        .filter(|(_, made, _)| now.saturating_sub(*made) > QUARANTINE_DAYS * DAY)
        .map(|(dir, made, bytes)| Spec { path: dir.to_string_lossy().to_string(), is_dir: true, bytes, modified: made, verify: Verify::Exists })
        .collect()
}

// --------------------------------------------------------------- Recycle Bin

/// How much a drive's Recycle Bin holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BinRoom {
    pub capacity: u64,
    pub used: u64,
    /// "Don't move files to the Recycle Bin" is set for the drive.
    pub disabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinPlan {
    Fits,
    /// Fits, but Windows deletes the oldest things in the bin for good to make room.
    PushesOutOld,
    /// Too big for the bin (or the bin is off): use the quarantine folder.
    TooBig,
}

pub fn bin_plan(total: u64, biggest: u64, room: BinRoom) -> BinPlan {
    if room.disabled || biggest > room.capacity || total > room.capacity {
        BinPlan::TooBig
    } else if room.used + total > room.capacity {
        BinPlan::PushesOutOld
    } else {
        BinPlan::Fits
    }
}

/// The Recycle Bin size set for the drive at `root` (Properties of the bin).
pub fn bin_room(root: &Path) -> Option<BinRoom> {
    use windows_sys::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;
    use windows_sys::Win32::UI::Shell::{SHQueryRecycleBinW, SHQUERYRBINFO};
    let mut buf = [0u16; 64];
    let root_w = crate::util::wide(&root.to_string_lossy());
    let guid = unsafe {
        (GetVolumeNameForVolumeMountPointW(root_w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) != 0)
            .then(|| crate::util::from_wide(&buf))
            .and_then(|v| v.find('{').map(|i| v[i..].trim_end_matches('\\').to_string()))
    };
    let (total, _) = fsx::disk_space(root)?;
    let key = guid.map(|g| format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{g}"));
    let hkcu = windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;
    let max_mb = key.as_deref().and_then(|k| super::safety::reg_dword(hkcu, k, "MaxCapacity"));
    let nuke = key.as_deref().and_then(|k| super::safety::reg_dword(hkcu, k, "NukeOnDelete")).unwrap_or(0) != 0;
    // Windows' default when never changed: about 5% of the drive.
    let capacity = max_mb.map_or(total / 20, |mb| mb as u64 * (1 << 20));
    let mut info: SHQUERYRBINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHQUERYRBINFO>() as u32;
    let used = if unsafe { SHQueryRecycleBinW(root_w.as_ptr(), &mut info) } == 0 { info.i64Size.max(0) as u64 } else { 0 };
    Some(BinRoom { capacity, used, disabled: nuke })
}

// ------------------------------------------------------------------- run

/// Removes `specs` with `mode`, checking each first. Items whose "copy that
/// stays" is also in the list are skipped, so a file and its last copy can
/// never both go.
pub fn run(specs: &[Spec], mode: Mode, protected: &Protected) -> Report {
    let mut rep = Report::default();
    let going: HashSet<String> = specs.iter().map(|s| norm(Path::new(&s.path))).collect();
    let batch = batch_name(crate::util::unix_now());
    for spec in specs {
        if let Verify::SameAs { keep } = &spec.verify {
            if going.contains(&norm(Path::new(keep))) {
                rep.skipped.push(format!("{}: its other copy was ticked too, so one stays", name_of(Path::new(&spec.path))));
                continue;
            }
        }
        if let Err(e) = check(spec, protected) {
            rep.skipped.push(e);
            continue;
        }
        let r = match mode {
            Mode::Permanent => delete_for_good(spec).map(|b| {
                rep.freed += b;
                b
            }),
            Mode::RecycleBin => to_bin(Path::new(&spec.path)).map(|_| spec.bytes),
            Mode::Quarantine => quarantine(spec, &batch).map(|m| {
                rep.moves.push(m);
                spec.bytes
            }),
        };
        match r {
            Ok(b) => {
                rep.removed += 1;
                rep.bytes += b;
            }
            Err(e) => rep.skipped.push(e),
        }
    }
    rep
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn bin_plans() {
        let room = BinRoom { capacity: 12 << 30, used: 2 << 30, disabled: false };
        assert_eq!(bin_plan(1 << 30, 1 << 30, room), BinPlan::Fits);
        assert_eq!(bin_plan(11 << 30, 1 << 30, room), BinPlan::PushesOutOld);
        assert_eq!(bin_plan(13 << 30, 1 << 30, room), BinPlan::TooBig, "more than the whole bin");
        assert_eq!(bin_plan(13 << 30, 13 << 30, room), BinPlan::TooBig, "one item bigger than the bin");
        assert_eq!(bin_plan(1, 1, BinRoom { disabled: true, ..room }), BinPlan::TooBig);
    }

    #[test]
    fn batch_names_round_trip() {
        let t = 1_797_811_200 + 15 * 3600 + 30 * 60 + 12;
        assert_eq!(batch_name(t), "2026-12-21 153012");
        assert_eq!(parse_batch("2026-12-21 153012"), Some(t));
        assert_eq!(parse_batch("notes"), None);
        assert_eq!(parse_batch("2026-13-01 000000"), None);
    }

    fn fixture(tag: &str) -> PathBuf {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(r"target\test-fixtures\oco-remove-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        base
    }

    fn spec(p: &Path, verify: Verify) -> Spec {
        let (bytes, modified, is_dir) = fsx::stat(p).unwrap();
        Spec { path: p.to_string_lossy().to_string(), is_dir, bytes, modified, verify }
    }

    #[test]
    fn checks_before_removing_and_deletes_for_good() {
        let base = fixture("good");
        let open = Protected::from_lists(&[], &[], Path::new(r"C:\Users\nobody"), Path::new(r"C:\Users"));
        let (a, b, c) = (base.join("a.jpg"), base.join("b.jpg"), base.join("c.jpg"));
        fs::write(&a, b"same").unwrap();
        fs::write(&b, b"same").unwrap();
        fs::write(&c, b"diff").unwrap();
        let d = base.join("d.jpg");
        fs::write(&d, b"dddd").unwrap();
        let changed = spec(&c, Verify::Unchanged);
        fs::write(&c, b"different now").unwrap();
        let specs = vec![
            spec(&b, Verify::SameAs { keep: a.to_string_lossy().into() }),
            changed,
            spec(&d, Verify::SameAs { keep: c.to_string_lossy().into() }),
        ];
        let rep = run(&specs, Mode::Permanent, &open);
        assert_eq!(rep.removed, 1, "{:?}", rep.skipped);
        assert!(!b.exists() && a.exists() && c.exists() && d.exists());
        assert_eq!(rep.skipped.len(), 2, "{:?}", rep.skipped);

        // Both copies ticked: neither goes.
        let (x, y) = (base.join("x.bin"), base.join("y.bin"));
        fs::write(&x, b"1").unwrap();
        fs::write(&y, b"1").unwrap();
        let both = vec![spec(&x, Verify::SameAs { keep: y.to_string_lossy().into() }), spec(&y, Verify::SameAs { keep: x.to_string_lossy().into() })];
        let rep = run(&both, Mode::Permanent, &open);
        assert_eq!(rep.removed, 0);
        assert!(x.exists() && y.exists());

        // A protected folder is refused even when asked.
        let guard = Protected::from_lists(&[&base], &[], Path::new(r"C:\Users\nobody"), Path::new(r"C:\Users"));
        let rep = run(&[spec(&x, Verify::Unchanged)], Mode::Permanent, &guard);
        assert_eq!(rep.removed, 0);
        assert!(x.exists());

        // Empty-folder check.
        fs::create_dir_all(base.join(r"empty\inner")).unwrap();
        fs::create_dir_all(base.join("full")).unwrap();
        fs::write(base.join(r"full\f"), b"x").unwrap();
        let rep = run(&[spec(&base.join("empty"), Verify::Empty), spec(&base.join("full"), Verify::Empty)], Mode::Permanent, &open);
        assert_eq!(rep.removed, 1);
        assert!(!base.join("empty").exists() && base.join("full").exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn quarantine_moves_and_restores() {
        let base = fixture("q");
        let qdir = base.join("quarantine");
        std::env::set_var("OCO_QUARANTINE_DIR", &qdir);
        let open = Protected::from_lists(&[], &[], Path::new(r"C:\Users\nobody"), Path::new(r"C:\Users"));
        let src = base.join(r"Downloads\setup.exe");
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        fs::write(&src, vec![9u8; 2048]).unwrap();
        let folder = base.join(r"Downloads\old");
        fs::create_dir_all(folder.join("x")).unwrap();
        fs::write(folder.join(r"x\y.txt"), b"y").unwrap();
        let rep = run(&[spec(&src, Verify::Unchanged), spec(&folder, Verify::Exists)], Mode::Quarantine, &open);
        assert_eq!(rep.removed, 2, "{:?}", rep.skipped);
        assert_eq!(rep.freed, 0, "quarantine frees nothing yet");
        assert!(!src.exists() && !folder.exists());
        assert!(Path::new(&rep.moves[0].1).exists());
        assert!(qdir.join("README.txt").exists());
        let (ok, problems) = restore(&rep.moves);
        assert_eq!(ok, 2, "{problems:?}");
        assert!(src.exists() && folder.join(r"x\y.txt").exists());
        assert_eq!(fs::read(&src).unwrap().len(), 2048);
        std::env::remove_var("OCO_QUARANTINE_DIR");
        let _ = fs::remove_dir_all(&base);
    }
}
