//! Downloads tidy: what in your Downloads folders has done its job.
//!
//! - Old installers (.exe, .msi, .msix, .apk...): the newest version of each
//!   app is kept by default, older versions are ticked once 30 days old.
//! - Zips already unzipped: every entry is in the folder next to it with the
//!   same size (checked again before removal).
//! - "name (1).ext" repeats that are byte-for-byte the same as "name.ext".
//! - Empty folders.
//! - Files named after sites known for cracked software: flagged with a
//!   warning, never ticked.
//! Anything changed in the last 30 days is never ticked.

use super::{fsx, hash, Env, Item, Progress, Tier, Verify, DAY, RECENT_DAYS};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const INSTALLER: &[&str] = &["exe", "msi", "msix", "msixbundle", "appx", "appxbundle", "apk", "xapk", "apks"];
const DISK_IMAGE: &[&str] = &["iso", "img"];
const MAX_DEPTH: usize = 6;

/// Your Downloads folder (wherever Windows says it is) and `X:\Downloads`
/// on every fixed drive. `OCO_DOWNLOADS_ROOTS` (`;`-separated) replaces them.
pub fn roots(env: &Env) -> Vec<PathBuf> {
    if let Ok(v) = std::env::var("OCO_DOWNLOADS_ROOTS") {
        return v.split(';').map(PathBuf::from).filter(|p| p.is_absolute()).collect();
    }
    let shell = super::safety::reg_string(
        windows_sys::Win32::System::Registry::HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders",
        "{374DE290-123F-4565-9164-39C4925E467B}",
        0,
    )
    .map(PathBuf::from)
    .filter(|p| p.is_absolute());
    let mut v = vec![shell.unwrap_or_else(|| env.home.join("Downloads"))];
    for d in &env.drives {
        let dl = d.join("Downloads");
        if dl.is_dir() && !v.iter().any(|x| super::norm(x) == super::norm(&dl)) {
            v.push(dl);
        }
    }
    v.retain(|p| p.is_dir());
    v
}

fn ext(name: &str) -> String {
    name.rsplit_once('.').map_or(String::new(), |(_, e)| e.to_lowercase())
}

/// "Brave-Browser-Setup-v1.62.153-x64.exe" -> "brave browser": the app an
/// installer belongs to, without versions, architectures and "setup".
pub fn app_name(file: &str) -> String {
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s).to_lowercase();
    const NOISE: &[&str] = &[
        "setup", "installer", "install", "x64", "x86", "amd64", "arm64", "win64", "win32", "win", "windows", "64bit", "32bit", "64", "32", "full", "offline",
        "online", "latest", "release", "stable", "user", "system", "en", "us", "portable",
    ];
    stem.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .filter(|t| !NOISE.contains(t))
        .filter(|t| !t.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .filter(|t| !(t.len() > 1 && t.starts_with('v') && t[1..].chars().all(|c| c.is_ascii_digit())))
        .collect::<Vec<_>>()
        .join(" ")
}

/// "photo (2).jpg" -> Some("photo.jpg").
pub fn original_name(name: &str) -> Option<String> {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) => (s, format!(".{e}")),
        None => (name, String::new()),
    };
    let open = stem.rfind(" (")?;
    let inner = stem.get(open + 2..stem.len().checked_sub(1)?)?;
    (stem.ends_with(')') && !inner.is_empty() && inner.chars().all(|c| c.is_ascii_digit())).then(|| format!("{}{ext}", &stem[..open]))
}

/// Named after a site known for cracked software, or a crack tool.
pub fn looks_pirated(name: &str) -> bool {
    let n = name.to_lowercase();
    const SITES: &[&str] = &["getintopc", "igetintopc", "filecr", "karanpc", "sadeempc", "crackingpatching", "kmspico", "kmsauto", "softprober", "haxnode"];
    if SITES.iter().any(|s| n.contains(s)) {
        return true;
    }
    n.split(|c: char| !c.is_alphanumeric()).any(|t| ["crack", "cracked", "keygen", "activator"].contains(&t))
}

struct File {
    path: PathBuf,
    e: fsx::Entry,
}

fn walk(dir: &Path, depth: usize, files: &mut Vec<File>, dirs: &mut Vec<PathBuf>, progress: &Progress) {
    if progress.cancelled() {
        return;
    }
    let Ok(entries) = fsx::list(dir) else { return };
    for e in entries {
        if e.is_link() || e.is_placeholder() {
            continue;
        }
        let path = dir.join(&e.name);
        if e.is_dir() {
            if e.lower() == ".git" || depth >= MAX_DEPTH {
                continue;
            }
            dirs.push(path.clone());
            walk(&path, depth + 1, files, dirs, progress);
        } else {
            progress.add_file(e.size);
            files.push(File { path, e });
        }
    }
}

fn base_item(f: &File, tier: Tier, group: &str, why: String, ticked: bool, verify: Verify) -> Item {
    Item {
        path: f.path.clone(),
        is_dir: false,
        bytes: f.e.size,
        files: 1,
        modified: f.e.mtime,
        tier,
        group: group.into(),
        label: f.e.name.clone(),
        why,
        ticked,
        verify,
        admin: false,
        info_only: false,
    }
}

