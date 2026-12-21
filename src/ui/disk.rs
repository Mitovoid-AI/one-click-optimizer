//! The Disk space page: a storage map and three clean-up lists (Leftovers,
//! Duplicates, Downloads) sharing the page's list, button row and the safety
//! rules in `crate::storage`.
//!
//! Feel: scans run in the background and the page answers at once; while a
//! list is first being made, grey placeholder rows show its shape and the
//! note says what is being read right now. Rows come in one after another,
//! cleaned rows fold away, and the "cleared" number rolls up.

use super::*;
use crate::storage::remove::{self, BinPlan, Mode};
use crate::storage::{self, Item, Progress, Tier};
use std::path::PathBuf;
use std::sync::Arc;
use windows_sys::Win32::Graphics::Gdi::HFONT;
use std::time::Instant;

const HEADER: Rgb = (51, 65, 85);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Tab {
    Map,
    Leftovers,
    Dupes,
    Downloads,
}

pub(super) const TABS: [Tab; 4] = [Tab::Map, Tab::Leftovers, Tab::Dupes, Tab::Downloads];

impl Tab {
    fn label(self) -> &'static str {
        match self {
            Tab::Map => "Map",
            Tab::Leftovers => "Leftovers",
            Tab::Dupes => "Duplicates",
            Tab::Downloads => "Downloads",
        }
    }
    fn idx(self) -> usize {
        self as usize
    }
    /// Index into `DiskData::lists`.
    fn list(self) -> Option<usize> {
        match self {
            Tab::Map => None,
            Tab::Leftovers => Some(0),
            Tab::Dupes => Some(1),
            Tab::Downloads => Some(2),
        }
    }
}

#[derive(Default)]
pub(super) struct DiskData {
    pub map: Option<storage::map::MapReport>,
    /// Leftovers, Duplicates, Downloads.
    pub lists: [Option<Vec<Item>>; 3],
    pub busy: [bool; 4],
    pub progress: [Option<Arc<Progress>>; 4],
    pub started: [Option<Instant>; 4],
    /// Paths behind `Row::MapRow`.
    pub map_rows: Vec<PathBuf>,
    /// Bytes cleared from the lists this session.
    pub cleared: u64,
    pub opened: bool,
    /// The next list render brings rows in one by one (a scan just finished).
    pub stagger: bool,
}

thread_local! {
    pub(super) static TAB: Cell<Tab> = const { Cell::new(Tab::Map) };
    /// Rolling number: (from, to, start).
    static ROLL: Cell<Option<(u64, u64, Instant)>> = const { Cell::new(None) };
    /// Rows still to come in (staggered entry).
    static QUEUE: RefCell<Vec<(Vec<String>, bool, bool)>> = const { RefCell::new(Vec::new()) };
    static QUEUE_NEXT: Cell<i32> = const { Cell::new(0) };
    /// List rows still to fold away after a clean-up.
    static FOLD: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    static FOLDED: Cell<usize> = const { Cell::new(0) };
    /// Selected row of the map.
    static MAP_SEL: Cell<Option<usize>> = const { Cell::new(None) };
    /// What the last clean-up did, shown again once the rows have folded away.
    static RESULT: RefCell<Option<(String, bool)>> = const { RefCell::new(None) };
}

pub(super) fn tab() -> Tab {
    TAB.with(Cell::get)
}

fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn clock(secs: u64) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// A size for the lists: "empty" for empty folders, blank for an empty group.
fn size_text(bytes: u64, is_dir: bool) -> String {
    match (bytes, is_dir) {
        (0, true) => "empty".into(),
        (0, false) => String::new(),
        _ => crate::util::fmt_bytes(bytes),
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{} {many}", thousands(n as u64))
    }
}

pub(super) fn busy(t: Tab) -> bool {
    with_data(|d| d.disk.busy[t.idx()])
}

fn has_data(d: &DiskData, t: Tab) -> bool {
    match t.list() {
        None => d.map.is_some(),
        Some(i) => d.lists[i].is_some(),
    }
}

/// Cleanable bytes in a list (shown on its tab).
fn list_bytes(items: &[Item]) -> u64 {
    items.iter().filter(|i| !i.info_only).map(|i| i.bytes).sum()
}

// ------------------------------------------------------------------ scans

pub(super) unsafe fn start_scan(ui: &Ui, t: Tab) {
    let progress = Arc::new(Progress::default());
    let already = with_data(|d| {
        let i = t.idx();
        if d.disk.busy[i] {
            return true;
        }
        d.disk.busy[i] = true;
        d.disk.progress[i] = Some(progress.clone());
        d.disk.started[i] = Some(Instant::now());
        false
    });
    if already {
        return;
    }
    SetTimer(ui.hwnd, TIMER_STORAGE, 90, None);
    if t == tab() {
        layout(ui);
        InvalidateRect(ui.hwnd, null(), 0);
        update_checks(ui);
    }
    for h in ui.st_tabs {
        InvalidateRect(h, null(), 0);
    }
    InvalidateRect(ui.rescan, null(), 0);
    let target = ui.hwnd as usize;
    std::thread::spawn(move || {
        match t {
            Tab::Map => {
                let rep = storage::map::scan(&[], &progress);
                with_data(|d| d.disk.map = Some(rep));
            }
            Tab::Leftovers => {
                let items = storage::leftovers::scan(&progress);
                with_data(|d| d.disk.lists[0] = Some(items));
            }
            Tab::Dupes => {
                let env = storage::Env::current();
                let rep = storage::dupes::scan(&storage::dupes::default_roots(&env), storage::dupes::MIN_SIZE, &progress);
                with_data(|d| d.disk.lists[1] = Some(rep.items()));
            }
            Tab::Downloads => {
                let items = storage::downloads::scan(&progress);
                with_data(|d| d.disk.lists[2] = Some(items));
            }
        }
        with_data(|d| {
            d.disk.busy[t.idx()] = false;
            d.disk.stagger = true;
            if progress.cancelled() {
                d.status = Some(("Stopped. The list shows what was found until then.".into(), true));
            }
        });
        unsafe { PostMessageW(target as HWND, WM_APP_STORAGE, t.idx(), 0) };
    });
}

/// "Stop" while the shown tab is scanning.
pub(super) fn stop() {
    with_data(|d| {
        if let Some(p) = &d.disk.progress[tab().idx()] {
            p.cancel();
        }
    });
}

