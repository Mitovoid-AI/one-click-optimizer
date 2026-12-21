//! Duplicate files. Two files count as copies only when they have the same
//! size, the same first and last 64 KB and the same SHA-256 of the whole
//! file; names don't matter ("VID_2024.mp4" can be a copy of "nani.mp4").
//! Hard links are one file, not copies. Right before a copy is removed it is
//! compared byte for byte with the copy that stays (`remove::check`).
//!
//! Searched: your user folder and every other fixed drive. Skipped: Windows,
//! Program Files, AppData, installed apps and anything protected, code
//! projects (they have their own page), hidden and dot folders, cloud files
//! not on this PC, and key or password files.

use super::{fsx, hash, safety::Protected, Env, Item, Progress, Tier, Verify};
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// Smaller files are left out by default (lots of work, little space).
pub const MIN_SIZE: u64 = 1 << 20;
const THREADS: usize = 4;

#[derive(Clone, Debug, Serialize)]
pub struct Copy {
    pub path: PathBuf,
    pub modified: u64,
    /// Sits in an editing project's folder (Premiere, Resolve, Blender...).
    pub in_project: bool,
    /// Sits in a folder that looks like code, data or tests (below the search root).
    pub work: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Group {
    pub size: u64,
    pub sha256: String,
    /// Index in `copies` of the copy that stays.
    pub keep: usize,
    pub copies: Vec<Copy>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct DupeReport {
    pub roots: Vec<PathBuf>,
    pub groups: Vec<Group>,
    pub files_seen: u64,
    /// Files that had to be compared (same size as another).
    pub compared: u64,
    pub ms: u64,
    pub cancelled: bool,
}

impl DupeReport {
    /// Space the extra copies take.
    pub fn extra_bytes(&self) -> u64 {
        self.groups.iter().map(|g| g.size * (g.copies.len() as u64 - 1)).sum()
    }

    /// One list item per extra copy (the copy that stays is not an item).
    pub fn items(&self) -> Vec<Item> {
        let mut out = Vec::new();
        for g in &self.groups {
            let keep = &g.copies[g.keep];
            let keep_name = keep.path.file_name().map_or(String::new(), |n| n.to_string_lossy().to_string());
            let header = format!("{keep_name} \u{00B7} {} copies of {} \u{00B7} {}", g.copies.len(), crate::util::fmt_bytes(g.size), &g.sha256[..6]);
            for (i, c) in g.copies.iter().enumerate() {
                if i == g.keep {
                    continue;
                }
                let mut why = format!("Same size and same content (SHA-256) as {}, which stays.", keep.path.display());
                if keep.modified > c.modified {
                    why.push_str(" Note: the copy that stays shows a later Date modified, so sorting by date in Explorer changes for it.");
                }
                let work = c.work;
                if c.in_project {
                    why.push_str(" This copy sits in an editing project's folder, so it isn't ticked: the project may look for it there.");
                } else if work {
                    why.push_str(" It's in a folder that looks like code, data or tests, so it isn't ticked: check that nothing reads it from there.");
                }
                out.push(Item {
                    path: c.path.clone(),
                    is_dir: false,
                    bytes: g.size,
                    files: 1,
                    modified: c.modified,
                    tier: if c.in_project || work { Tier::Yours } else { Tier::Safe },
                    group: header.clone(),
                    label: location(&c.path),
                    why,
                    ticked: !c.in_project && !work,
                    verify: Verify::SameAs { keep: keep.path.to_string_lossy().to_string() },
                    admin: false,
                    info_only: false,
                });
            }
        }
        out
    }
}

/// A copy's place, short enough for a list: `C:\…\narad-cover\Imported\song.mp3`.
pub fn location(p: &Path) -> String {
    let name = p.file_name().map_or(String::new(), |n| n.to_string_lossy().to_string());
    let dir = p.parent().map_or(String::new(), |d| d.display().to_string());
    let parts: Vec<&str> = dir.split('\\').filter(|x| !x.is_empty()).collect();
    if parts.len() <= 4 {
        return format!("{}\\{name}", dir.trim_end_matches('\\'));
    }
    format!("{}\\\u{2026}\\{}\\{}\\{name}", parts[0], parts[parts.len() - 2], parts[parts.len() - 1])
}

/// Your user folder plus every fixed drive except the Windows one.
pub fn default_roots(env: &Env) -> Vec<PathBuf> {
    let mut v = vec![env.home.clone()];
    let sys = super::norm(&env.system_drive);
    v.extend(env.drives.iter().filter(|d| super::norm(d) != sys).cloned());
    v
}

fn skip_dir(name: &str) -> bool {
    const SKIP: &[&str] = &[
        "node_modules",
        "__pycache__",
        "site-packages",
        "dist-packages",
        "$recycle.bin",
        "system volume information",
        "windows",
        "program files",
        "program files (x86)",
        "programdata",
        "appdata",
        "recovery",
        "msocache",
        "perflogs",
        "$windows.~bt",
        "$windows.~ws",
        "$sysreset",
        "$winreagent",
        "windowsapps",
        "onedrivetemp",
        super::remove::QUARANTINE_LOWER,
    ];
    let n = name.to_lowercase();
    n.starts_with('.') || SKIP.contains(&n.as_str())
}

/// A code project (handled on the Developer junk page, and its files belong together).
fn is_code_project(entries: &[fsx::Entry]) -> bool {
    entries.iter().any(|e| {
        let n = e.lower();
        if e.is_dir() {
            n == ".git"
        } else {
            ["package.json", "cargo.toml", "pyproject.toml", "setup.py", "build.gradle", "build.gradle.kts", "pom.xml", "go.mod", "gemfile", "composer.json"].contains(&n.as_str())
                || n.ends_with(".sln")
                || n.ends_with(".csproj")
        }
    })
}

/// An installed or unpacked program's folder (its files belong together).
fn is_app_folder(entries: &[fsx::Entry]) -> bool {
    let n = |ext: &str| entries.iter().filter(|e| !e.is_dir() && e.lower().ends_with(ext)).count();
    n(".exe") >= 1 && (n(".dll") >= 2 || n(".pak") >= 1 || n(".asar") >= 1)
}

/// Folder names that usually hold work in progress (code, data sets,
/// tests): copies there are listed but never ticked for you. Only the part
/// of the path below the search root counts.
fn looks_like_work(path: &Path, root: &Path) -> bool {
    const WORK: &[&str] = &["code", "codes", "src", "source", "projects", "project", "repos", "repo", "dev", "workspace", "github", "dataset", "datasets", "data", "test", "tests", "testing", "assets", "assets-src"];
    let rel = path.parent().and_then(|p| p.strip_prefix(root).ok()).map(|p| p.to_string_lossy().to_lowercase()).unwrap_or_default();
    rel.split('\\').any(|seg| WORK.contains(&seg))
}

/// An editing project's folder (video, audio, 3D).
fn has_project_file(entries: &[fsx::Entry]) -> bool {
    const EXT: &[&str] = &[
        "prproj", "aep", "drp", "kdenlive", "veg", "mlt", "fcpxml", "blend", "aup3", "flp", "als", "cpr", "npr", "rpp", "ptx", "tscproj", "camproj", "wfp", "osp", "shotcut",
        "tracktionedit", "tracktion", "song", "logicx", "band", "sesx", "psd", "afphoto", "afdesign", "kra", "xcf", "c4d", "max", "mb", "ma", "skp", "unity", "uproject",
    ];
    entries.iter().any(|e| !e.is_dir() && e.lower().rsplit_once('.').is_some_and(|(_, x)| EXT.contains(&x)))
}

struct Found {
    root: usize,
    path: PathBuf,
    size: u64,
    mtime: u64,
    in_project: bool,
}

#[allow(clippy::too_many_arguments)]
fn walk(root: usize, dir: &Path, depth: usize, min: u64, protected: &Protected, progress: &Progress, parent_project: bool, out: &mut Vec<Found>) {
    if progress.cancelled() || depth > 40 {
        return;
    }
    if depth <= 2 {
        progress.set_phase(format!("Listing {}", dir.display()));
    }
    let Ok(entries) = fsx::list(dir) else { return };
    if depth > 0 && (is_code_project(&entries) || is_app_folder(&entries)) {
        return;
    }
    let project_here = parent_project || has_project_file(&entries);
    for e in &entries {
        if e.is_link() {
            continue;
        }
        let path = dir.join(&e.name);
        if e.is_dir() {
            if e.attrs & fsx::ATTR_SYSTEM != 0 || skip_dir(&e.name) || protected.covers(&path) {
                continue;
            }
            walk(root, &path, depth + 1, min, protected, progress, project_here, out);
        } else if !e.is_placeholder() && e.size >= min && !super::safety::is_secret(&e.name) {
            progress.add_file(e.size);
            out.push(Found { root, path, size: e.size, mtime: e.mtime, in_project: project_here });
        }
    }
}

/// How suitable a copy is to stay: lower is better.
fn keep_rank(c: &Copy) -> (i32, u64, String) {
    let p = c.path.to_string_lossy().to_lowercase();
    let name = c.path.file_name().map_or(String::new(), |n| n.to_string_lossy().to_lowercase());
    let mut score = 0;
    if c.in_project {
        score -= 100;
    }
    if c.work {
        score -= 20;
    }
    if p.contains(r"\downloads\") {
        score += 30;
    }
    let stem = name.rsplit_once('.').map_or(name.as_str(), |(s, _)| s);
    let numbered = stem.ends_with(')') && stem.rfind(" (").is_some_and(|i| stem[i + 2..stem.len() - 1].chars().all(|ch| ch.is_ascii_digit()) && stem.len() > i + 3);
    if numbered || stem.contains(" - copy") || stem.starts_with("copy of") || name.starts_with('~') {
        score += 30;
    }
    let segs: Vec<&str> = p.split('\\').collect();
    if segs.iter().any(|s| ["sd card", "sdcard", "sd_card", "backup", "backups", "old", "temp", "tmp", "new folder", "copy", "dump"].contains(s)) {
        score += 10;
    }
    if p.contains("whatsapp") || p.contains("telegram desktop") {
        score += 5;
    }
    (score, c.modified, p)
}

/// Picks the copy that stays.
pub fn choose_keep(copies: &[Copy]) -> usize {
    (0..copies.len()).min_by_key(|&i| keep_rank(&copies[i])).unwrap_or(0)
}

/// Runs `f` over `items` on a few threads.
fn par_for<T: Sync>(items: &[T], f: impl Fn(&T) + Sync) {
    let next = AtomicUsize::new(0);
    std::thread::scope(|sc| {
        for _ in 0..THREADS.min(items.len().max(1)) {
            sc.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(it) = items.get(i) else { break };
                f(it);
            });
        }
    });
}

