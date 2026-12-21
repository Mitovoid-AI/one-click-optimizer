//! Disk space: what fills your drives (`map`), what can go (`leftovers`,
//! `dupes`, `downloads`) and how it goes safely (`remove`, `safety`).
//!
//! Every list works the same way: a read-only scan builds `Item`s, you tick
//! what goes, and `remove` checks each item again right before it acts (same
//! size and date, still a copy, still unzipped, not protected). Nothing is
//! removed while scanning.

pub mod downloads;
pub mod dupes;
pub mod fsx;
pub mod hash;
pub mod leftovers;
pub mod map;
pub mod remove;
pub mod safety;
pub mod zip;

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

pub const DAY: u64 = 86_400;
/// Files changed more recently than this are never ticked for you.
pub const RECENT_DAYS: u64 = 30;

/// How sure we are that removing an item loses nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    /// Rebuilds itself, or is a verified copy of a file that stays.
    Safe,
    /// Comes back with some work: a download, a reinstall.
    Rebuildable,
    /// Only you can judge. Never ticked for you.
    Yours,
}

impl Tier {
    pub fn label(self) -> &'static str {
        match self {
            Tier::Safe => "Safe",
            Tier::Rebuildable => "Can come back",
            Tier::Yours => "Your call",
        }
    }
}

/// What must still be true right before an item is removed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Verify {
    /// Still there with the same size and modified time (files).
    Unchanged,
    /// Still byte-for-byte the same as `keep`, which must still exist.
    SameAs { keep: String },
    /// A zip whose every entry is still in the folder next to it.
    Unzipped,
    /// Still there and still empty (folders).
    Empty,
    /// Still there (folders: re-measuring a big folder would take too long).
    Exists,
}

/// One thing a Disk space list offers to remove.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    pub path: PathBuf,
    pub is_dir: bool,
    pub bytes: u64,
    pub files: u64,
    /// Modified time in Unix seconds (the newest thing inside, for folders).
    pub modified: u64,
    pub tier: Tier,
    /// Section of the list ("Conda environments", "Old installers", ...).
    pub group: String,
    /// First column.
    pub label: String,
    /// Plain words: what it is and how it comes back.
    pub why: String,
    /// Ticked by default.
    pub ticked: bool,
    pub verify: Verify,
    /// Needs admin rights (Windows will ask once).
    pub admin: bool,
    /// Shown for information only; removed elsewhere (Windows Settings).
    pub info_only: bool,
}

impl Item {
    pub fn days_old(&self, now: u64) -> u64 {
        now.saturating_sub(self.modified) / DAY
    }
}

/// Live progress of a scan, shared with the window (read every ~150 ms).
#[derive(Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub bytes: AtomicU64,
    /// Steps done / total for scans that know their size (hashing).
    pub done: AtomicU64,
    pub total: AtomicU64,
    cancel: AtomicBool,
    phase: Mutex<String>,
}

impl Progress {
    pub fn set_phase(&self, s: impl Into<String>) {
        *self.phase.lock().unwrap_or_else(|e| e.into_inner()) = s.into();
    }
    pub fn phase(&self) -> String {
        self.phase.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    pub fn add_file(&self, bytes: u64) {
        self.files.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
    }
    pub fn get(&self) -> (u64, u64, u64, u64) {
        (self.files.load(Ordering::Relaxed), self.bytes.load(Ordering::Relaxed), self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed))
    }
}

/// Where things live on this PC. Tests build their own.
#[derive(Clone, Debug)]
pub struct Env {
    pub home: PathBuf,
    pub local: PathBuf,
    pub roaming: PathBuf,
    /// Fixed drive roots, e.g. `C:\`.
    pub drives: Vec<PathBuf>,
    /// `C:\`
    pub system_drive: PathBuf,
    /// Unix seconds.
    pub now: u64,
}

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute())
}

impl Env {
    pub fn current() -> Env {
        let home = env_path("USERPROFILE").unwrap_or_else(|| PathBuf::from(r"C:\Users\Default"));
        let sys = env_path("SystemDrive").map_or_else(|| PathBuf::from(r"C:\"), |d| PathBuf::from(format!("{}\\", d.to_string_lossy().trim_end_matches('\\'))));
        Env {
            local: env_path("LOCALAPPDATA").unwrap_or_else(|| home.join(r"AppData\Local")),
            roaming: env_path("APPDATA").unwrap_or_else(|| home.join(r"AppData\Roaming")),
            drives: fsx::fixed_drives(),
            system_drive: sys,
            home,
            now: crate::util::unix_now(),
        }
    }
}

/// Lower-case, backslashes, no trailing backslash: for comparing paths.
pub fn norm(p: &std::path::Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\").to_lowercase();
    let s = s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(s);
    s.trim_end_matches('\\').to_string()
}

/// Is `child` inside `parent` (or the same)? Both from `norm`.
pub fn within(child: &str, parent: &str) -> bool {
    child == parent || (child.len() > parent.len() && child.starts_with(parent) && child.as_bytes()[parent.len()] == b'\\')
}

/// "21 Dec 2026"-style date for a Unix time (UTC is close enough here).
pub fn fmt_day(unix: u64) -> String {
    let days = unix / DAY;
    // Civil-from-days (Howard Hinnant).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!("{d} {} {y}", MONTHS[(m - 1) as usize])
}

/// "today", "3 days ago", "5 months ago" for a Unix time.
pub fn ago(unix: u64, now: u64) -> String {
    if unix == 0 {
        return String::new();
    }
    match now.saturating_sub(unix) / DAY {
        0 => "today".into(),
        1 => "yesterday".into(),
        d if d < 60 => format!("{d} days ago"),
        d if d < 730 => format!("{} months ago", d / 30),
        d => format!("{} years ago", d / 365),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_compare_case_insensitively() {
        assert_eq!(norm(std::path::Path::new(r"\\?\Z:\Downloads\")), r"z:\downloads");
        assert!(within(r"z:\downloads\a.zip", r"z:\downloads"));
        assert!(within(r"z:\downloads", r"z:\downloads"));
        assert!(!within(r"z:\downloads2\a", r"z:\downloads"));
        assert!(!within(r"z:\down", r"z:\downloads"));
    }

    #[test]
    fn dates_read_naturally() {
        assert_eq!(fmt_day(0), "1 Jan 1970");
        assert_eq!(fmt_day(1_797_811_200), "21 Dec 2026");
        assert_eq!(fmt_day(951_782_400), "29 Feb 2000");
        let now = 1_000 * DAY;
        assert_eq!(ago(now, now), "today");
        assert_eq!(ago(now - 3 * DAY, now), "3 days ago");
        assert_eq!(ago(now - 90 * DAY, now), "3 months ago");
        assert_eq!(ago(0, now), "");
    }
}
