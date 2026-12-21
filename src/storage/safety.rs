//! What the Disk space pages must never touch.
//!
//! - Windows, Program Files, ProgramData, other users' profiles, recovery and
//!   Recycle Bin folders, and OneClick Optimizer's own data.
//! - Folders something on this PC still points into: installed apps
//!   (InstallLocation / DisplayIcon / UninstallString), startup entries,
//!   services, PATH entries and shortcuts in the Start menu or on a desktop.
//! - Folders you protected yourself (`protected_folders` in settings.json).
//! - Main folders themselves (a drive, your user folder, Desktop, Documents,
//!   Downloads...): what's inside may be offered, the folder never is.
//! - Key and password files (.env, *.pem, *.key, id_rsa, *.pfx, *.kdbx ...).
//!
//! A folder is also refused when something protected sits inside it.

use super::{norm, within, Env};
use crate::util::wide;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Registry::{RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

#[derive(Clone, Debug)]
struct Rule {
    path: String,
    /// Protect what's inside too (otherwise only the folder itself).
    contents: bool,
    why: String,
}

#[derive(Clone, Debug, Default)]
pub struct Protected {
    rules: Vec<Rule>,
    home: String,
    users: String,
}

/// File names that look like keys, passwords or tokens.
pub fn is_secret(name: &str) -> bool {
    let n = name.to_lowercase();
    const NAMES: &[&str] = &["credentials.json", "credentials", ".git-credentials", ".netrc", "_netrc", ".pypirc", ".npmrc", "wallet.dat", "known_hosts", "authorized_keys"];
    const EXTS: &[&str] = &["pem", "key", "pfx", "p12", "ppk", "keystore", "jks", "kdbx", "kdb", "gpg", "pgp", "ovpn", "p8", "der", "crt", "cer"];
    if n == ".env" || n.starts_with(".env.") || NAMES.contains(&n.as_str()) {
        return true;
    }
    if ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"].iter().any(|p| n.starts_with(p)) {
        return true;
    }
    n.rsplit_once('.').is_some_and(|(_, ext)| EXTS.contains(&ext))
}

impl Protected {
    /// Built from explicit lists (tests): `contents` rules protect folders and
    /// everything inside, `exact` rules only the folders themselves.
    pub fn from_lists(contents: &[&Path], exact: &[&Path], home: &Path, users: &Path) -> Protected {
        let mut p = Protected { rules: Vec::new(), home: norm(home), users: norm(users) };
        for c in contents {
            p.add(c, true, "something on this PC uses it");
        }
        for e in exact {
            p.add(e, false, "it's one of your main folders");
        }
        p
    }

    fn add(&mut self, path: &Path, contents: bool, why: &str) {
        let n = norm(path);
        // A rule as wide as a whole drive or your user folder would protect
        // everything, so those only protect the folder itself.
        let too_wide = n.len() <= 3 || n == self.home || n == self.users;
        if n.len() >= 3 && path.is_absolute() {
            self.rules.push(Rule { path: n, contents: contents && !too_wide, why: why.to_string() });
        }
    }

    /// Why `path` must be left alone, or None when it may be offered.
    pub fn reason(&self, path: &Path, is_dir: bool) -> Option<String> {
        if !path.is_absolute() || path.components().count() < 2 {
            return Some("it isn't a full path".into());
        }
        let p = norm(path);
        if p.len() <= 3 {
            return Some("it's a whole drive".into());
        }
        if !is_dir && path.file_name().is_some_and(|n| is_secret(&n.to_string_lossy())) {
            return Some("it looks like a key or password file".into());
        }
        if !self.users.is_empty() && within(&p, &self.users) && !within(&p, &self.home) {
            return Some("it belongs to another user of this PC".into());
        }
        for r in &self.rules {
            if p == r.path {
                return Some(r.why.clone());
            }
            if r.contents && within(&p, &r.path) {
                return Some(r.why.clone());
            }
            if is_dir && within(&r.path, &p) && (r.contents || r.path != p) {
                return Some(format!("something inside it is protected ({})", r.why));
            }
        }
        None
    }

    /// Is everything inside `dir` off limits (so a search can skip it)?
    pub fn covers(&self, dir: &Path) -> bool {
        let p = norm(dir);
        (!self.users.is_empty() && within(&p, &self.users) && p != self.users && !within(&p, &self.home) && !within(&self.home, &p))
            || self.rules.iter().any(|r| r.contents && within(&p, &r.path))
    }