pub fn scan_roots(roots: &[PathBuf], now: u64, progress: &Progress) -> Vec<Item> {
    let mut out = Vec::new();
    for root in roots {
        progress.set_phase(format!("Looking through {}\u{2026}", root.display()));
        let (mut files, mut dirs) = (Vec::new(), Vec::new());
        walk(root, 0, &mut files, &mut dirs, progress);
        let old = |f: &File| now.saturating_sub(f.e.mtime) / DAY >= RECENT_DAYS;
        let mut taken = std::collections::HashSet::new();

        // Files named after crack sites (or inside a folder named so): warn, never tick.
        for f in &files {
            let rel = f.path.strip_prefix(root).unwrap_or(&f.path).to_string_lossy().to_string();
            if looks_pirated(&rel) {
                taken.insert(f.path.clone());
                out.push(base_item(
                    f,
                    Tier::Yours,
                    "Files from cracked-software sites",
                    "Its name points to a site or tool for cracked software. Such files often carry malware: scan it with Microsoft Defender, or remove it.".into(),
                    false,
                    Verify::Unchanged,
                ));
            }
        }

        // Installers: newest version of each app stays unticked. An .exe next
        // to its .dll files is an unpacked or portable app, not an installer.
        let mut dll_dirs: HashMap<PathBuf, usize> = HashMap::new();
        for f in files.iter().filter(|f| ext(&f.e.name) == "dll") {
            *dll_dirs.entry(f.path.parent().map(Path::to_path_buf).unwrap_or_default()).or_default() += 1;
        }
        let portable = |f: &File| ext(&f.e.name) == "exe" && f.path.parent().and_then(|d| dll_dirs.get(d)).is_some_and(|n| *n >= 2);
        let mut apps: HashMap<(PathBuf, String), Vec<&File>> = HashMap::new();
        for f in files.iter().filter(|f| INSTALLER.contains(&ext(&f.e.name).as_str()) && !taken.contains(&f.path) && !portable(f)) {
            let key = (f.path.parent().map(Path::to_path_buf).unwrap_or_default(), app_name(&f.e.name));
            apps.entry(key).or_default().push(f);
        }
        for ((_, app), mut list) in apps {
            list.sort_by(|a, b| b.e.mtime.cmp(&a.e.mtime));
            let n = list.len();
            for (i, f) in list.into_iter().enumerate() {
                let newest = i == 0 && n > 1;
                let why = if newest {
                    format!("The newest of {n} {} installers here. Kept unticked in case you reinstall; the maker's site has it too.", if app.is_empty() { "app".to_string() } else { app.clone() })
                } else if n > 1 {
                    "An older version of an installer you have a newer copy of. Download it again from the maker if you ever need it.".into()
                } else {
                    format!("An installer from {}. The app is set up already, or you can download it again from the maker.", super::ago(f.e.mtime, now))
                };
                taken.insert(f.path.clone());
                out.push(base_item(f, Tier::Rebuildable, "Old installers", why, !newest && old(f), Verify::Unchanged));
            }
        }
        for f in files.iter().filter(|f| DISK_IMAGE.contains(&ext(&f.e.name).as_str())) {
            if !taken.insert(f.path.clone()) {
                continue;
            }
            out.push(base_item(f, Tier::Yours, "Disk images", "A disk image (.iso). Often an operating system or app installer you can download again; only you know if you still need it.".into(), false, Verify::Unchanged));
        }

        // Zips already unzipped.
        progress.set_phase(format!("Checking which zips in {} are already unzipped\u{2026}", root.display()));
        for f in files.iter().filter(|f| ext(&f.e.name) == "zip") {
            if taken.contains(&f.path) {
                continue;
            }
            if let Some(folder) = super::zip::unzipped_into(&f.path) {
                taken.insert(f.path.clone());
                out.push(base_item(
                    f,
                    Tier::Safe,
                    "Zips you already unzipped",
                    format!("Every file in it is already in {} with the same size.", folder.display()),
                    old(f),
                    Verify::Unzipped,
                ));
            }
        }

        // "name (1).ext" that is the same as "name.ext".
        progress.set_phase(format!("Comparing repeated downloads in {}\u{2026}", root.display()));
        for f in &files {
            if taken.contains(&f.path) {
                continue;
            }
            let Some(orig) = original_name(&f.e.name) else { continue };
            let Some(dir) = f.path.parent() else { continue };
            let original = dir.join(&orig);
            let same = fsx::stat(&original).is_some_and(|(size, _, d)| !d && size == f.e.size) && hash::same_bytes(&f.path, &original).unwrap_or(false);
            if same && !super::safety::is_secret(&f.e.name) {
                taken.insert(f.path.clone());
                out.push(base_item(f, Tier::Safe, "Downloaded twice", format!("Byte-for-byte the same as {orig} next to it, which stays."), old(f), Verify::SameAs { keep: original.to_string_lossy().to_string() }));
            }
        }

        // Empty folders (deepest first, so a folder of empty folders shows once).
        let mut empties: Vec<PathBuf> = dirs.into_iter().filter(|d| super::remove::is_empty_tree(d)).collect();
        empties.sort_by_key(|d| d.components().count());
        let mut shown: Vec<PathBuf> = Vec::new();
        for d in empties {
            if shown.iter().any(|s| d.starts_with(s)) {
                continue;
            }
            let mtime = fsx::stat(&d).map_or(0, |s| s.1);
            shown.push(d.clone());
            out.push(Item {
                label: d.file_name().map_or(String::new(), |n| n.to_string_lossy().to_string()),
                path: d,
                is_dir: true,
                bytes: 0,
                files: 0,
                modified: mtime,
                tier: Tier::Safe,
                group: "Empty folders".into(),
                why: "An empty folder (or one with only empty folders inside).".into(),
                ticked: true,
                verify: Verify::Empty,
                admin: false,
                info_only: false,
            });
        }
    }
    let protected = super::safety::Protected::current();
    out.retain(|i| protected.reason(&i.path, i.is_dir).is_none());
    super::leftovers::finish(out)
}

