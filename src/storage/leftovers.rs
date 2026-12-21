//! Leftovers: things nothing uses any more, or that download again on their
//! own. Read-only; each item says how it comes back.
//!
//! - Conda environments when conda itself isn't installed any more.
//! - AI model caches (Hugging Face, Whisper, PyTorch hub) by last download.
//! - Extensions of code editors that were uninstalled (settings are kept).
//! - Windows leftovers on the system drive: `$SysReset` and unpacked driver
//!   installers (admin). Windows.old and upgrade folders are only pointed to
//!   Windows' own clean-up.
//! - Empty or broken Git folders in your main folders (only `.git`, never
//!   your files).
//! - Batches in OneClick Optimizer's own quarantine folder.
//!
//! Package caches (Gradle versions, npx tools, pnpm stores) are on the
//! Developer junk page.

use super::{fsx, Env, Item, Progress, Tier, Verify, DAY, RECENT_DAYS};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Model caches downloaded more recently than this are not ticked.
pub const MODEL_DAYS: u64 = 60;

/// Where tools keep things on this PC, and what is installed.
#[derive(Clone, Debug)]
pub struct Places {
    pub hf_hub: PathBuf,
    pub conda_installed: bool,
    /// (editor name, its extensions folder, installed?)
    pub editors: Vec<(&'static str, PathBuf, bool)>,
    /// Driver package names Windows has installed (lower-case `x.inf`).
    pub installed_infs: HashSet<String>,
}

fn path_has(dirs: &[PathBuf], f: impl Fn(&Path) -> bool) -> bool {
    dirs.iter().any(|d| f(d))
}

impl Places {
    pub fn current(env: &Env) -> Places {
        let var = |v: &str| std::env::var_os(v).map(PathBuf::from).filter(|p| p.is_absolute());
        let hf_hub = var("HF_HUB_CACHE").or_else(|| var("HUGGINGFACE_HUB_CACHE")).or_else(|| var("HF_HOME").map(|h| h.join("hub"))).unwrap_or_else(|| env.home.join(r".cache\huggingface\hub"));
        let path: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
        let pf: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)", "ProgramData"].iter().filter_map(|v| var(v)).collect();
        let mut conda_roots = Vec::new();
        for base in [env.home.clone(), env.local.clone(), env.system_drive.join("tools")].into_iter().chain(pf.iter().cloned()) {
            for name in ["anaconda3", "miniconda3", "miniforge3", "mambaforge", "Anaconda3", "Miniconda3"] {
                conda_roots.push(base.join(name));
            }
        }
        let conda_installed = conda_roots.iter().any(|r| r.join(r"Scripts\conda.exe").is_file() || r.join(r"condabin\conda.bat").is_file())
            || path_has(&path, |d| d.join("conda.exe").is_file() || d.join("conda.bat").is_file());
        let prog = env.local.join("Programs");
        let installed = |exes: &[PathBuf], hint: &str| exes.iter().any(|e| e.is_file()) || path_has(&path, |d| d.to_string_lossy().to_lowercase().contains(hint));
        let pf0 = pf.first().cloned().unwrap_or_else(|| env.system_drive.join("Program Files"));
        let editors = vec![
            ("VS Code", env.home.join(r".vscode\extensions"), installed(&[prog.join(r"Microsoft VS Code\Code.exe"), pf0.join(r"Microsoft VS Code\Code.exe")], "microsoft vs code\\bin")),
            ("VS Code Insiders", env.home.join(r".vscode-insiders\extensions"), installed(&[prog.join(r"Microsoft VS Code Insiders\Code - Insiders.exe"), pf0.join(r"Microsoft VS Code Insiders\Code - Insiders.exe")], "vs code insiders\\bin")),
            ("Cursor", env.home.join(r".cursor\extensions"), installed(&[prog.join(r"cursor\Cursor.exe"), pf0.join(r"cursor\Cursor.exe")], "cursor\\resources")),
            ("Windsurf", env.home.join(r".windsurf\extensions"), installed(&[prog.join(r"Windsurf\Windsurf.exe"), pf0.join(r"Windsurf\Windsurf.exe")], "windsurf\\bin")),
            ("VSCodium", env.home.join(r".vscode-oss\extensions"), installed(&[prog.join(r"VSCodium\VSCodium.exe"), pf0.join(r"VSCodium\VSCodium.exe")], "vscodium\\bin")),
        ];
        let windir = var("SystemRoot").unwrap_or_else(|| env.system_drive.join("Windows"));
        let installed_infs = fsx::list(&windir.join(r"System32\DriverStore\FileRepository"))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|e| e.lower().split_once(".inf_").map(|(n, _)| format!("{n}.inf")))
            .collect();
        Places { hf_hub, conda_installed, editors, installed_infs }
    }
}