    /// Everything that applies on this PC (takes a moment: registry and
    /// shortcuts are read). Cached for a minute.
    pub fn current() -> Arc<Protected> {
        static CACHE: Mutex<Option<(Instant, Arc<Protected>)>> = Mutex::new(None);
        let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((t, p)) = c.as_ref() {
            if t.elapsed() < Duration::from_secs(60) {
                return p.clone();
            }
        }
        let p = Arc::new(Protected::build(&Env::current()));
        *c = Some((Instant::now(), p.clone()));
        p
    }

    fn build(env: &Env) -> Protected {
        let users = env.system_drive.join("Users");
        let mut p = Protected { rules: Vec::new(), home: norm(&env.home), users: norm(&users) };
        let windir = std::env::var_os("SystemRoot").map_or_else(|| env.system_drive.join("Windows"), PathBuf::from);
        p.add(&windir, true, "it's part of Windows");
        for var in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData"] {
            if let Some(v) = std::env::var_os(var) {
                p.add(Path::new(&v), true, "it belongs to installed programs");
            }
        }
        for d in &env.drives {
            for (name, why) in [
                ("Program Files", "it belongs to installed programs"),
                ("Program Files (x86)", "it belongs to installed programs"),
                ("$Recycle.Bin", "it's the Recycle Bin"),
                ("System Volume Information", "it's part of Windows"),
                ("Recovery", "it's part of Windows"),
            ] {
                p.add(&d.join(name), true, why);
            }
            p.add(&d.join(super::remove::QUARANTINE), false, "it's where OneClick Optimizer sets files aside");
            p.add(&d.join("Downloads"), false, "it's one of your main folders");
            p.add(d, false, "it's a whole drive");
        }
        p.add(&crate::util::data_dir(), true, "it's OneClick Optimizer's own data");
        for f in ["Desktop", "Documents", "Downloads", "Pictures", "Videos", "Music", "OneDrive", "AppData", "Favorites", "Links", "Saved Games", "Contacts", "Searches", "3D Objects"] {
            p.add(&env.home.join(f), false, "it's one of your main folders");
        }
        p.add(&env.home, false, "it's your user folder");
        p.add(&env.local, false, "it's one of your main folders");
        p.add(&env.roaming, false, "it's one of your main folders");
        p.add(&users, false, "it holds every user's files");

        for folder in crate::settings::load().protected_folders {
            p.add(Path::new(&folder), true, "you protected it");
        }
        for dir in installed_app_dirs() {
            p.add(&dir, true, "an installed app lives there");
        }
        for e in crate::sys::startup::list_startup() {
            if let Some(dir) = exe_dir(&e.command) {
                p.add(&dir, true, "an app that starts with Windows lives there");
            }
        }
        for s in crate::sys::services::list_services() {
            if let Some(dir) = exe_dir(&s.path) {
                p.add(&dir, true, "a background service lives there");
            }
        }
        if let Some(path) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path).filter(|d| d.is_absolute()) {
                p.add(&dir, true, "it's on your PATH (programs run from it)");
            }
        }
        let public = std::env::var_os("PUBLIC").map_or_else(|| users.join("Public"), PathBuf::from);
        let menus = [
            env.roaming.join(r"Microsoft\Windows\Start Menu\Programs"),
            std::env::var_os("ProgramData").map_or_else(|| env.system_drive.join("ProgramData"), PathBuf::from).join(r"Microsoft\Windows\Start Menu\Programs"),
            env.home.join("Desktop"),
            public.join("Desktop"),
            env.roaming.join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar"),
        ];
        for menu in menus {
            for target in shortcut_targets(&menu, 4) {
                let program = target.extension().is_some_and(|e| ["exe", "bat", "cmd", "com", "ps1", "msc", "jar"].contains(&e.to_string_lossy().to_lowercase().as_str()));
                match (program, target.parent()) {
                    (true, Some(dir)) => p.add(dir, true, "a shortcut in your Start menu or desktop opens a program there"),
                    _ => p.add(&target, false, "a shortcut points to it"),
                }
            }
        }
        p
    }
}

/// Folder of the program a command line runs (None for Windows' own hosts).
fn exe_dir(command: &str) -> Option<PathBuf> {
    let exe = crate::analyze::exe_from_command(command);
    let exe = PathBuf::from(exe.trim_matches('"'));
    if !exe.is_absolute() {
        return None;
    }
    let name = exe.file_name()?.to_string_lossy().to_lowercase();
    if ["msiexec.exe", "rundll32.exe", "svchost.exe", "cmd.exe", "powershell.exe", "wscript.exe", "explorer.exe"].contains(&name.as_str()) {
        return None;
    }
    exe.parent().map(Path::to_path_buf)
}

// ------------------------------------------------------------------ registry

struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