pub fn scan(progress: &Progress) -> Vec<Item> {
    let env = Env::current();
    scan_roots(&roots(&env), env.now, progress)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn names() {
        assert_eq!(app_name("Brave-Browser-Setup-v1.62.153-x64.exe"), "brave browser");
        assert_eq!(app_name("BraveBrowserSetup.exe"), "bravebrowsersetup");
        assert_eq!(app_name("python-3.12.1-amd64.exe"), "python");
        assert_eq!(app_name("python-3.11.0-amd64.exe"), "python");
        assert_eq!(app_name("VSCodeUserSetup-x64-1.85.1.exe"), "vscodeusersetup");
        assert_eq!(original_name("photo (2).jpg").as_deref(), Some("photo.jpg"));
        assert_eq!(original_name("report (final).pdf"), None);
        assert_eq!(original_name("notes (1)").as_deref(), Some("notes"));
        assert_eq!(original_name("plain.txt"), None);
        assert!(looks_pirated("Adobe_Photoshop_2024_www.getintopc.com.zip"));
        assert!(looks_pirated("Office Activator.exe"));
        assert!(!looks_pirated("crackle-sounds.mp3"));
        assert!(!looks_pirated("setup.exe"));
    }

    #[test]
    fn tidies_a_downloads_folder() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(r"target\test-fixtures\oco-dl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let dl = base.join("Downloads");
        let w = |rel: &str, data: &[u8]| {
            let p = dl.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, data).unwrap();
        };
        w("python-3.11.0-amd64.exe", b"old");
        w("python-3.12.1-amd64.exe", b"newer");
        w("photo.jpg", b"pic");
        w("photo (1).jpg", b"pic");
        w("notes (1).txt", b"different");
        w("notes.txt", b"original");
        super::super::zip::write_stored(&dl.join("pack.zip"), &[("a.txt", b"aa")]);
        w(r"pack\a.txt", b"aa");
        super::super::zip::write_stored(&dl.join("half.zip"), &[("a.txt", b"aa"), ("b.txt", b"bb")]);
        w(r"half\a.txt", b"aa");
        fs::create_dir_all(dl.join(r"empty\inside")).unwrap();
        w("Photoshop_www.getintopc.com.zip", b"zz");
        // Make the older installer 100 days old without waiting.
        let then = std::time::SystemTime::now() - std::time::Duration::from_secs(100 * DAY);
        fs::File::options().write(true).open(dl.join("python-3.11.0-amd64.exe")).unwrap().set_modified(then).unwrap();
        let now = crate::util::unix_now();

        let items = scan_roots(&[dl.clone()], now, &Progress::default());
        let find = |name: &str| items.iter().find(|i| i.label == name);
        let old_py = find("python-3.11.0-amd64.exe").expect("old installer listed");
        let new_py = find("python-3.12.1-amd64.exe").expect("new installer listed");
        assert!(!new_py.ticked, "newest version stays unticked");
        assert!(old_py.ticked, "older version, 60 days on");
        assert!(find("photo (1).jpg").is_some_and(|i| i.tier == Tier::Safe));
        assert!(find("notes (1).txt").is_none(), "different content is not a repeat");
        assert!(find("pack.zip").is_some_and(|i| i.verify == Verify::Unzipped));
        assert!(find("half.zip").is_none(), "half-unzipped zips stay");
        assert!(find("empty").is_some_and(|i| i.is_dir));
        assert!(find("inside").is_none(), "shown once, as the outer folder");
        let pirate = find("Photoshop_www.getintopc.com.zip").unwrap();
        assert!(!pirate.ticked && pirate.tier == Tier::Yours);
        assert!(find("photo.jpg").is_none() && find("notes.txt").is_none());
        let _ = fs::remove_dir_all(&base);
    }
}