/// First visit: scan the quick lists, and delete quarantine batches older
/// than 30 days (journaled, so History shows it).
pub(super) unsafe fn on_open(ui: &Ui) {
    let first = with_data(|d| !std::mem::replace(&mut d.disk.opened, true));
    if first {
        for t in [Tab::Leftovers, Tab::Downloads] {
            start_scan(ui, t);
        }
        std::thread::spawn(|| {
            let env = storage::Env::current();
            let expired = remove::expired(&env.drives, env.now);
            if !expired.is_empty() {
                let action = Action::RemoveItems { label: "Quarantine older than 30 days".into(), mode: Mode::Permanent, items: expired, admin: false };
                actions::execute(&journal_path(), vec![Op::Apply { action }], false);
            }
        });
    }
    let t = tab();
    if with_data(|d| !has_data(&d.disk, t) && !d.disk.busy[t.idx()]) {
        start_scan(ui, t);
    }
}

pub(super) unsafe fn switch_tab(ui: &Ui, t: Tab) {
    TAB.with(|x| x.set(t));
    MAP_SEL.with(|m| m.set(None));
    for h in ui.st_tabs {
        InvalidateRect(h, null(), 0);
    }
    if with_data(|d| !has_data(&d.disk, t) && !d.disk.busy[t.idx()]) {
        start_scan(ui, t);
    }
    layout(ui);
    InvalidateRect(ui.hwnd, null(), 0);
    render_list(ui);
}

/// Scan finished (`WM_APP_STORAGE`).
pub(super) unsafe fn scanned(ui: &Ui, t: Tab) {
    for h in ui.st_tabs {
        InvalidateRect(h, null(), 0);
    }
    InvalidateRect(ui.rescan, null(), 0);
    if view() == View::Storage && t == tab() {
        layout(ui);
        InvalidateRect(ui.hwnd, null(), 0);
        render_list(ui);
        if let Some((status, good)) = with_data(|d| d.status.take()) {
            set_note(&status, if good { Tone::Good } else { Tone::Bad });
        }
    }
}

/// Live note while scanning, and the placeholder shimmer (`TIMER_STORAGE`).
pub(super) unsafe fn tick(ui: &Ui) {
    let (any, line) = with_data(|d| {
        let any = d.disk.busy.iter().any(|b| *b);
        let i = tab().idx();
        let line = match (&d.disk.progress[i], d.disk.started[i], d.disk.busy[i]) {
            (Some(p), Some(t0), true) => Some(live_line(tab(), p, t0.elapsed().as_secs())),
            _ => None,
        };
        (any, line)
    });
    if !any {
        KillTimer(ui.hwnd, TIMER_STORAGE);
        return;
    }
    if view() != View::Storage {
        return;
    }
    if let Some(line) = line {
        set_note(&line, Tone::Muted);
        if with_data(|d| !has_data(&d.disk, tab())) {
            let g = geom(ui);
            InvalidateRect(ui.hwnd, &g.card, 0);
        }
    }
}

fn live_line(t: Tab, p: &Progress, secs: u64) -> String {
    let (files, bytes, done, total) = p.get();
    let phase = p.phase();
    match t {
        Tab::Map => format!("{phase}\u{2026}  \u{00B7}  {} files, {} so far  \u{00B7}  {}", thousands(files), crate::util::fmt_bytes(bytes), clock(secs)),
        Tab::Dupes if total > 0 => format!("Comparing files that have the same size as another: {} of {} checked  \u{00B7}  {}", thousands(done.min(total)), thousands(total), clock(secs)),
        Tab::Dupes => format!("{phase}\u{2026}  \u{00B7}  {} files of 1 MB or more so far  \u{00B7}  {}", thousands(files), clock(secs)),
        _ => format!("{phase}  \u{00B7}  {} files looked at  \u{00B7}  {}", thousands(files), clock(secs)),
    }
}

// ------------------------------------------------------------------ lists

/// A group's title row: name, its size (in the Size column) and a note.
fn header(name: String, size: String, note: String, n_cols: usize) -> MRow {
    let mut cells = vec![name.clone(), size.clone()];
    cells.resize(n_cols, String::new());
    cells[n_cols - 1] = note.clone();
    let detail = [name, size, note].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("  \u{00B7}  ");
    MRow { row: Row::Insight, cells, checked: false, detail, checkable: false, tone: Some(HEADER), cell: Some((1, HEADER)) }
}

/// The list for the shown tab (called with the data lock held).
pub(super) fn model(d: &mut Data) -> Model {
    let t = tab();
    let empty = Model { cols: vec![("", 600)], style: (-1, -1), rows: Vec::new() };
    match t.list() {
        None => {
            let Some(map) = d.disk.map.as_ref() else { return empty };
            let (m, paths) = map_model(map);
            d.disk.map_rows = paths;
            m
        }
        Some(i) => d.disk.lists[i].as_deref().map_or(empty, |items| items_model(items, t)),
    }
}

fn items_model(items: &[Item], t: Tab) -> Model {
    let now = crate::util::unix_now();
    let cols = vec![("Item", 360), ("Size", 90), ("Changed", 130), ("Sure?", 125), ("What it is", 420)];
    let mut rows = Vec::new();
    let mut group = None::<&str>;
    for (k, it) in items.iter().enumerate() {
        if group != Some(it.group.as_str()) {
            group = Some(it.group.as_str());
            let members: Vec<&Item> = items.iter().filter(|x| x.group == it.group).collect();
            let bytes: u64 = members.iter().filter(|x| !x.info_only).map(|x| x.bytes).sum();
            let row = if t == Tab::Dupes {
                // Duplicate groups are named "file · N copies of X · hash"; the hash only keeps groups apart.
                let name = it.group.split(" \u{00B7} ").next().unwrap_or_default().to_string();
                let keep = match &it.verify {
                    storage::Verify::SameAs { keep } => storage::dupes::location(std::path::Path::new(keep)),
                    _ => String::new(),
                };
                header(name, size_text(bytes, false), format!("{} copies; this one stays: {keep}", members.len() + 1), cols.len())
            } else {
                header(it.group.clone(), size_text(bytes, false), plural(members.len(), "item", "items"), cols.len())
            };
            rows.push(row);
        }
        let size = size_text(it.bytes, it.is_dir);
        let tier = if it.info_only { "Use Windows".to_string() } else { it.tier.label().to_string() };
        let mut detail = format!("{} \u{2014} {}", it.path.display(), it.why);
        if it.admin {
            detail.push_str(" Windows will ask for admin approval, and these are deleted for good.");
        }
        let cell = match it.tier {
            _ if it.info_only => Some((3, MUTED)),
            Tier::Safe => Some((3, GOOD)),
            Tier::Rebuildable => Some((3, ACCENT_DOWN)),
            Tier::Yours => Some((3, WARN)),
        };
        rows.push(MRow {
            row: Row::Store(k),
            cells: vec![it.label.clone(), size, storage::ago(it.modified, now), tier, it.why.clone()],
            checked: it.ticked && !it.info_only,
            detail,
            checkable: !it.info_only,
            tone: it.info_only.then_some(MUTED),
            cell,
        });
    }
    Model { cols, style: (-1, 4), rows }
}