fn open(root: HKEY, path: &str, wow: u32) -> Option<Key> {
    let mut k: HKEY = std::ptr::null_mut();
    // KEY_READ
    (unsafe { RegOpenKeyExW(root, wide(path).as_ptr(), 0, 0x20019 | wow, &mut k) } == 0).then_some(Key(k))
}

fn subkeys(k: &Key) -> Vec<String> {
    let mut out = Vec::new();
    for i in 0.. {
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        let r = unsafe { RegEnumKeyExW(k.0, i, buf.as_mut_ptr(), &mut len, std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) };
        if r != 0 {
            break;
        }
        out.push(String::from_utf16_lossy(&buf[..len as usize]));
    }
    out
}

/// A REG_SZ / REG_EXPAND_SZ value (expanded).
pub fn reg_string(root: HKEY, sub: &str, value: &str, wow: u32) -> Option<String> {
    let k = open(root, sub, wow)?;
    let mut buf = vec![0u16; 2048];
    let mut cb = (buf.len() * 2) as u32;
    // RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ
    let r = unsafe { RegGetValueW(k.0, std::ptr::null(), wide(value).as_ptr(), 0x2 | 0x4, std::ptr::null_mut(), buf.as_mut_ptr() as *mut _, &mut cb) };
    (r == 0).then(|| crate::util::from_wide(&buf)).filter(|s| !s.trim().is_empty())
}

/// A REG_DWORD value.
pub fn reg_dword(root: HKEY, sub: &str, value: &str) -> Option<u32> {
    let k = open(root, sub, 0)?;
    let mut v = 0u32;
    let mut cb = 4u32;
    // RRF_RT_REG_DWORD
    let r = unsafe { RegGetValueW(k.0, std::ptr::null(), wide(value).as_ptr(), 0x10, std::ptr::null_mut(), &mut v as *mut u32 as *mut _, &mut cb) };
    (r == 0).then_some(v)
}

/// Folders of installed apps, from the Uninstall keys (64- and 32-bit, all
/// users and you).
pub fn installed_app_dirs() -> Vec<PathBuf> {
    const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
    let mut out = Vec::new();
    for (root, wow) in [(HKEY_LOCAL_MACHINE, 0x100u32), (HKEY_LOCAL_MACHINE, 0x200), (HKEY_CURRENT_USER, 0)] {
        let Some(k) = open(root, UNINSTALL, wow) else { continue };
        for name in subkeys(&k) {
            let sub = format!(r"{UNINSTALL}\{name}");
            if let Some(loc) = reg_string(root, &sub, "InstallLocation", wow) {
                let p = PathBuf::from(loc.trim().trim_matches('"'));
                if p.is_absolute() {
                    out.push(p);
                }
            }
            for value in ["DisplayIcon", "UninstallString"] {
                if let Some(cmd) = reg_string(root, &sub, value, wow) {
                    let cmd = cmd.split(',').next().unwrap_or("").to_string();
                    if let Some(dir) = exe_dir(&cmd) {
                        out.push(dir);
                    }
                }
            }
        }
    }
    out
}

// ----------------------------------------------------------------- shortcuts

/// Target path stored in a .lnk file (local targets only).
pub fn lnk_target(bytes: &[u8]) -> Option<PathBuf> {
    let u32_at = |i: usize| bytes.get(i..i + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize);
    let u16_at = |i: usize| bytes.get(i..i + 2).map(|s| u16::from_le_bytes([s[0], s[1]]) as usize);
    if u32_at(0)? != 0x4C {
        return None;
    }
    let flags = u32_at(0x14)?;
    let mut pos = 0x4C;
    if flags & 0x1 != 0 {
        pos += 2 + u16_at(pos)?;
    }
    if flags & 0x2 == 0 {
        return None;
    }
    let li = pos;
    let header = u32_at(li + 4)?;
    let li_flags = u32_at(li + 8)?;
    if li_flags & 0x1 == 0 {
        return None;
    }
    let suffix_ansi = |off: usize| -> Option<String> {
        let start = li + off;
        let end = start + bytes.get(start..)?.iter().position(|&b| b == 0)?;
        Some(String::from_utf8_lossy(&bytes[start..end]).to_string())
    };
    let suffix_wide = |off: usize| -> Option<String> {
        let start = li + off;
        let mut v = Vec::new();
        let mut i = start;
        loop {
            let c = u16::from_le_bytes([*bytes.get(i)?, *bytes.get(i + 1)?]);
            if c == 0 {
                break;
            }
            v.push(c);
            i += 2;
        }
        Some(String::from_utf16_lossy(&v))
    };
    let (base, suffix) = if header >= 0x24 {
        (suffix_wide(u32_at(li + 0x1C)?)?, suffix_wide(u32_at(li + 0x20)?).unwrap_or_default())
    } else {
        (suffix_ansi(u32_at(li + 0x10)?)?, suffix_ansi(u32_at(li + 0x18)?).unwrap_or_default())
    };
    let full = format!("{base}{suffix}");
    let p = PathBuf::from(full);
    p.is_absolute().then_some(p)
}