fn item(path: PathBuf, is_dir: bool, (files, bytes, newest): (u64, u64, u64), tier: Tier, group: &str, label: String, why: String, ticked: bool) -> Item {
    Item { path, is_dir, bytes, files, modified: newest, tier, group: group.into(), label, why, ticked, verify: if is_dir { Verify::Exists } else { Verify::Unchanged }, admin: false, info_only: false }
}

fn conda_envs(env: &Env, places: &Places, out: &mut Vec<Item>) {
    if places.conda_installed {
        return;
    }
    let mut dirs: Vec<PathBuf> = fsx::list(&env.home.join(r".conda\envs")).unwrap_or_default().into_iter().filter(|e| e.is_dir() && !e.is_link()).map(|e| env.home.join(r".conda\envs").join(e.name)).collect();
    if let Ok(txt) = std::fs::read_to_string(env.home.join(r".conda\environments.txt")) {
        dirs.extend(txt.lines().map(|l| PathBuf::from(l.trim())).filter(|p| p.is_absolute()));
    }
    let mut seen = HashSet::new();
    for d in dirs {
        if !seen.insert(super::norm(&d)) || !d.join("conda-meta").is_dir() || d.join("condabin").is_dir() {
            continue;
        }
        let size = fsx::tree_size(&d, None);
        let name = d.file_name().map_or(String::new(), |n| n.to_string_lossy().to_string());
        out.push(item(
            d,
            true,
            size,
            Tier::Rebuildable,
            "Conda environments (conda isn't installed)",
            format!("{name} (conda environment)"),
            "A Python environment made by conda, but conda itself isn't on this PC any more, so nothing manages it. Re-create it from its environment.yml if you need it again.".into(),
            false,
        ));
    }
}

fn model_caches(env: &Env, places: &Places, out: &mut Vec<Item>) {
    let group = "AI model caches";
    for e in fsx::list(&places.hf_hub).unwrap_or_default() {
        let n = e.lower();
        let kind = if n.starts_with("models--") {
            "model"
        } else if n.starts_with("datasets--") {
            "dataset"
        } else if n.starts_with("spaces--") {
            "space"
        } else {
            continue;
        };
        if !e.is_dir() || e.is_link() {
            continue;
        }
        let dir = places.hf_hub.join(&e.name);
        let size = fsx::tree_size(&dir, None);
        if size.1 < 1 << 20 {
            continue; // nothing worth a row
        }
        let name = e.name.splitn(2, "--").nth(1).unwrap_or(&e.name).replace("--", "/");
        let old = env.now.saturating_sub(size.2) / DAY >= MODEL_DAYS;
        out.push(item(
            dir,
            true,
            size,
            Tier::Rebuildable,
            group,
            format!("{name} (Hugging Face {kind})"),
            format!("Downloaded {}. Hugging Face tools download it again the next time a program asks for it.", super::ago(size.2, env.now)),
            old && size.1 > 0,
        ));
    }
    let cache = env.home.join(".cache");
    let mut files = Vec::new();
    for (dir, what) in [(cache.join("whisper"), "Whisper speech model"), (cache.join(r"torch\hub\checkpoints"), "PyTorch model weights")] {
        for e in fsx::list(&dir).unwrap_or_default() {
            if !e.is_dir() && !e.is_link() && e.size > 0 {
                files.push((dir.join(&e.name), e, what));
            }
        }
    }
    for (path, e, what) in files {
        let old = env.now.saturating_sub(e.mtime) / DAY >= MODEL_DAYS;
        out.push(item(path, false, (1, e.size, e.mtime), Tier::Rebuildable, group, format!("{} ({what})", e.name), format!("Downloaded {}. It downloads again the next time it's used.", super::ago(e.mtime, env.now)), old));
    }
    // Downloaded code of PyTorch hub models (folders next to "checkpoints").
    for e in fsx::list(&cache.join(r"torch\hub")).unwrap_or_default() {
        if e.is_dir() && !e.is_link() && e.lower() != "checkpoints" {
            let dir = cache.join(r"torch\hub").join(&e.name);
            let size = fsx::tree_size(&dir, None);
            let old = env.now.saturating_sub(size.2) / DAY >= MODEL_DAYS;
            out.push(item(dir, true, size, Tier::Rebuildable, group, format!("{} (PyTorch hub code)", e.name), "Model code PyTorch downloaded. It downloads again when needed.".into(), old));
        }
    }
}