fn rel_name(p: &std::path::Path, base: &std::path::Path) -> String {
    p.strip_prefix(base).ok().map(|r| r.display().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| p.display().to_string())
}

fn map_model(map: &storage::map::MapReport) -> (Model, Vec<PathBuf>) {
    let now = crate::util::unix_now();
    let cols = vec![("Folder or file", 420), ("Size", 100), ("Files", 90), ("Changed", 130), ("What it is", 380)];
    let n = cols.len();
    let mut rows = Vec::new();
    let mut paths = Vec::new();
    let mut path_row = |path: &std::path::Path, cells: Vec<String>, detail: String, rows: &mut Vec<MRow>| {
        paths.push(path.to_path_buf());
        let mut r = mrow(Row::MapRow(paths.len() - 1), cells, false, detail);
        r.checkable = false;
        rows.push(r);
    };
    for dm in &map.drives {
        let used = dm.total.saturating_sub(dm.free);
        rows.push(header(
            format!("Drive {}", dm.root.display()),
            crate::util::fmt_bytes(used),
            format!("used of {}  \u{00B7}  {} free  \u{00B7}  {} files", crate::util::fmt_bytes(dm.total), crate::util::fmt_bytes(dm.free), thousands(dm.files)),
            n,
        ));
        for f in dm.folders.iter().take(10) {
            let what = storage::map::explain(&f.path);
            path_row(
                &f.path,
                vec![rel_name(&f.path, &dm.root), crate::util::fmt_bytes(f.bytes), thousands(f.files), storage::ago(f.newest, now), what.to_string()],
                format!("{} \u{2014} {} in {} files{}", f.path.display(), crate::util::fmt_bytes(f.bytes), thousands(f.files), if what.is_empty() { String::new() } else { format!(". {what}.") }),
                &mut rows,
            );
            for c in f.children.iter().take(3) {
                let what = storage::map::explain(&c.path);
                path_row(
                    &c.path,
                    vec![format!("      \u{2514} {}", rel_name(&c.path, &f.path)), crate::util::fmt_bytes(c.bytes), thousands(c.files), storage::ago(c.newest, now), what.to_string()],
                    format!("{} \u{2014} {} in {} files", c.path.display(), crate::util::fmt_bytes(c.bytes), thousands(c.files)),
                    &mut rows,
                );
            }
        }
        if !dm.biggest.is_empty() {
            rows.push(header(format!("Biggest files on {}", dm.root.display()), String::new(), String::new(), n));
            for f in dm.biggest.iter().take(10) {
                let name = f.path.file_name().map_or(String::new(), |x| x.to_string_lossy().to_string());
                let what = storage::map::explain(&f.path);
                let what = if what.is_empty() { storage::map::kind_of(&name).label() } else { what };
                path_row(&f.path, vec![name, crate::util::fmt_bytes(f.bytes), String::new(), storage::ago(f.modified, now), what.to_string()], format!("{} \u{2014} {}", f.path.display(), crate::util::fmt_bytes(f.bytes)), &mut rows);
            }
        }
        if !dm.types.is_empty() {
            rows.push(header(format!("Space by type on {}", dm.root.display()), String::new(), String::new(), n));
            for t in &dm.types {
                let mut r = mrow(Row::Insight, vec![t.kind.label().to_string(), crate::util::fmt_bytes(t.bytes), thousands(t.files), String::new(), String::new()], false, format!("{}: {} in {} files", t.kind.label(), crate::util::fmt_bytes(t.bytes), thousands(t.files)));
                r.checkable = false;
                rows.push(r);
            }
            let mut r = mrow(
                Row::Insight,
                vec!["Not changed for a year".into(), crate::util::fmt_bytes(dm.untouched_12m), String::new(), String::new(), format!("{} not changed for 6 months", crate::util::fmt_bytes(dm.untouched_6m))],
                false,
                "Files nobody has changed for a long time. Not all of them can go: programs and Windows files don't change either.".into(),
            );
            r.checkable = false;
            rows.push(r);
        }
    }
    (Model { cols, style: (-1, 4), rows }, paths)
}

/// Column widths: the short middle columns (size, date, tier) keep their
/// width; the name and description columns share what's left.
pub(super) fn fit_widths(preferred: &[i32], avail: i32) -> Vec<i32> {
    let n = preferred.len();
    if n < 3 {
        return super::fit_widths(preferred, avail);
    }
    let fixed: i32 = preferred[1..n - 1].iter().sum();
    let (first, last) = (preferred[0], preferred[n - 1]);
    let flex = (avail - fixed).max(0);
    let mut out = preferred.to_vec();
    out[0] = ((flex as i64 * first as i64 / (first + last).max(1) as i64) as i32).max(140);
    out[n - 1] = (avail - fixed - out[0]).max(100);
    out
}