/// Finds duplicates under `roots` among files of at least `min` bytes.
pub fn scan(roots: &[PathBuf], min: u64, progress: &Progress) -> DupeReport {
    let t = std::time::Instant::now();
    let protected = Protected::current();
    scan_with(roots, min, &protected, progress, t)
}

pub fn scan_with(roots: &[PathBuf], min: u64, protected: &Protected, progress: &Progress, t: std::time::Instant) -> DupeReport {
    let mut found = Vec::new();
    for (i, r) in roots.iter().enumerate() {
        walk(i, r, 0, min.max(1), protected, progress, false, &mut found);
    }
    // The same file reached twice (user folder inside C:\, overlapping roots).
    found.sort_by(|a, b| super::norm(&a.path).cmp(&super::norm(&b.path)));
    found.dedup_by(|a, b| super::norm(&a.path) == super::norm(&b.path));
    let mut rep = DupeReport { roots: roots.to_vec(), files_seen: found.len() as u64, ..Default::default() };

    let mut by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, f) in found.iter().enumerate() {
        by_size.entry(f.size).or_default().push(i);
    }
    let mut same_size: Vec<Vec<usize>> = by_size.into_values().filter(|v| v.len() > 1).collect();
    // Biggest first, so the most space is found early.
    same_size.sort_by(|a, b| found[b[0]].size.cmp(&found[a[0]].size));
    let total: u64 = same_size.iter().map(|g| g.len() as u64).sum();
    rep.compared = total;
    progress.total.store(total, Ordering::Relaxed);
    progress.done.store(0, Ordering::Relaxed);
    progress.set_phase(format!("Comparing {total} files that have the same size as another\u{2026}"));

    let groups = Mutex::new(Vec::new());
    par_for(&same_size, |members| {
        if progress.cancelled() {
            return;
        }
        // Hard links: keep one name per real file.
        let mut ids = HashMap::new();
        let mut uniq = Vec::new();
        for &i in members {
            match fsx::file_id(&found[i].path) {
                Some((vol, idx, _)) => {
                    if ids.insert((vol, idx), i).is_none() {
                        uniq.push(i);
                    }
                }
                None => uniq.push(i),
            }
        }
        let size = found[members[0]].size;
        let mut by_edges: HashMap<hash::Digest, Vec<usize>> = HashMap::new();
        for &i in &uniq {
            if let Ok(d) = hash::edges(&found[i].path, size) {
                by_edges.entry(d).or_default().push(i);
            }
        }
        progress.done.fetch_add(members.len() as u64, Ordering::Relaxed);
        for cand in by_edges.into_values().filter(|v| v.len() > 1) {
            let mut by_full: HashMap<hash::Digest, Vec<usize>> = HashMap::new();
            for &i in &cand {
                if let Ok(d) = hash::file(&found[i].path, Some(progress)) {
                    by_full.entry(d).or_default().push(i);
                }
            }
            for (d, same) in by_full.into_iter().filter(|(_, v)| v.len() > 1) {
                let copies: Vec<Copy> = same
                    .iter()
                    .map(|&i| Copy { path: found[i].path.clone(), modified: found[i].mtime, in_project: found[i].in_project, work: looks_like_work(&found[i].path, &roots[found[i].root]) })
                    .collect();
                let keep = choose_keep(&copies);
                groups.lock().unwrap_or_else(|e| e.into_inner()).push(Group { size, sha256: hash::hex(&d), keep, copies });
            }
        }
    });
    rep.groups = groups.into_inner().unwrap_or_else(|e| e.into_inner());
    rep.groups.sort_by(|a, b| (b.size * (b.copies.len() as u64 - 1)).cmp(&(a.size * (a.copies.len() as u64 - 1))));
    rep.cancelled = progress.cancelled();
    rep.ms = t.elapsed().as_millis() as u64;
    rep
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn copy(p: &str, modified: u64) -> Copy {
        Copy { path: PathBuf::from(p), modified, in_project: false, work: false }
    }

    #[test]
    fn keeps_the_organised_copy() {
        let c = [copy(r"Z:\Downloads\IMG_1 (1).jpg", 10), copy(r"Z:\Photos\Delhi\2023\IMG_1.jpg", 20), copy(r"Z:\sd card\DCIM\IMG_1.jpg", 5)];
        assert_eq!(choose_keep(&c), 1, "named folder beats Downloads and an SD card dump");
        let c = [copy(r"Z:\Photos\a.jpg", 20), copy(r"Z:\Photos\b.jpg", 10)];
        assert_eq!(choose_keep(&c), 1, "older Date modified stays when nothing else differs");
        let mut p = copy(r"Z:\Edits\guitar\source\clip.mp4", 50);
        p.in_project = true;
        p.work = looks_like_work(&p.path, Path::new(r"Z:\"));
        assert!(p.work);
        let c = [copy(r"Z:\Videos\clip.mp4", 1), p];
        assert_eq!(choose_keep(&c), 1, "the copy an editing project uses stays");
    }

    #[test]
    fn finds_real_copies_only() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(r"target\test-fixtures\oco-dupes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let w = |rel: &str, data: &[u8]| {
            let p = base.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, data).unwrap();
        };
        let video: Vec<u8> = (0..300_000u32).map(|i| (i % 253) as u8).collect();
        let mut almost = video.clone();
        almost[150_000] ^= 0xFF; // same size, same ends
        w(r"Photos\Delhi\nani making chicken.mp4", &video);
        w(r"Downloads\VID20240501.mp4", &video);
        w(r"Downloads\other.mp4", &almost);
        w(r"code\app\package.json", b"{}");
        w(r"code\app\assets\nani.mp4", &video); // inside a code project: not searched
        w(r"Downloads\.hidden\x.mp4", &video); // dot folder: not searched
        w(r"Downloads\server.pem", &video); // never offered
        fs::hard_link(base.join(r"Photos\Delhi\nani making chicken.mp4"), base.join(r"Photos\link.mp4")).unwrap();

        let open = Protected::from_lists(&[], &[], Path::new(r"C:\Users\nobody"), Path::new(r"C:\Users"));
        let p = Progress::default();
        let rep = scan_with(&[base.clone()], 1000, &open, &p, std::time::Instant::now());
        assert_eq!(rep.groups.len(), 1, "{:#?}", rep.groups);
        let g = &rep.groups[0];
        assert_eq!(g.copies.len(), 2, "the hard link is the same file, the almost-copy differs: {:#?}", g.copies);
        let keep = &g.copies[g.keep].path;
        assert!(!keep.to_string_lossy().contains("Downloads"), "{keep:?}");
        let items = rep.items();
        assert_eq!(items.len(), 1);
        assert!(items[0].path.ends_with(r"Downloads\VID20240501.mp4"));
        assert!(items[0].ticked);
        assert_eq!(rep.extra_bytes(), video.len() as u64);

        // Protected folders are not searched.
        let guard = Protected::from_lists(&[&base.join("Downloads")], &[], Path::new(r"C:\Users\nobody"), Path::new(r"C:\Users"));
        let rep = scan_with(&[base.clone()], 1000, &guard, &Progress::default(), std::time::Instant::now());
        assert!(rep.groups.is_empty());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn locations_stay_short() {
        assert_eq!(location(Path::new(r"C:\Users\ashu2\Music\manju\narad-cover\Imported\a.mp3")), "C:\\\u{2026}\\narad-cover\\Imported\\a.mp3");
        assert_eq!(location(Path::new(r"Z:\Downloads\a.pdf")), r"Z:\Downloads\a.pdf");
        assert_eq!(location(Path::new(r"Z:\a.pdf")), r"Z:\a.pdf");
    }
}