fn editors(env: &Env, places: &Places, out: &mut Vec<Item>) {
    for (name, ext, installed) in &places.editors {
        if *installed || !ext.is_dir() {
            continue;
        }
        let size = fsx::tree_size(ext, None);
        if size.1 == 0 {
            continue;
        }
        let idle = env.now.saturating_sub(size.2) / DAY >= RECENT_DAYS;
        out.push(item(
            ext.clone(),
            true,
            size,
            Tier::Rebuildable,
            "Editors that were uninstalled",
            format!("{name} extensions"),
            format!("Extensions of {name}, which isn't installed any more. Your {name} settings are kept; reinstalling it downloads the extensions again."),
            idle,
        ));
    }
}

/// `.inf` driver packages under `dir` (a few levels deep): (total, installed).
fn count_infs(dir: &Path, installed: &HashSet<String>, depth: usize, acc: &mut (u64, u64)) {
    for e in fsx::list(dir).unwrap_or_default() {
        if e.is_dir() && !e.is_link() && depth > 0 {
            count_infs(&dir.join(&e.name), installed, depth - 1, acc);
        } else if e.lower().ends_with(".inf") {
            acc.0 += 1;
            if installed.contains(&e.lower()) {
                acc.1 += 1;
            }
        }
    }
}

fn system_leftovers(env: &Env, places: &Places, out: &mut Vec<Item>) {
    let root = &env.system_drive;
    let group = "Windows leftovers (needs admin)";
    let sysreset = root.join("$SysReset");
    if sysreset.is_dir() {
        let size = fsx::tree_size(&sysreset, None);
        let mut it = item(sysreset, true, size, Tier::Safe, group, "$SysReset".into(), "Logs and leftovers from a past \u{201C}Reset this PC\u{201D}. Windows doesn't need them.".into(), true);
        it.admin = true;
        out.push(it);
    }
    for name in ["DRIVER", "Drivers", "SWSetup", "AMD", "NVIDIA"] {
        let dir = root.join(name);
        if !dir.is_dir() || out.iter().any(|i| super::norm(&i.path) == super::norm(&dir)) {
            continue;
        }
        let size = fsx::tree_size(&dir, None);
        if size.1 < 1 << 20 {
            continue;
        }
        let mut infs = (0, 0);
        count_infs(&dir, &places.installed_infs, 5, &mut infs);
        let detail = if infs.0 > 0 { format!(" {} of its {} drivers are installed; Windows keeps its own copy of those.", infs.1, infs.0) } else { String::new() };
        let mut it = item(
            dir,
            true,
            size,
            Tier::Rebuildable,
            group,
            format!("{name} (unpacked driver installers)"),
            format!("Driver setup files your PC maker or a driver installer unpacked. They're only needed to reinstall a driver, and the maker's site has them.{detail}"),
            false,
        );
        it.admin = true;
        out.push(it);
    }
    for (name, what) in [("Windows.old", "Your previous Windows"), ("$Windows.~BT", "Windows upgrade files"), ("$Windows.~WS", "Windows upgrade files")] {
        let dir = root.join(name);
        if dir.is_dir() {
            let size = fsx::tree_size(&dir, None);
            if size.1 < 10 << 20 {
                continue;
            }
            let mut it = item(dir, true, size, Tier::Yours, group, name.into(), format!("{what}. Remove it with Windows' own clean-up: Settings \u{203A} System \u{203A} Storage \u{203A} Temporary files."), false);
            it.info_only = true;
            out.push(it);
        }
    }
}

/// What's wrong with `<dir>\.git`: None when it's a normal repository.
pub fn git_problem(git: &Path) -> Option<&'static str> {
    if !git.is_dir() {
        return None;
    }
    if !git.join("HEAD").is_file() {
        return Some("broken");
    }
    let mut stack = vec![git.join(r"refs\heads")];
    while let Some(d) = stack.pop() {
        for e in fsx::list(&d).unwrap_or_default() {
            if e.is_dir() {
                stack.push(d.join(&e.name));
            } else {
                return None;
            }
        }
    }
    if std::fs::read_to_string(git.join("packed-refs")).is_ok_and(|s| s.contains("refs/heads/")) {
        return None;
    }
    Some("empty")
}