/// The note under the list when nothing is selected.
pub(super) fn note(empty: bool) -> String {
    let t = tab();
    let (busy, has) = with_data(|d| (d.disk.busy[t.idx()], has_data(&d.disk, t)));
    if busy && !has {
        return "Starting\u{2026}".into();
    }
    let mode = crate::settings::load().storage_mode;
    match (t, empty) {
        (Tab::Map, _) => "Where the space on each drive goes. Click a row, then Show in Explorer. Nothing here deletes anything.".into(),
        (Tab::Leftovers, true) => "No leftovers found: no orphaned environments, old model downloads or Windows leftovers.".into(),
        (Tab::Dupes, true) => "No duplicate files of 1 MB or more in your user folder and other drives.".into(),
        (Tab::Downloads, true) => "Your Downloads folders are tidy.".into(),
        (_, false) => format!(
            "Ticked items are the safe bets; the rest are up to you. Each item is checked again right before it goes. {}",
            match mode {
                Mode::RecycleBin => "Removed items go to the Recycle Bin.",
                Mode::Quarantine => "Removed items go to a quarantine folder for 30 days.",
                Mode::Permanent => "Removed items are deleted for good.",
            }
        ),
    }
}

/// Labels and states of the button row (instead of `update_checks`' generic ones).
pub(super) unsafe fn update_buttons(ui: &Ui, checked: &[usize], total: usize) {
    let t = tab();
    let rows: Vec<Row> = ROWS.with(|r| r.borrow().iter().map(|ri| ri.row).collect());
    let (n, bytes, has, busy) = with_data(|d| {
        let (mut n, mut bytes) = (0usize, 0u64);
        if let Some(items) = t.list().and_then(|i| d.disk.lists[i].as_ref()) {
            for &i in checked {
                if let Some(Row::Store(k)) = rows.get(i) {
                    if let Some(it) = items.get(*k) {
                        n += 1;
                        bytes += it.bytes;
                    }
                }
            }
        }
        (n, bytes, has_data(&d.disk, t), d.disk.busy[t.idx()])
    });
    let applying = BUSY.with(Cell::get);
    let mode = crate::settings::load().storage_mode;
    let (label, enabled) = if applying {
        ("Working\u{2026}".to_string(), false)
    } else if t == Tab::Map {
        ("Show in Explorer".to_string(), MAP_SEL.with(Cell::get).is_some())
    } else if !has && busy {
        ("Looking\u{2026}".to_string(), false)
    } else if n == 0 {
        ("Tick items to remove".to_string(), false)
    } else if !crate::license::is_pro() {
        (format!("Clean {} with Pro", crate::util::fmt_bytes(bytes)), true)
    } else {
        let what = plural(n, "item", "items");
        let size = crate::util::fmt_bytes(bytes);
        (
            match mode {
                Mode::RecycleBin => format!("Recycle {what} ({size})"),
                Mode::Quarantine => format!("Set aside {what} ({size})"),
                Mode::Permanent => format!("Delete {what} ({size}) for good"),
            },
            true,
        )
    };
    PRIMARY.with(|p| *p.borrow_mut() = (label, enabled));
    EnableWindow(ui.primary, enabled as i32);
    InvalidateRect(ui.primary, null(), 0);
    ALL_CHECKED.with(|a| a.set(total > 0 && checked.len() == total));
    InvalidateRect(ui.select, null(), 0);
    InvalidateRect(ui.st_mode, null(), 0);
}

pub(super) fn select_map_row(row: Option<usize>) {
    MAP_SEL.with(|m| m.set(row));
}

/// Opens Explorer at the selected map row.
pub(super) unsafe fn show_in_explorer(ui: &Ui) {
    let rows: Vec<Row> = ROWS.with(|r| r.borrow().iter().map(|ri| ri.row).collect());
    let Some(Row::MapRow(k)) = MAP_SEL.with(Cell::get).and_then(|i| rows.get(i).copied()) else { return };
    let Some(path) = with_data(|d| d.disk.map_rows.get(k).cloned()) else { return };
    let args = format!("/select,\"{}\"", path.display());
    windows_sys::Win32::UI::Shell::ShellExecuteW(ui.hwnd, wide("open").as_ptr(), wide("explorer.exe").as_ptr(), wide(&args).as_ptr(), null(), 1);
}

pub(super) unsafe fn cycle_mode(ui: &Ui) {
    let mut s = crate::settings::load();
    s.storage_mode = s.storage_mode.next();
    crate::settings::save(&s);
    set_note(
        match s.storage_mode {
            Mode::RecycleBin => "Removed items go to the Recycle Bin: restore them from there; the space comes back when you empty it. Anything too big for a drive's bin goes to the quarantine folder instead.",
            Mode::Quarantine => "Removed items move to a quarantine folder on the same drive (instant). Undo from History & undo; they're deleted for good after 30 days.",
            Mode::Permanent => "Removed items are deleted for good right away. The space comes back now, and they can't be restored.",
        },
        Tone::Muted,
    );
    update_checks(ui);
}

// ------------------------------------------------------------------ apply

fn drive_key(p: &std::path::Path) -> String {
    storage::fsx::drive_root(p).map_or_else(String::new, |r| r.display().to_string())
}

