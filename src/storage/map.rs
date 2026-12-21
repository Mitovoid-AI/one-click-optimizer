//! Storage map: where the space on each drive goes. Read-only.
//!
//! Every fixed drive is walked once (links are not followed, cloud
//! placeholders are not counted). The result keeps folder sizes three levels
//! deep, the biggest files, space by file type and how much hasn't changed in
//! 6 or 12 months.

use super::{fsx, Progress, DAY};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Folder levels kept below a drive root.
const LEVELS: usize = 3;
/// Children kept per level (the rest still count in the totals).
const KEEP: [usize; LEVELS] = [12, 6, 4];
const BIGGEST: usize = 25;
const THREADS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Videos,
    Images,
    Audio,
    Documents,
    Archives,
    Installers,
    DiskImages,
    Code,
    Programs,
    System,
    Other,
}

pub const KINDS: [FileKind; 11] = [
    FileKind::Videos,
    FileKind::Images,
    FileKind::Audio,
    FileKind::Documents,
    FileKind::Archives,
    FileKind::Installers,
    FileKind::DiskImages,
    FileKind::Code,
    FileKind::Programs,
    FileKind::System,
    FileKind::Other,
];

impl FileKind {
    pub fn label(self) -> &'static str {
        match self {
            FileKind::Videos => "Videos",
            FileKind::Images => "Pictures",
            FileKind::Audio => "Music & audio",
            FileKind::Documents => "Documents",
            FileKind::Archives => "Zips & archives",
            FileKind::Installers => "Installers",
            FileKind::DiskImages => "Disk images & virtual disks",
            FileKind::Code => "Code & data",
            FileKind::Programs => "Programs & libraries",
            FileKind::System => "Windows system files",
            FileKind::Other => "Everything else",
        }
    }
}