fn stray_git(env: &Env, out: &mut Vec<Item>) {
    let mut places = vec![env.home.clone()];
    for f in ["Downloads", "Desktop", "Documents"] {
        places.push(env.home.join(f));
    }
    for d in &env.drives {
        places.push(d.clone());
        places.push(d.join("Downloads"));
    }
    let mut seen = HashSet::new();
    for place in places {
        let git = place.join(".git");
        if !seen.insert(super::norm(&git)) {
            continue;
        }
        let Some(problem) = git_problem(&git) else { continue };
        let size = fsx::tree_size(&git, None);
        let idle = env.now.saturating_sub(size.2.max(fsx::stat(&git).map_or(0, |s| s.1))) / DAY >= RECENT_DAYS;
        let why = if problem == "broken" {
            format!("A damaged Git folder (no HEAD) right in {}. Git and editors then treat every folder inside as part of a broken repository. Only the hidden .git folder goes, not your files.", place.display())
        } else {
            format!("A Git repository with no commits, made right in {}. Git and editors then treat every folder inside as part of it. Only the hidden .git folder goes, not your files.", place.display())
        };
        out.push(item(git, true, size, Tier::Safe, "Stray Git folders", format!(".git in {}", place.display()), why, idle));
    }
}

fn quarantine(env: &Env, out: &mut Vec<Item>) {
    for (dir, made, bytes) in super::remove::batches(&env.drives) {
        let goes = made + super::remove::QUARANTINE_DAYS * DAY;
        let mut it = item(
            dir,
            true,
            (0, bytes, made),
            Tier::Yours,
            "Set aside by OneClick Optimizer",
            format!("Quarantine from {}", super::fmt_day(made)),
            format!("Files you set aside. They're deleted for good on {} anyway; remove them now to get the space back today.", super::fmt_day(goes)),
            false,
        );
        it.verify = Verify::Exists;
        out.push(it);
    }
}

/// Everything above for `env` / `places`, biggest first within each group.
pub fn scan_with(env: &Env, places: &Places, progress: &Progress) -> Vec<Item> {
    let mut out = Vec::new();
    progress.set_phase("Looking for conda environments nothing manages\u{2026}");
    conda_envs(env, places, &mut out);
    progress.set_phase(format!("Measuring AI model caches in {}\u{2026}", places.hf_hub.display()));
    model_caches(env, places, &mut out);
    progress.set_phase("Looking for extensions of uninstalled editors\u{2026}");
    editors(env, places, &mut out);
    progress.set_phase("Looking at Windows leftovers\u{2026}");
    system_leftovers(env, places, &mut out);
    progress.set_phase("Looking for stray Git folders\u{2026}");
    stray_git(env, &mut out);
    quarantine(env, &mut out);
    let protected = super::safety::Protected::current();
    out.retain(|i| i.info_only || protected.reason(&i.path, i.is_dir).is_none());
    finish(out)
}

/// Biggest groups first, biggest items first inside each group.
pub fn finish(mut items: Vec<Item>) -> Vec<Item> {
    let mut groups: Vec<(String, u64)> = Vec::new();
    for i in &items {
        match groups.iter_mut().find(|g| g.0 == i.group) {
            Some(g) => g.1 += i.bytes,
            None => groups.push((i.group.clone(), i.bytes)),
        }
    }
    groups.sort_by(|a, b| b.1.cmp(&a.1));
    items.sort_by(|a, b| {
        let ga = groups.iter().position(|g| g.0 == a.group);
        let gb = groups.iter().position(|g| g.0 == b.group);
        ga.cmp(&gb).then(b.bytes.cmp(&a.bytes))
    });
    items
}