/// Removes the ticked items (Recycle Bin / quarantine / for good).
pub(super) unsafe fn apply(ui: &Ui) {
    let t = tab();
    if t == Tab::Map {
        show_in_explorer(ui);
        return;
    }
    if need_pro(ui, "Cleaning up disk space") {
        return;
    }
    let checked = lv_checked(ui.list);
    let rows: Vec<Row> = ROWS.with(|r| r.borrow().iter().map(|ri| ri.row).collect());
    let items: Vec<Item> = with_data(|d| {
        let Some(list) = t.list().and_then(|i| d.disk.lists[i].as_ref()) else { return Vec::new() };
        checked
            .iter()
            .filter_map(|&i| match rows.get(i) {
                Some(Row::Store(k)) => list.get(*k).cloned(),
                _ => None,
            })
            .filter(|it| !it.info_only)
            .collect()
    });
    if items.is_empty() {
        return;
    }
    let mode = crate::settings::load().storage_mode;
    let (admin, user): (Vec<Item>, Vec<Item>) = items.into_iter().partition(|i| i.admin);
    let mut bin = Vec::new();
    let mut aside = Vec::new();
    let mut warnings = Vec::new();
    if mode == Mode::RecycleBin {
        let mut drives: Vec<String> = user.iter().map(|i| drive_key(&i.path)).collect();
        drives.sort();
        drives.dedup();
        for dk in drives {
            let on: Vec<&Item> = user.iter().filter(|i| drive_key(&i.path) == dk).collect();
            let total: u64 = on.iter().map(|i| i.bytes).sum();
            let biggest = on.iter().map(|i| i.bytes).max().unwrap_or(0);
            let plan = remove::bin_room(std::path::Path::new(&dk)).map_or(BinPlan::Fits, |room| {
                let p = remove::bin_plan(total, biggest, room);
                match p {
                    BinPlan::TooBig => warnings.push(format!(
                        "{dk} Recycle Bin holds {} ({} now in use), too little for {}, so {} go to the quarantine folder instead: undo from History; deleted for good after 30 days.",
                        crate::util::fmt_bytes(room.capacity),
                        crate::util::fmt_bytes(room.used),
                        crate::util::fmt_bytes(total),
                        plural(on.len(), "item", "items")
                    )),
                    BinPlan::PushesOutOld => warnings.push(format!("To make room, Windows deletes the oldest things already in {dk} Recycle Bin for good.")),
                    BinPlan::Fits => {}
                }
                p
            });
            for it in on {
                if plan == BinPlan::TooBig {
                    aside.push(it.clone());
                } else {
                    bin.push(it.clone());
                }
            }
        }
    } else if mode == Mode::Quarantine {
        aside = user;
    } else {
        bin = user; // "bin" list carries the chosen mode below
    }
    let label = t.label().to_string();
    let mut ops = Vec::new();
    let mut lines = Vec::new();
    let sum = |v: &[Item]| crate::util::fmt_bytes(v.iter().map(|i| i.bytes).sum());
    if !bin.is_empty() {
        let m = if mode == Mode::Permanent { Mode::Permanent } else { Mode::RecycleBin };
        lines.push(format!(
            "\u{2022} {} {} ({})",
            if m == Mode::Permanent { "Delete for good" } else { "Move to the Recycle Bin" },
            plural(bin.len(), "item", "items"),
            sum(&bin)
        ));
        ops.push(Op::Apply { action: Action::RemoveItems { label: label.clone(), mode: m, items: bin.iter().map(remove::Spec::from).collect(), admin: false } });
    }
    if !aside.is_empty() {
        lines.push(format!("\u{2022} Set aside {} ({}) in the quarantine folder (undo for 30 days)", plural(aside.len(), "item", "items"), sum(&aside)));
        ops.push(Op::Apply { action: Action::RemoveItems { label: label.clone(), mode: Mode::Quarantine, items: aside.iter().map(remove::Spec::from).collect(), admin: false } });
    }
    if !admin.is_empty() {
        lines.push(format!("\u{2022} Delete {} ({}) for good. Windows will ask for admin approval.", plural(admin.len(), "Windows leftover", "Windows leftovers"), sum(&admin)));
        ops.push(Op::Apply {
            action: Action::RemoveItems { label: "Windows leftovers".into(), mode: Mode::Permanent, items: admin.iter().map(remove::Spec::from).collect(), admin: true },
        });
    }
    let all: Vec<&Item> = bin.iter().chain(&aside).chain(&admin).collect();
    let mut msg = format!("OneClick Optimizer will:\n\n{}\n", lines.join("\n"));
    msg.push_str("\nFirst items:\n");
    for it in all.iter().take(8) {
        msg.push_str(&format!("   {}  ({})\n", it.label, size_text(it.bytes, it.is_dir)));
    }
    if all.len() > 8 {
        msg.push_str(&format!("   \u{2026}and {} more\n", all.len() - 8));
    }
    for w in &warnings {
        msg.push_str(&format!("\n{w}\n"));
    }
    msg.push_str("\nEach item is checked again first: anything that changed since the scan is left alone.\n\nContinue?");
    if MessageBoxW(ui.hwnd, wide(&msg).as_ptr(), wide(APP_NAME).as_ptr(), MB_YESNO | MB_ICONQUESTION) != IDYES {
        return;
    }
    BUSY.with(|b| b.set(true));
    update_checks(ui);
    set_note("Removing\u{2026} each item is checked again first.", Tone::Muted);
    let target = ui.hwnd as usize;
    std::thread::spawn(move || {
        let path = journal_path();
        let before = Journal::load(&path).entries.len();
        let deferred = actions::execute(&path, ops, false);
        let mut extra = String::new();
        if !deferred.is_empty() {
            match elevate::run_elevated(&Plan { journal: path.clone(), ops: deferred }) {
                Ok(_) => {}
                Err(ElevateError::Cancelled) => extra = " Windows leftovers were skipped because admin approval was cancelled.".into(),
                Err(ElevateError::Failed(e)) => extra = format!(" Windows leftovers weren't removed: {e}."),
            }
        }
        let after = Journal::load(&path).entries;
        let new = &after[before.min(after.len())..];
        let msgs: Vec<String> = new.iter().map(|e| capitalise(&e.message)).collect();
        let good = new.iter().all(|e| e.ok) && extra.is_empty();
        let mut status = if msgs.is_empty() { "Nothing was removed.".to_string() } else { format!("\u{2714} {}.", msgs.join(". ")) };
        status.push_str(&extra);
        with_data(|d| d.status = Some((status, good)));
        unsafe { PostMessageW(target as HWND, WM_APP_APPLIED, 0, 0) };
    });
}

/// After removing: fold the removed rows away, then drop them from every
/// list and roll the "cleared" number up.
pub(super) unsafe fn applied(ui: &Ui) {
    BUSY.with(|b| b.set(false));
    let rows: Vec<Row> = ROWS.with(|r| r.borrow().iter().map(|ri| ri.row).collect());
    let t = tab();
    let (gone_rows, gone_bytes) = with_data(|d| {
        let mut gone = Vec::new();
        let mut bytes = 0;
        if let Some(list) = t.list().and_then(|i| d.disk.lists[i].as_ref()) {
            for (i, r) in rows.iter().enumerate() {
                if let Row::Store(k) = r {
                    if let Some(it) = list.get(*k) {
                        if !it.path.exists() && !it.info_only {
                            gone.push(i);
                            bytes += it.bytes;
                        }
                    }
                }
            }
        }
        (gone, bytes)
    });
    if let Some((status, good)) = with_data(|d| d.status.take()) {
        set_note(&status, if good { Tone::Good } else { Tone::Bad });
        RESULT.with(|r| *r.borrow_mut() = Some((status, good)));
    }
    if gone_bytes > 0 {
        let (from, to) = with_data(|d| {
            let from = d.disk.cleared;
            d.disk.cleared += gone_bytes;
            (from, d.disk.cleared)
        });
        if animations_on() {
            ROLL.with(|r| r.set(Some((from, to, Instant::now()))));
            SetTimer(ui.hwnd, TIMER_ROLL, 30, None);
            let g = geom(ui);
            let pill = pill_rect(ui, &g);
            CONFETTI.with(|c| *c.borrow_mut() = Some(crate::confetti::Burst::new(((pill.left + pill.right) / 2) as f32, ((pill.top + pill.bottom) / 2) as f32, ui.dpi as f32 / 96.0)));
            SetTimer(ui.hwnd, TIMER_FX, 30, None);
        }
        InvalidateRect(ui.hwnd, null(), 0);
    }
    if animations_on() && !gone_rows.is_empty() {
        FOLD.with(|f| *f.borrow_mut() = gone_rows);
        FOLDED.with(|f| f.set(0));
        SetTimer(ui.hwnd, TIMER_FOLD, 28, None);
    } else {
        finish_fold(ui);
    }
}