/// Targets of the .lnk files under `dir` (a few levels deep).
fn shortcut_targets(dir: &Path, depth: usize) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = super::fsx::list(dir) else { return out };
    for e in entries {
        let path = dir.join(&e.name);
        if e.is_dir() && !e.is_link() && depth > 0 {
            out.extend(shortcut_targets(&path, depth - 1));
        } else if e.lower().ends_with(".lnk") && e.size < 1 << 20 {
            if let Some(t) = std::fs::read(&path).ok().and_then(|b| lnk_target(&b)) {
                out.push(t);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> Protected {
        Protected::from_lists(
            &[Path::new(r"Z:\Apps\Docker"), Path::new(r"C:\Windows")],
            &[Path::new(r"Z:\Downloads"), Path::new(r"C:\Users\me\Desktop")],
            Path::new(r"C:\Users\me"),
            Path::new(r"C:\Users"),
        )
    }

    #[test]
    fn protected_places_are_refused() {
        let p = rules();
        assert!(p.reason(Path::new(r"Z:\Apps\Docker\resources\x.dll"), false).is_some(), "inside an app");
        assert!(p.reason(Path::new(r"z:\apps\docker"), true).is_some(), "the app folder itself, any case");
        assert!(p.reason(Path::new(r"Z:\Apps"), true).is_some(), "a parent of an app folder");
        assert!(p.reason(Path::new(r"Z:\Apps\Brave"), true).is_none(), "a sibling is fine");
        assert!(p.reason(Path::new(r"Z:\Downloads"), true).is_some(), "main folder itself");
        assert!(p.reason(Path::new(r"Z:\Downloads\old.zip"), false).is_none(), "but not what's inside");
        assert!(p.reason(Path::new(r"Z:\"), true).is_some(), "a whole drive");
        assert!(p.reason(Path::new(r"C:\Users\other\big.iso"), false).is_some(), "another user");
        assert!(p.reason(Path::new(r"C:\Users\me\Videos\big.mp4"), false).is_none());
        assert!(p.reason(Path::new(r"C:\Users\me\Desktop"), true).is_some());
        assert!(p.reason(Path::new("relative.txt"), false).is_some());
    }

    #[test]
    fn secrets_are_never_offered() {
        let p = rules();
        for name in [".env", ".env.local", "server.pem", "genx_lms.pem", "id_rsa", "id_ed25519.pub", "cert.pfx", "vault.kdbx", "credentials.json"] {
            assert!(is_secret(name), "{name}");
            assert!(p.reason(&Path::new(r"Z:\Downloads").join(name), false).is_some(), "{name}");
        }
        for name in ["photo.jpg", "setup.exe", "environment.yml", "keyboard.png", "readme.md"] {
            assert!(!is_secret(name), "{name}");
        }
        // A venv folder called .env is a folder, not a secret file.
        assert!(p.reason(Path::new(r"Z:\code\app\.env"), true).is_none());
    }

    #[test]
    fn whole_drive_rules_only_protect_the_folder() {
        let mut p = Protected::from_lists(&[], &[], Path::new(r"C:\Users\me"), Path::new(r"C:\Users"));
        p.add(Path::new(r"Z:\"), true, "an installed app lives there");
        assert!(p.reason(Path::new(r"Z:\Downloads\a.zip"), false).is_none(), "an app installed at a drive root must not freeze the drive");
    }

    #[test]
    fn reads_shortcut_targets() {
        // Make a real shortcut with Windows' own scripting object.
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(r"target\test-fixtures\oco-lnk-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let lnk = base.join("app.lnk");
        let target = r"C:\Windows\System32\notepad.exe";
        let script = format!("$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}'); $s.TargetPath='{target}'; $s.Save()", lnk.display());
        let ok = std::process::Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &script]).status().map(|s| s.success()).unwrap_or(false);
        if ok {
            let got = lnk_target(&std::fs::read(&lnk).unwrap()).unwrap();
            assert_eq!(norm(&got), norm(Path::new(target)));
            assert_eq!(shortcut_targets(&base, 1).len(), 1);
        }
        assert_eq!(lnk_target(b"not a shortcut"), None);
        let _ = std::fs::remove_dir_all(&base);
    }
}