pub fn scan(progress: &Progress) -> Vec<Item> {
    let env = Env::current();
    let places = Places::current(&env);
    scan_with(&env, &places, progress)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn file(p: &Path, n: usize) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, vec![3u8; n]).unwrap();
    }

    #[test]
    fn finds_orphans_and_leaves_what_is_used() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(r"target\test-fixtures\oco-left-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let home = base.join("home");
        let drive = base.join("drive");
        // Conda env (conda not installed), plus a folder in envs that isn't an env.
        file(&home.join(r".conda\envs\ml\conda-meta\history"), 10);
        file(&home.join(r".conda\envs\ml\python.exe"), 5000);
        file(&home.join(r".conda\envs\notes\readme.txt"), 10);
        // Hugging Face model + Whisper weights.
        file(&home.join(r".cache\huggingface\hub\models--openai--whisper-small\snapshots\abc\model.bin"), 2 << 20);
        file(&home.join(r".cache\huggingface\hub\version.txt"), 1);
        file(&home.join(r".cache\whisper\base.pt"), 3000);
        // VS Code extensions (not installed) and Cursor extensions (installed).
        file(&home.join(r".vscode\extensions\ms-python\a.js"), 900);
        file(&home.join(r".cursor\extensions\x\b.js"), 900);
        // An empty git repo in Downloads and a real one on the drive.
        fs::create_dir_all(home.join(r"Downloads\.git\refs\heads")).unwrap();
        file(&home.join(r"Downloads\.git\HEAD"), 20);
        fs::create_dir_all(drive.join(r".git\refs\heads")).unwrap();
        file(&drive.join(r".git\HEAD"), 20);
        file(&drive.join(r".git\refs\heads\main"), 41);
        // Driver installers on the "system drive".
        file(&drive.join(r"DRIVER\audio\realtek.inf"), 2 << 20);
        file(&drive.join(r"DRIVER\audio\other.inf"), 10);

        let env = Env { home: home.clone(), local: home.join(r"AppData\Local"), roaming: home.join(r"AppData\Roaming"), drives: vec![drive.clone()], system_drive: drive.clone(), now: crate::util::unix_now() };
        let places = Places {
            hf_hub: home.join(r".cache\huggingface\hub"),
            conda_installed: false,
            editors: vec![("VS Code", home.join(r".vscode\extensions"), false), ("Cursor", home.join(r".cursor\extensions"), true)],
            installed_infs: ["realtek.inf".to_string()].into_iter().collect(),
        };
        let mut out = Vec::new();
        conda_envs(&env, &places, &mut out);
        model_caches(&env, &places, &mut out);
        editors(&env, &places, &mut out);
        system_leftovers(&env, &places, &mut out);
        stray_git(&env, &mut out);
        let labels: Vec<&str> = out.iter().map(|i| i.label.as_str()).collect();
        assert!(labels.contains(&"ml (conda environment)"), "{labels:?}");
        assert!(!labels.iter().any(|l| l.starts_with("notes")), "a folder without conda-meta isn't an env");
        assert!(labels.contains(&"openai/whisper-small (Hugging Face model)"), "{labels:?}");
        assert!(labels.contains(&"base.pt (Whisper speech model)"), "{labels:?}");
        assert!(labels.contains(&"VS Code extensions"));
        assert!(!labels.contains(&"Cursor extensions"), "Cursor is installed");
        let git: Vec<&Item> = out.iter().filter(|i| i.group == "Stray Git folders").collect();
        assert_eq!(git.len(), 1, "only the empty repo, never one with commits");
        assert!(git[0].path.ends_with(r"Downloads\.git"));
        let drv = out.iter().find(|i| i.label.starts_with("DRIVER")).unwrap();
        assert!(drv.admin && drv.why.contains("1 of its 2 drivers are installed"), "{}", drv.why);
        assert!(out.iter().all(|i| !i.ticked), "everything here is brand new, so nothing is ticked");

        // Conda installed: its environments are its business.
        let mut out = Vec::new();
        conda_envs(&env, &Places { conda_installed: true, ..places.clone() }, &mut out);
        assert!(out.is_empty());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn git_states() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(r"target\test-fixtures\oco-git-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join(r"broken\.git")).unwrap();
        assert_eq!(git_problem(&base.join(r"broken\.git")), Some("broken"));
        fs::create_dir_all(base.join(r"packed\.git")).unwrap();
        file(&base.join(r"packed\.git\HEAD"), 5);
        fs::write(base.join(r"packed\.git\packed-refs"), "abc refs/heads/main\n").unwrap();
        assert_eq!(git_problem(&base.join(r"packed\.git")), None, "commits in packed-refs count");
        assert_eq!(git_problem(&base.join(r"none\.git")), None);
        let _ = fs::remove_dir_all(&base);
    }
}