/// One row folds away per tick (the first 30; any rest go at once).
pub(super) unsafe fn fold_tick(ui: &Ui) {
    let next = FOLD.with(|f| {
        let mut f = f.borrow_mut();
        if f.is_empty() {
            None
        } else {
            Some(f.remove(0))
        }
    });
    let Some(i) = next else {
        KillTimer(ui.hwnd, TIMER_FOLD);
        finish_fold(ui);
        return;
    };
    let done = FOLDED.with(|f| f.replace(f.get() + 1));
    if done >= 30 {
        FOLD.with(|f| f.borrow_mut().clear());
    }
    let at = i - done.min(i);
    send(ui.list, LVM_DELETEITEM, at, 0);
    ROWS.with(|r| {
        let mut r = r.borrow_mut();
        if at < r.len() {
            r.remove(at);
        }
    });
}

unsafe fn finish_fold(ui: &Ui) {
    with_data(|d| {
        for list in d.disk.lists.iter_mut().flatten() {
            list.retain(|it| it.info_only || it.path.exists());
        }
    });
    render_list(ui);
    if let Some((status, good)) = RESULT.with(|r| r.borrow_mut().take()) {
        set_note(&status, if good { Tone::Good } else { Tone::Bad });
    }
    for h in ui.st_tabs {
        InvalidateRect(h, null(), 0);
    }
}

// ----------------------------------------------------------- staggered rows

/// Rows enter one after another when a scan has just finished.
pub(super) fn take_stagger() -> bool {
    with_data(|d| std::mem::replace(&mut d.disk.stagger, false))
}

pub(super) unsafe fn start_stagger(ui: &Ui, queue: Vec<(Vec<String>, bool, bool)>, first: i32) {
    QUEUE.with(|q| *q.borrow_mut() = queue);
    QUEUE_NEXT.with(|n| n.set(first));
    SetTimer(ui.hwnd, TIMER_ROWS, 34, None);
}

pub(super) fn stop_stagger() {
    QUEUE.with(|q| q.borrow_mut().clear());
}

pub(super) unsafe fn stagger_tick(ui: &Ui) {
    let at = QUEUE_NEXT.with(Cell::get);
    // The first dozen rows come in one by one, the rest all at once.
    let batch = if at < 14 { 1 } else { usize::MAX };
    let rows: Vec<(Vec<String>, bool, bool)> = QUEUE.with(|q| {
        let mut q = q.borrow_mut();
        let n = batch.min(q.len());
        q.drain(..n).collect()
    });
    if rows.is_empty() {
        KillTimer(ui.hwnd, TIMER_ROWS);
        update_checks(ui);
        return;
    }
    if rows.len() > 1 {
        send(ui.list, WM_SETREDRAW, 0, 0);
    }
    for (k, (cells, checked, checkable)) in rows.iter().enumerate() {
        lv_add(ui.list, at + k as i32, cells, *checked, *checkable);
    }
    if rows.len() > 1 {
        send(ui.list, WM_SETREDRAW, 1, 0);
        InvalidateRect(ui.list, null(), 1);
    }
    QUEUE_NEXT.with(|n| n.set(at + rows.len() as i32));
}

// -------------------------------------------------------------- painting

fn pill_rect(ui: &Ui, g: &Geom) -> RECT {
    let r = g.right - s(ui, 118) - s(ui, 14) - s(ui, 112) - s(ui, 10);
    rect(r - s(ui, 210), g.title.top + s(ui, 2), r, g.title.top + s(ui, 38))
}

/// Rect of the "Export list" link (left of Rescan).
pub(super) fn export_rect(ui: &Ui, g: &Geom) -> RECT {
    let r = g.right - s(ui, 118) - s(ui, 14);
    rect(r - s(ui, 112), g.title.top + s(ui, 2), r, g.title.top + s(ui, 38))
}

fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// The cleared number as it rolls (the changed digits slide into place).
unsafe fn draw_rolling(hdc: HDC, from: &str, to: &str, p: f32, rc: RECT, font: HFONT, color: Rgb) {
    use windows_sys::Win32::Graphics::Gdi::{IntersectClipRect, RestoreDC, SaveDC};
    let n = from.chars().count().max(to.chars().count());
    let pad = |s: &str| format!("{}{s}", " ".repeat(n - s.chars().count()));
    let (a, b): (Vec<char>, Vec<char>) = (pad(from).chars().collect(), pad(to).chars().collect());
    let widths: Vec<i32> = b.iter().map(|c| text_width(hdc, &c.to_string(), font)).collect();
    let total: i32 = widths.iter().sum();
    let h = rc.bottom - rc.top;
    let mut x = rc.right - total;
    for i in 0..n {
        let cell = rect(x, rc.top, x + widths[i], rc.bottom);
        if a[i] == b[i] || p >= 1.0 {
            text(hdc, &b[i].to_string(), cell, font, color, DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX);
        } else {
            // Rightmost digits move a little later, like an odometer.
            let q = ease_out((p * 1.25 - (n - 1 - i) as f32 * 0.04).clamp(0.0, 1.0));
            let saved = SaveDC(hdc);
            IntersectClipRect(hdc, cell.left, cell.top, cell.right, cell.bottom);
            let up = (q * h as f32) as i32;
            text(hdc, &a[i].to_string(), rect(cell.left, cell.top - up, cell.right, cell.bottom - up), font, color, DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX);
            text(hdc, &b[i].to_string(), rect(cell.left, cell.top + h - up, cell.right, cell.bottom + h - up), font, color, DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX);
            RestoreDC(hdc, saved);
        }
        x += widths[i];
    }
}