pub fn kind_of(name: &str) -> FileKind {
    let n = name.to_lowercase();
    if ["pagefile.sys", "hiberfil.sys", "swapfile.sys", "dumpstack.log.tmp"].contains(&n.as_str()) {
        return FileKind::System;
    }
    let ext = n.rsplit_once('.').map_or("", |(_, e)| e);
    match ext {
        "mp4" | "mkv" | "mov" | "avi" | "wmv" | "webm" | "m4v" | "flv" | "3gp" | "mts" | "m2ts" | "ts" | "vob" => FileKind::Videos,
        "jpg" | "jpeg" | "png" | "gif" | "heic" | "heif" | "webp" | "bmp" | "tif" | "tiff" | "raw" | "cr2" | "nef" | "arw" | "dng" | "psd" | "svg" => FileKind::Images,
        "mp3" | "wav" | "flac" | "aac" | "m4a" | "ogg" | "opus" | "wma" | "aiff" => FileKind::Audio,
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp" | "txt" | "rtf" | "epub" | "md" | "csv" => FileKind::Documents,
        "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "cab" => FileKind::Archives,
        "exe" | "msi" | "msix" | "msixbundle" | "appx" | "appxbundle" | "apk" | "xapk" | "apks" | "aab" => {
            // Programs inside Program Files are not "installers"; the walker
            // decides by folder. Here: a lone .exe counts as an installer.
            FileKind::Installers
        }
        "iso" | "img" | "vhd" | "vhdx" | "vmdk" | "vdi" | "qcow2" | "wim" | "esd" => FileKind::DiskImages,
        "py" | "js" | "jsx" | "tsx" | "rs" | "java" | "kt" | "c" | "cpp" | "h" | "cs" | "go" | "json" | "xml" | "yaml" | "yml" | "sql" | "db" | "sqlite" | "parquet" | "npy" | "pt" | "pth" | "safetensors" | "onnx" | "ckpt" | "bin" | "gguf" | "h5" | "pkl" => FileKind::Code,
        "dll" | "sys" | "pyd" | "so" | "lib" | "jar" | "node" | "pdb" | "ocx" | "mui" => FileKind::Programs,
        _ => FileKind::Other,
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct FolderNode {
    pub path: PathBuf,
    pub bytes: u64,
    pub files: u64,
    /// Newest modified time inside (Unix seconds).
    pub newest: u64,
    pub children: Vec<FolderNode>,
}

#[derive(Clone, Debug, Serialize)]
pub struct FileRow {
    pub path: PathBuf,
    pub bytes: u64,
    pub modified: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct TypeRow {
    pub kind: FileKind,
    pub bytes: u64,
    pub files: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct DriveMap {
    pub root: PathBuf,
    pub total: u64,
    pub free: u64,
    /// Size of every file found (can differ from "used": compression,
    /// folders Windows won't let anyone read).
    pub scanned: u64,
    pub files: u64,
    pub folders: Vec<FolderNode>,
    pub biggest: Vec<FileRow>,
    pub types: Vec<TypeRow>,
    pub untouched_6m: u64,
    pub untouched_12m: u64,
    /// Folders that couldn't be read (Windows-only or another user's).
    pub unreadable: u64,
    /// Cloud files not on this PC (not counted).
    pub placeholders: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct MapReport {
    pub drives: Vec<DriveMap>,
    pub ms: u64,
    pub cancelled: bool,
}

#[derive(Default)]
struct Acc {
    types: [(u64, u64); 11],
    biggest: Vec<FileRow>,
    old6: u64,
    old12: u64,
    unreadable: u64,
    placeholders: u64,
}

impl Acc {
    fn merge(&mut self, o: Acc) {
        for (a, b) in self.types.iter_mut().zip(o.types) {
            a.0 += b.0;
            a.1 += b.1;
        }
        self.biggest.extend(o.biggest);
        trim_biggest(&mut self.biggest);
        self.old6 += o.old6;
        self.old12 += o.old12;
        self.unreadable += o.unreadable;
        self.placeholders += o.placeholders;
    }
}

fn trim_biggest(v: &mut Vec<FileRow>) {
    v.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    v.truncate(BIGGEST);
}

struct Walk<'a> {
    progress: &'a Progress,
    now: u64,
}

impl Walk<'_> {
    fn file(&self, acc: &mut Acc, dir: &Path, e: &fsx::Entry) {
        let kind = kind_of(&e.name);
        let i = KINDS.iter().position(|k| *k == kind).unwrap_or(10);
        acc.types[i].0 += e.size;
        acc.types[i].1 += 1;
        let age = self.now.saturating_sub(e.mtime) / DAY;
        if age >= 182 {
            acc.old6 += e.size;
        }
        if age >= 365 {
            acc.old12 += e.size;
        }
        let floor = if acc.biggest.len() >= BIGGEST * 2 { acc.biggest.iter().map(|f| f.bytes).min().unwrap_or(0) } else { 0 };
        if e.size > floor && e.size >= 1 << 20 {
            acc.biggest.push(FileRow { path: dir.join(&e.name), bytes: e.size, modified: e.mtime });
            if acc.biggest.len() > BIGGEST * 4 {
                trim_biggest(&mut acc.biggest);
            }
        }
        self.progress.add_file(e.size);
    }

    /// Totals of everything under `dir` (deeper than the kept levels).
    /// Sub-folders become jobs of their own while threads are idle.
    fn total(&self, acc: &mut Acc, pool: &Pool, job: usize, dir: &Path, level: usize) -> (u64, u64, u64) {
        let mut t = (0u64, 0u64, 0u64);
        if self.progress.cancelled() {
            return t;
        }
        let Ok(entries) = fsx::list(dir) else {
            acc.unreadable += 1;
            return t;
        };
        for e in &entries {
            if e.is_link() {
                continue;
            }
            if e.is_dir() {
                let path = dir.join(&e.name);
                if pool.hungry() {
                    pool.push(job, level + 1, path);
                } else {
                    let c = self.total(acc, pool, job, &path, level + 1);
                    t.0 += c.0;
                    t.1 += c.1;
                    t.2 = t.2.max(c.2);
                }
            } else if e.is_placeholder() {
                acc.placeholders += 1;
            } else {
                t.0 += e.size;
                t.1 += 1;
                t.2 = t.2.max(e.mtime);
                self.file(acc, dir, e);
            }
        }
        t
    }

    /// One job: a folder's own files, plus everything below it that isn't
    /// a job of its own. Folders down to `LEVELS` are always jobs, so the
    /// kept tree is put together from job results.
    fn job(&self, acc: &mut Acc, pool: &Pool, job: &Job) -> FolderNode {
        let mut node = FolderNode { path: job.path.clone(), ..Default::default() };
        if self.progress.cancelled() {
            return node;
        }
        if job.level <= 2 {
            self.progress.set_phase(format!("Reading {}", job.path.display()));
        }
        if job.level > LEVELS {
            let (b, f, n) = self.total(acc, pool, job.id, &job.path, job.level);
            node.bytes = b;
            node.files = f;
            node.newest = n;
            return node;
        }
        let Ok(entries) = fsx::list(&job.path) else {
            acc.unreadable += 1;
            return node;
        };
        for e in &entries {
            if e.is_link() {
                continue;
            }
            if e.is_dir() {
                pool.push(job.id, job.level + 1, job.path.join(&e.name));
            } else if e.is_placeholder() {
                acc.placeholders += 1;
            } else {
                node.bytes += e.size;
                node.files += 1;
                node.newest = node.newest.max(e.mtime);
                self.file(acc, &job.path, e);
            }
        }
        node
    }
}

/// A folder to size. `parent` is the job it adds up into (`ROOT` for the
/// drive's top-level folders).
struct Job {
    id: usize,
    parent: usize,
    level: usize,
    path: PathBuf,
}

const ROOT: usize = usize::MAX;

#[derive(Default)]
struct Queue {
    jobs: std::collections::VecDeque<Job>,
    busy: usize,
    next: usize,
}

/// Folders waiting to be sized, shared by the threads. Big folders split
/// into jobs while some thread has nothing to do, so one huge folder
/// (C:\Users) doesn't leave the others idle.
#[derive(Default)]
struct Pool {
    q: std::sync::Mutex<Queue>,
    cv: std::sync::Condvar,
    waiting: std::sync::atomic::AtomicUsize,
}

impl Pool {
    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.q.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn hungry(&self) -> bool {
        self.waiting.load(std::sync::atomic::Ordering::Relaxed) < THREADS
    }

    fn push(&self, parent: usize, level: usize, path: PathBuf) {
        let mut q = self.lock();
        let id = q.next;
        q.next += 1;
        q.jobs.push_back(Job { id, parent, level, path });
        self.waiting.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        drop(q);
        self.cv.notify_one();
    }

    /// The next job, or `None` once the queue is empty and nobody can add more.
    fn take(&self) -> Option<Job> {
        let mut q = self.lock();
        loop {
            if let Some(j) = q.jobs.pop_front() {
                q.busy += 1;
                self.waiting.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                return Some(j);
            }
            if q.busy == 0 {
                drop(q);
                self.cv.notify_all();
                return None;
            }
            q = self.cv.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn finished(&self) {
        let mut q = self.lock();
        q.busy -= 1;
        let idle = q.busy == 0 && q.jobs.is_empty();
        drop(q);
        if idle {
            self.cv.notify_all();
        }
    }
}

/// Maps one drive (or any folder treated as one).
pub fn scan_drive(root: &Path, progress: &Progress, now: u64) -> DriveMap {
    let (total, free) = fsx::disk_space(root).unwrap_or((0, 0));
    let mut map = DriveMap { root: root.to_path_buf(), total, free, ..Default::default() };
    let walk = Walk { progress, now };
    let mut acc = Acc::default();
    let entries = fsx::list(root).unwrap_or_default();
    let mut tops = Vec::new();
    for e in &entries {
        if e.is_link() {
            continue;
        }
        if e.is_dir() {
            tops.push(root.join(&e.name));
        } else if e.is_placeholder() {
            acc.placeholders += 1;
        } else {
            map.scanned += e.size;
            map.files += 1;
            walk.file(&mut acc, root, e);
            if e.size >= 64 << 20 {
                // Big files at the drive root (pagefile.sys...) show as rows too.
                map.folders.push(FolderNode { path: root.join(&e.name), bytes: e.size, files: 1, newest: e.mtime, children: Vec::new() });
            }
        }
    }
    let pool = Pool::default();
    for top in tops {
        pool.push(ROOT, 1, top);
    }
    let done: Vec<(usize, usize, usize, FolderNode)> = std::thread::scope(|sc| {
        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                sc.spawn(|| {
                    let mut a = Acc::default();
                    let mut mine = Vec::new();
                    while let Some(job) = pool.take() {
                        let node = walk.job(&mut a, &pool, &job);
                        mine.push((job.id, job.parent, job.level, node));
                        pool.finished();
                    }
                    (mine, a)
                })
            })
            .collect();
        let mut all = Vec::new();
        for h in handles {
            // A thread that panicked loses its part; the map is still shown.
            if let Ok((mine, a)) = h.join() {
                all.extend(mine);
                acc.merge(a);
            }
        }
        all
    });
    // Jobs add up into their parents; a child always has a later id than its parent.
    let mut rows: Vec<Option<(usize, usize, FolderNode)>> = Vec::new();
    for (id, parent, level, node) in done {
        if rows.len() <= id {
            rows.resize_with(id + 1, || None);
        }
        rows[id] = Some((parent, level, node));
    }
    for id in (0..rows.len()).rev() {
        let Some((parent, level, mut node)) = rows[id].take() else { continue };
        if level < LEVELS {
            node.children.sort_by(|a, b| b.bytes.cmp(&a.bytes));
            node.children.truncate(KEEP[level]);
        }
        if parent == ROOT {
            map.scanned += node.bytes;
            map.files += node.files;
            if node.bytes > 0 {
                map.folders.push(node);
            }
            continue;
        }
        let Some((_, _, p)) = rows.get_mut(parent).and_then(Option::as_mut) else { continue };
        p.bytes += node.bytes;
        p.files += node.files;
        p.newest = p.newest.max(node.newest);
        if level <= LEVELS && node.bytes > 0 {
            p.children.push(node);
        }
    }
    map.folders.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    trim_biggest(&mut acc.biggest);
    map.biggest = acc.biggest;
    map.types = KINDS.iter().zip(acc.types).filter(|(_, (b, _))| *b > 0).map(|(k, (bytes, files))| TypeRow { kind: *k, bytes, files }).collect();
    map.types.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    map.untouched_6m = acc.old6;
    map.untouched_12m = acc.old12;
    map.unreadable = acc.unreadable;
    map.placeholders = acc.placeholders;
    map
}

/// Maps `roots` (every fixed drive when empty).
pub fn scan(roots: &[PathBuf], progress: &Progress) -> MapReport {
    let t = Instant::now();
    let roots = if roots.is_empty() { fsx::fixed_drives() } else { roots.to_vec() };
    let now = crate::util::unix_now();
    let mut rep = MapReport::default();
    for r in roots {
        if progress.cancelled() {
            break;
        }
        rep.drives.push(scan_drive(&r, progress, now));
    }
    rep.cancelled = progress.cancelled();
    rep.ms = t.elapsed().as_millis() as u64;
    rep
}

/// Plain words for well-known folders and files.
pub fn explain(path: &Path) -> &'static str {
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    match name.as_str() {
        "windows" => "Windows itself",
        "winsxs" => "Windows components and old updates (Disk Cleanup trims it; never delete by hand)",
        "program files" | "program files (x86)" => "Installed programs",
        "programdata" => "Data shared by installed programs",
        "users" => "Everyone's personal folders",
        "appdata" => "Settings and caches of your apps",
        "local" | "roaming" => "App data",
        "pagefile.sys" => "Windows' swap file (used when memory is full)",
        "hiberfil.sys" => "Saved memory for hibernate and fast startup",
        "swapfile.sys" => "Swap file for Store apps",
        "$recycle.bin" => "Recycle Bin (empty it on the Junk files page)",
        "system volume information" => "Restore points and drive information",
        "node_modules" => "JavaScript packages (see Developer junk)",
        "downloads" => "Your downloads (see the Downloads tab)",
        "onedrive" => "Files synced with OneDrive",
        ".cache" => "Caches of developer and AI tools (see Leftovers)",
        "huggingface" => "AI models downloaded by Hugging Face tools",
        ".conda" | "anaconda3" | "miniconda3" | "miniforge3" => "Python (conda) environments",
        ".gradle" => "Gradle builds and downloads",
        ".android" | "android" => "Android SDK, emulators and caches",
        "docker" | "docker desktop" => "Docker images and containers",
        "packages" => "App packages",
        "temp" | "tmp" => "Temporary files (see Junk files)",
        super::remove::QUARANTINE_LOWER => "Files OneClick Optimizer set aside (deleted for good after 30 days)",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn kinds() {
        assert_eq!(kind_of("Trip.MP4"), FileKind::Videos);
        assert_eq!(kind_of("setup.exe"), FileKind::Installers);
        assert_eq!(kind_of("pagefile.sys"), FileKind::System);
        assert_eq!(kind_of("model.safetensors"), FileKind::Code);
        assert_eq!(kind_of("README"), FileKind::Other);
    }

    #[test]
    fn maps_a_folder_without_changing_it() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(r"target\test-fixtures\oco-map-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let big = base.join(r"Videos\2024\trip.mp4");
        fs::create_dir_all(big.parent().unwrap()).unwrap();
        fs::write(&big, vec![0u8; 3 << 20]).unwrap();
        fs::create_dir_all(base.join(r"Docs\a\b\c\d")).unwrap();
        fs::write(base.join(r"Docs\a\b\c\d\deep.pdf"), vec![0u8; 2 << 20]).unwrap();
        fs::write(base.join("root.txt"), b"hello").unwrap();
        let before = fsx::tree_size(&base, None);

        let p = Progress::default();
        let m = scan_drive(&base, &p, crate::util::unix_now());
        assert_eq!(m.files, 3);
        assert_eq!(m.scanned, (3 << 20) + (2 << 20) + 5);
        assert_eq!(m.folders[0].path, base.join("Videos"));
        assert_eq!(m.folders[0].children[0].path, base.join(r"Videos\2024"));
        let docs = &m.folders[1];
        assert_eq!(docs.bytes, 2 << 20, "deep files still count at the top");
        assert_eq!(docs.children[0].children[0].children.len(), 0, "only three levels are kept");
        assert_eq!(m.biggest[0].path, big);
        assert_eq!(m.types[0].kind, FileKind::Videos);
        assert_eq!(p.get().0, 3);
        assert_eq!(fsx::tree_size(&base, None), before, "read-only");
        let _ = fs::remove_dir_all(&base);
    }
}