pub(super) unsafe fn roll_tick(ui: &Ui) {
    let done = ROLL.with(|r| r.get().is_none_or(|(_, _, t0)| t0.elapsed().as_millis() > 1100));
    if done {
        ROLL.with(|r| r.set(None));
        KillTimer(ui.hwnd, TIMER_ROLL);
    }
    let g = geom(ui);
    let pill = pill_rect(ui, &g);
    InvalidateRect(ui.hwnd, &pill, 0);
}

/// Extra painting for the Disk space page (under the list and around it).
pub(super) unsafe fn paint(ui: &Ui, hdc: HDC, g: &Geom) {
    // Segmented tab strip; the selected tab's pill uses radius 10 - 3 padding (concentric).
    Gfx::new(hdc).fill_round(&g.tabs, s(ui, 10) as f32, TRACK, None);
    // "Cleared today" pill with the rolling number.
    let cleared = with_data(|d| d.disk.cleared);
    if cleared > 0 || ROLL.with(Cell::get).is_some() {
        let pill = pill_rect(ui, g);
        let gfx = Gfx::new(hdc);
        gfx.fill_round(&pill, s(ui, 18) as f32, CARD, Some(BORDER));
        gfx.dot((pill.left + s(ui, 18)) as f32, ((pill.top + pill.bottom) / 2) as f32, s(ui, 5) as f32, GOOD);
        drop(gfx);
        // The Recycle Bin and the quarantine folder free the space later, so "removed", not "freed".
        text(hdc, "Removed today", rect(pill.left + s(ui, 30), pill.top, pill.right - s(ui, 90), pill.bottom), ui.f.small, MUTED, DT_SINGLELINE | DT_VCENTER);
        let num = rect(pill.right - s(ui, 104), pill.top, pill.right - s(ui, 14), pill.bottom);
        match ROLL.with(Cell::get) {
            Some((from, to, t0)) => {
                let p = (t0.elapsed().as_millis() as f32 / 900.0).min(1.0);
                draw_rolling(hdc, &crate::util::fmt_bytes(from), &crate::util::fmt_bytes(to), p, num, ui.f.bold, GOOD);
            }
            None => text(hdc, &crate::util::fmt_bytes(cleared), num, ui.f.bold, GOOD, DT_SINGLELINE | DT_VCENTER | DT_RIGHT),
        }
    }
}

/// Soft layered shadow and a see-through border around the list card.
pub(super) unsafe fn card_frame(ui: &Ui, hdc: HDC, g: &Geom) {
    let gfx = Gfx::new(hdc);
    let c = rect(g.card.left - 1, g.card.top - 1, g.card.right + 1, g.card.bottom + 1);
    let r = s(ui, 10) as f32;
    // Stacked faint shadows, growing offset and spread (lighter than one big blur).
    for (dy, spread, alpha) in [(s(ui, 10), s(ui, 6), 6u8), (s(ui, 4), s(ui, 2), 9), (s(ui, 1), 0, 14)] {
        gfx.fill_round_argb(&rect(c.left - spread, c.top + dy - spread / 2, c.right + spread, c.bottom + dy + spread), r + spread as f32, (alpha as u32) << 24 | 0x0F172A, None);
    }
    gfx.fill_round_argb(&c, r, 0xFF00_0000 | 0xFFFFFF, Some(0x1F0F_172A));
}

/// Grey rows where the list will be, with a light band sweeping across.
pub(super) unsafe fn skeleton(ui: &Ui, hdc: HDC, g: &Geom) {
    let gfx = Gfx::new(hdc);
    let c = g.card;
    let row = s(ui, 34);
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis()) as f32;
    let span = (c.right - c.left) as f32;
    let band_w = span * 0.25;
    let band_x = c.left as f32 - band_w + (ms % 1400.0) / 1400.0 * (span + band_w);
    let widths = [0.42f32, 0.30, 0.36, 0.25, 0.39, 0.33, 0.28, 0.40, 0.31, 0.35, 0.27, 0.37];
    let mut y = c.top + s(ui, 16);
    let mut i = 0;
    while y + row < c.bottom - s(ui, 8) {
        let h = s(ui, 12);
        let ty = y + (row - h) / 2;
        let w = (span * widths[i % widths.len()]) as i32;
        let bars = [rect(c.left + s(ui, 18), ty, c.left + s(ui, 18) + w, ty + h), rect(c.left + (span * 0.52) as i32, ty, c.left + (span * 0.52) as i32 + s(ui, 64), ty + h), rect(c.right - s(ui, 260), ty, c.right - s(ui, 40), ty + h)];
        for b in bars {
            gfx.fill_round(&b, (h / 2) as f32, TRACK, None);
            // The shimmer only shows over the bars.
            let l = (band_x as i32).max(b.left);
            let r = ((band_x + band_w) as i32).min(b.right);
            if r > l {
                gfx.fill_round_argb(&rect(l, b.top, r, b.bottom), (h / 2) as f32, 0x70FF_FFFF, None);
            }
        }
        y += row;
        i += 1;
    }
}

/// Is the list hidden behind placeholders right now?
pub(super) fn showing_skeleton() -> bool {
    let t = tab();
    with_data(|d| d.disk.busy[t.idx()] && !has_data(&d.disk, t))
}

// ---------------------------------------------------------------- buttons

pub(super) unsafe fn draw_tab(ui: &Ui, d: &DrawItem, t: Tab) {
    let rc = d.rc;
    let hdc = d.hdc;
    fill(hdc, &rc, TRACK);
    let chosen = tab() == t;
    let hover = hovered(d.hwnd_item);
    let gfx = Gfx::new(hdc);
    if chosen {
        // Two faint shadows lift the chosen tab.
        gfx.fill_round_argb(&rect(rc.left, rc.top + s(ui, 1), rc.right, rc.bottom + s(ui, 1)), s(ui, 7) as f32, 0x140F_172A, None);
        gfx.fill_round(&rc, s(ui, 7) as f32, CARD, None);
    } else if hover {
        gfx.fill_round(&rc, s(ui, 7) as f32, (236, 241, 246), None);
    }
    drop(gfx);
    let (sub, busy) = with_data(|d| {
        let busy = d.disk.busy[t.idx()];
        let sub = match t.list() {
            None => d.disk.map.as_ref().map(|m| {
                let used: u64 = m.drives.iter().map(|x| x.total.saturating_sub(x.free)).sum();
                format!("{} used", crate::util::fmt_bytes(used))
            }),
            Some(i) => d.disk.lists[i].as_ref().map(|v| if v.is_empty() { "all clear".to_string() } else { crate::util::fmt_bytes(list_bytes(v)) }),
        };
        (sub, busy)
    });
    let sub = if busy { "looking\u{2026}".to_string() } else { sub.unwrap_or_default() };
    let label = t.label();
    let lw = text_width(hdc, label, ui.f.bold);
    let sw = if sub.is_empty() { 0 } else { text_width(hdc, &sub, ui.f.small) + s(ui, 8) };
    let x0 = (rc.left + rc.right) / 2 - (lw + sw) / 2;
    text(hdc, label, rect(x0, rc.top, x0 + lw + s(ui, 2), rc.bottom), ui.f.bold, if chosen { INK } else { MUTED }, DT_SINGLELINE | DT_VCENTER);
    if !sub.is_empty() {
        let color = if chosen && !busy && t != Tab::Map && sub != "all clear" { ACCENT_DOWN } else { MUTED };
        text(hdc, &sub, rect(x0 + lw + s(ui, 8), rc.top, rc.right, rc.bottom), ui.f.small, color, DT_SINGLELINE | DT_VCENTER);
    }
}

pub(super) unsafe fn draw_mode(ui: &Ui, d: &DrawItem) {
    let mode = crate::settings::load().storage_mode;
    let short = match mode {
        Mode::RecycleBin => "Recycle Bin",
        Mode::Quarantine => "Quarantine (30 days)",
        Mode::Permanent => "Deleted for good",
    };
    draw_link(d, BG, &format!("Removed items: {short} \u{25BE}"), &ui.f, DT_END_ELLIPSIS);
}

/// Rescan button: "Stop" while the shown tab scans.
pub(super) fn rescan_label() -> &'static str {
    if busy(tab()) {
        "Stop"
    } else {
        "Rescan"
    }
}

// ----------------------------------------------------------------- export

fn csv(s: &str) -> String {
    if s.contains([',', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// Writes the shown list to Documents\OneClick Optimizer and shows it in Explorer.
pub(super) unsafe fn export(ui: &Ui) {
    let t = tab();
    let now = crate::util::unix_now();
    let text = with_data(|d| {
        let mut out = String::new();
        match t.list() {
            None => {
                let map = d.disk.map.as_ref()?;
                out.push_str("Drive,Path,Bytes,Size,Files,Changed\r\n");
                for dm in &map.drives {
                    for f in &dm.folders {
                        out.push_str(&format!("{},{},{},{},{},{}\r\n", csv(&dm.root.display().to_string()), csv(&f.path.display().to_string()), f.bytes, crate::util::fmt_bytes(f.bytes), f.files, storage::fmt_day(f.newest)));
                        for c in &f.children {
                            out.push_str(&format!("{},{},{},{},{},{}\r\n", csv(&dm.root.display().to_string()), csv(&c.path.display().to_string()), c.bytes, crate::util::fmt_bytes(c.bytes), c.files, storage::fmt_day(c.newest)));
                        }
                    }
                    for f in &dm.biggest {
                        out.push_str(&format!("{},{},{},{},1,{}\r\n", csv(&dm.root.display().to_string()), csv(&f.path.display().to_string()), f.bytes, crate::util::fmt_bytes(f.bytes), storage::fmt_day(f.modified)));
                    }
                }
            }
            Some(i) => {
                let items = d.disk.lists[i].as_ref()?;
                out.push_str("#,Group,Path,Bytes,Size,Changed,Sure?,Ticked,What it is\r\n");
                for (n, it) in items.iter().enumerate() {
                    out.push_str(&format!(
                        "{},{},{},{},{},{},{},{},{}\r\n",
                        n + 1,
                        csv(&it.group),
                        csv(&it.path.display().to_string()),
                        it.bytes,
                        crate::util::fmt_bytes(it.bytes),
                        storage::fmt_day(it.modified),
                        it.tier.label(),
                        if it.ticked { "yes" } else { "no" },
                        csv(&it.why)
                    ));
                }
            }
        }
        Some(out)
    });
    let Some(text) = text else {
        set_note("Nothing to export yet.", Tone::Muted);
        return;
    };
    let docs = storage::safety::reg_string(windows_sys::Win32::System::Registry::HKEY_CURRENT_USER, r"Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders", "Personal", 0)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| storage::Env::current().home.join("Documents"));
    let dir = docs.join("OneClick Optimizer");
    let file = dir.join(format!("{} {}.csv", t.label(), remove::batch_name(now)));
    // UTF-8 with a BOM so Excel shows names correctly.
    let r = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&file, [b"\xEF\xBB\xBF".as_slice(), text.as_bytes()].concat()));
    match r {
        Ok(()) => {
            set_note(&format!("Saved the list to {}.", file.display()), Tone::Good);
            let args = format!("/select,\"{}\"", file.display());
            windows_sys::Win32::UI::Shell::ShellExecuteW(ui.hwnd, wide("open").as_ptr(), wide("explorer.exe").as_ptr(), wide(&args).as_ptr(), null(), 1);
        }
        Err(e) => set_note(&format!("Couldn't save the list: {e}"), Tone::Bad),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_read_well() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(1204331), "1,204,331");
        assert_eq!(thousands(999), "999");
        assert_eq!(clock(125), "2:05");
        assert_eq!(csv("a,b"), "\"a,b\"");
        assert_eq!(csv("plain"), "plain");
        assert!((ease_out(1.0) - 1.0).abs() < 1e-6 && ease_out(0.0) == 0.0 && ease_out(0.5) > 0.5);
    }

    #[test]
    fn middle_columns_keep_their_width() {
        let w = fit_widths(&[360, 90, 130, 125, 420], 900);
        assert_eq!(&w[1..4], &[90, 130, 125]);
        assert_eq!(w.iter().sum::<i32>(), 900);
        assert!(w[0] < 360 && w[4] < 420);
    }
}
