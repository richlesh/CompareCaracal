//! Slint controller for CompareCaracal.
//!
//! Wires the main window (folder compare, sync dialog), the text diff windows
//! and the shared Glowing Cat dialogs (About, Splash, License Key, Settings)
//! to the compare engine in `comparecaracal-core` and to the persisted
//! [`Settings`](crate::license_mgr::Settings).
//!
//! Long operations (compare, sync) run on worker threads and report back over
//! a channel that a UI-thread timer drains, so no non-`Send` UI state crosses
//! threads.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::Duration;

use comparecaracal_core::compare::{Phase, Progress};
use comparecaracal_core::sync::{
    build_plan, execute, summarize, Action, ActionKind, DeleteMode, ExecOptions, ExecProgress,
    Report, Side, SyncMode,
};
use comparecaracal_core::textdiff::{
    diff_text, looks_binary, RowKind, TextDiff, TextDiffOptions, Whitespace,
};
use comparecaracal_core::{
    compare_dirs, CancelToken, CompareMode, CompareOptions, DiffResult, EntryKind, Filter, Meta,
    Newer, Status,
};
use slint::{ComponentHandle, ModelRc, SharedPixelBuffer, SharedString, VecModel};

use crate::license_mgr::Settings;

slint::include_modules!();

/// Largest file opened in the text diff window.
const MAX_TEXT_BYTES: u64 = 50 * 1024 * 1024;

/// Messages from worker threads to the UI thread.
enum Msg {
    Progress(Progress),
    CompareDone(Result<DiffResult, String>),
    SyncProgress(ExecProgress),
    SyncDone(Result<Report, String>),
}

struct Controller {
    settings: Settings,
    theme_before_settings: bool,
    font_index_before_settings: i32,
    /// The latest comparison.
    result: Option<Arc<DiffResult>>,
    /// Folders (relative paths) collapsed in the tree.
    collapsed: HashSet<PathBuf>,
    /// For each row shown, the index into `result.entries`.
    visible: Vec<usize>,
    cancel: Option<CancelToken>,
    tx: Sender<Msg>,
    plan: Vec<Action>,
    sync_cancel: Option<CancelToken>,
    diff_windows: Vec<(u64, TextDiffWindow)>,
    next_window_id: u64,
}

type Ctrl = Rc<RefCell<Controller>>;

pub fn run() -> Result<(), slint::PlatformError> {
    // macOS: install our own winit backend with Slint's default menu bar
    // disabled; see menu_macos.rs. Must happen before any window is created.
    #[cfg(target_os = "macos")]
    {
        let backend = i_slint_backend_winit::Backend::builder()
            .with_default_menu_bar(false)
            .build()?;
        slint::platform::set_platform(Box::new(backend))
            .expect("the Slint platform/backend must not be initialized yet");
    }

    let window = MainWindow::new()?;
    let (tx, rx) = channel::<Msg>();

    let ctrl: Ctrl = Rc::new(RefCell::new(Controller {
        settings: Settings::load(),
        theme_before_settings: true,
        font_index_before_settings: 0,
        result: None,
        collapsed: HashSet::new(),
        visible: Vec::new(),
        cancel: None,
        tx,
        plan: Vec::new(),
        sync_cancel: None,
        diff_windows: Vec::new(),
        next_window_id: 0,
    }));

    window.set_app_version(SharedString::from(env!("CARGO_PKG_VERSION")));
    #[cfg(not(target_os = "macos"))]
    window.set_use_slint_menubar(true);
    if let Some(icon) = load_app_icon() {
        window.set_app_icon(icon.clone());
        window.set_window_icon(icon);
    }

    let licensed = ctrl.borrow().settings.is_licensed();
    window.set_about_licensed(licensed);
    let dark = ctrl.borrow().settings.theme_is_dark();
    window.set_theme_dark(dark);
    window.set_settings_theme_index(if dark { 1 } else { 0 });
    {
        let idx = ctrl.borrow().settings.font_size_index();
        window.set_settings_font_index(idx);
        apply_font_index(&window, idx);
    }
    apply_system_colors(&window);

    // Restore the last session, then let command-line arguments override it.
    {
        let c = ctrl.borrow();
        window.set_left_path(SharedString::from(c.settings.last_left.clone()));
        window.set_right_path(SharedString::from(c.settings.last_right.clone()));
        window.set_exclude_patterns(SharedString::from(c.settings.exclude_patterns.clone()));
        window.set_mode_index(c.settings.mode_index());
        window.set_show_hidden(c.settings.show_hidden);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut start_compare = false;
    let mut start_diff: Option<(PathBuf, PathBuf)> = None;
    if let Some(a) = args.first() {
        window.set_left_path(SharedString::from(a.clone()));
        if let Some(b) = args.get(1) {
            window.set_right_path(SharedString::from(b.clone()));
            let (pa, pb) = (Path::new(a), Path::new(b));
            if pa.is_file() && pb.is_file() {
                start_diff = Some((pa.to_path_buf(), pb.to_path_buf()));
            } else if pa.is_dir() && pb.is_dir() {
                start_compare = true;
            }
        }
    }

    wire_callbacks(&window, &ctrl);

    // Drain worker messages on the UI thread.
    let pump = slint::Timer::default();
    {
        let weak = window.as_weak();
        let ctrl = ctrl.clone();
        pump.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(40),
            move || {
                let Some(w) = weak.upgrade() else { return };
                // Collapse bursts of progress messages into the latest one.
                let mut last_progress = None;
                let mut last_sync_progress = None;
                while let Ok(msg) = rx.try_recv() {
                    match msg {
                        Msg::Progress(p) => last_progress = Some(p),
                        Msg::SyncProgress(p) => last_sync_progress = Some(p),
                        Msg::CompareDone(r) => on_compare_done(&ctrl, &w, r),
                        Msg::SyncDone(r) => on_sync_done(&ctrl, &w, r),
                    }
                }
                if let Some(p) = last_progress {
                    if w.get_busy() {
                        w.set_progress_text(SharedString::from(progress_text(p)));
                    }
                }
                if let Some(p) = last_sync_progress {
                    if w.get_sync_running() {
                        w.set_sync_progress(SharedString::from(format!(
                            "{} of {} actions, {} of {}",
                            p.actions_done,
                            p.actions_total,
                            format_bytes(p.bytes_done),
                            format_bytes(p.bytes_total)
                        )));
                    }
                }
            },
        );
    }

    #[cfg(target_os = "macos")]
    let _macos_menu = crate::menu_macos::install(&window);

    let splash_timer = slint::Timer::default();
    if !licensed {
        window.set_show_splash(true);
        let handle = window.as_weak();
        splash_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(20),
            move || {
                if let Some(w) = handle.upgrade() {
                    w.set_show_splash(false);
                }
            },
        );
    }

    if let Some((a, b)) = start_diff {
        open_text_diff(&ctrl, &window, &a, &b);
    } else if start_compare {
        start_compare_run(&ctrl, &window);
    }

    window.run()
}

fn progress_text(p: Progress) -> String {
    match p.phase {
        Phase::Scanning => "Scanning folders…".to_string(),
        Phase::Comparing => format!("Comparing contents: {} of {}", p.done, p.total),
    }
}

/// Register every UI callback against the controller.
fn wire_callbacks(window: &MainWindow, ctrl: &Ctrl) {
    // ---- Compare ----
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_compare(move || {
            if let Some(w) = h.upgrade() {
                start_compare_run(&ctrl, &w);
            }
        });
    }
    {
        let ctrl = ctrl.clone();
        window.on_cancel_compare(move || {
            if let Some(t) = &ctrl.borrow().cancel {
                t.cancel();
            }
        });
    }
    {
        let h = window.as_weak();
        window.on_browse_left(move || {
            if let Some(w) = h.upgrade() {
                if let Some(p) = pick_folder(w.get_left_path().as_str()) {
                    w.set_left_path(SharedString::from(p));
                }
            }
        });
    }
    {
        let h = window.as_weak();
        window.on_browse_right(move || {
            if let Some(w) = h.upgrade() {
                if let Some(p) = pick_folder(w.get_right_path().as_str()) {
                    w.set_right_path(SharedString::from(p));
                }
            }
        });
    }
    {
        let h = window.as_weak();
        window.on_swap_sides(move || {
            if let Some(w) = h.upgrade() {
                let (l, r) = (w.get_left_path(), w.get_right_path());
                w.set_left_path(r);
                w.set_right_path(l);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_filter_changed(move || {
            if let Some(w) = h.upgrade() {
                rebuild_rows(&ctrl, &w);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_toggle_dir(move |i| {
            if let Some(w) = h.upgrade() {
                toggle_dir(&ctrl, &w, i);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_row_double_clicked(move |i| {
            if let Some(w) = h.upgrade() {
                row_activated(&ctrl, &w, i);
            }
        });
    }

    // ---- Sync ----
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_open_sync(move || {
            if let Some(w) = h.upgrade() {
                open_sync_dialog(&ctrl, &w);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_sync_mode_changed(move || {
            if let Some(w) = h.upgrade() {
                refresh_plan(&ctrl, &w);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_plan_toggled(move |i, checked| {
            if let Some(w) = h.upgrade() {
                {
                    let mut c = ctrl.borrow_mut();
                    if let Some(a) = c.plan.get_mut(i as usize) {
                        a.selected = checked;
                    }
                }
                update_sync_summary(&ctrl, &w);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_sync_run(move || {
            if let Some(w) = h.upgrade() {
                start_sync(&ctrl, &w);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_sync_cancel(move || {
            if let Some(w) = h.upgrade() {
                if w.get_sync_running() {
                    if let Some(t) = &ctrl.borrow().sync_cancel {
                        t.cancel();
                    }
                } else {
                    w.set_show_sync(false);
                }
            }
        });
    }

    // ---- Dialogs ----
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_open_settings(move || {
            if let Some(w) = h.upgrade() {
                open_settings_dialog(&ctrl, &w);
            }
        });
    }
    window.on_quit(|| {
        let _ = slint::quit_event_loop();
    });
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_open_license(move || {
            if let Some(w) = h.upgrade() {
                open_license_dialog(&ctrl, &w);
            }
        });
    }
    {
        let h = window.as_weak();
        window.on_open_about(move || {
            if let Some(w) = h.upgrade() {
                w.set_show_about(true);
            }
        });
    }
    window.on_open_url(|url| {
        let _ = webbrowser_open(&url);
    });
    {
        let h = window.as_weak();
        window.on_about_ok(move || {
            if let Some(w) = h.upgrade() {
                w.set_show_about(false);
            }
        });
    }
    {
        let h = window.as_weak();
        window.on_splash_dismiss(move || {
            if let Some(w) = h.upgrade() {
                w.set_show_splash(false);
            }
        });
    }
    {
        let h = window.as_weak();
        window.on_license_cancel(move || {
            if let Some(w) = h.upgrade() {
                w.set_show_license(false);
            }
        });
    }
    {
        let h = window.as_weak();
        window.on_license_key_edited(move || {
            if let Some(w) = h.upgrade() {
                let formatted = crate::license_mgr::format_key(&w.get_license_key());
                if formatted != w.get_license_key().as_str() {
                    w.set_license_key(SharedString::from(formatted.clone()));
                    w.set_license_key_cursor_serial(w.get_license_key_cursor_serial() + 1);
                }
                let valid = crate::license_mgr::is_valid(&formatted, &w.get_license_email());
                w.set_license_valid(valid);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_license_save(move || {
            if let Some(w) = h.upgrade() {
                license_save(&ctrl, &w);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_settings_cancel(move || {
            if let Some(w) = h.upgrade() {
                let prev = ctrl.borrow().theme_before_settings;
                set_theme_everywhere(&ctrl, &w, prev);
                w.set_settings_theme_index(if prev { 1 } else { 0 });
                let font_prev = ctrl.borrow().font_index_before_settings;
                w.set_settings_font_index(font_prev);
                apply_font_index(&w, font_prev);
                sync_font_to_diff_windows(&ctrl, &w);
                w.set_show_settings(false);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_settings_save(move || {
            if let Some(w) = h.upgrade() {
                settings_save(&ctrl, &w);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_theme_changed(move |idx| {
            if let Some(w) = h.upgrade() {
                set_theme_everywhere(&ctrl, &w, idx != 0);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_font_size_changed(move |idx| {
            if let Some(w) = h.upgrade() {
                apply_font_index(&w, idx);
                sync_font_to_diff_windows(&ctrl, &w);
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Compare
// ---------------------------------------------------------------------------

fn compare_options(w: &MainWindow) -> CompareOptions {
    let exclude: Vec<String> = w
        .get_exclude_patterns()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    CompareOptions {
        mode: match w.get_mode_index() {
            1 => CompareMode::Hash,
            2 => CompareMode::Bytes,
            _ => CompareMode::Metadata,
        },
        filter: Filter {
            include: Vec::new(),
            exclude,
            show_hidden: w.get_show_hidden(),
        },
        ..Default::default()
    }
}

/// Strip surrounding quotes and expand a leading `~`.
fn clean_path(s: &str) -> PathBuf {
    let t = s.trim().trim_matches('"');
    if let Some(rest) = t.strip_prefix('~') {
        if rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\') {
            if let Some(home) = dirs::home_dir() {
                return home.join(rest.trim_start_matches(['/', '\\']));
            }
        }
    }
    PathBuf::from(t)
}

fn start_compare_run(ctrl: &Ctrl, w: &MainWindow) {
    if w.get_busy() {
        return;
    }
    let left = clean_path(w.get_left_path().as_str());
    let right = clean_path(w.get_right_path().as_str());
    if left.as_os_str().is_empty() || right.as_os_str().is_empty() {
        w.set_status(SharedString::from("Choose a left and a right folder."));
        return;
    }
    // Two files go straight to the text diff.
    if left.is_file() && right.is_file() {
        open_text_diff(ctrl, w, &left, &right);
        return;
    }
    let opts = compare_options(w);

    // Remember the session.
    {
        let mut c = ctrl.borrow_mut();
        c.settings
            .remember(&left.to_string_lossy(), &right.to_string_lossy());
        c.settings.exclude_patterns = w.get_exclude_patterns().to_string();
        c.settings.compare_mode = Settings::mode_from_index(w.get_mode_index());
        c.settings.show_hidden = w.get_show_hidden();
        let _ = c.settings.save();
    }

    let cancel = CancelToken::new();
    let tx = {
        let mut c = ctrl.borrow_mut();
        c.cancel = Some(cancel.clone());
        c.tx.clone()
    };
    w.set_busy(true);
    w.set_status(SharedString::new());
    w.set_progress_text(SharedString::from("Scanning folders…"));
    std::thread::spawn(move || {
        let progress_tx = tx.clone();
        let res = compare_dirs(&left, &right, &opts, &cancel, &move |p| {
            // Throttle: every 32nd item and the last one.
            if p.done % 32 == 0 || p.done == p.total {
                let _ = progress_tx.send(Msg::Progress(p));
            }
        });
        let _ = tx.send(Msg::CompareDone(res.map_err(|e| e.to_string())));
    });
}

fn on_compare_done(ctrl: &Ctrl, w: &MainWindow, r: Result<DiffResult, String>) {
    w.set_busy(false);
    ctrl.borrow_mut().cancel = None;
    match r {
        Ok(res) => {
            let c = res.counts();
            let mut summary = if res.is_identical() {
                "The folders are identical.".to_string()
            } else {
                format!(
                    "{} different, {} left only, {} right only, {} identical",
                    c.different + c.mismatch,
                    c.left_only,
                    c.right_only,
                    c.identical
                )
            };
            if c.error > 0 {
                summary.push_str(&format!(", {} could not be read", c.error));
            }
            if !res.errors.is_empty() {
                summary.push_str(&format!(" ({} entries unreadable)", res.errors.len()));
            }
            w.set_summary(SharedString::from(summary));
            let mut cm = ctrl.borrow_mut();
            cm.result = Some(Arc::new(res));
            cm.collapsed.clear();
            drop(cm);
            w.set_selected_row(-1);
            rebuild_rows(ctrl, w);
        }
        Err(e) => {
            if e == "operation cancelled" {
                w.set_status(SharedString::from("Compare cancelled."));
            } else {
                w.set_status(SharedString::from(format!("Compare failed: {e}")));
            }
        }
    }
}

fn status_kind(e: &comparecaracal_core::DiffEntry) -> (i32, &'static str) {
    match e.status {
        Status::Identical => (0, "Same"),
        Status::Different => (1, "Different"),
        Status::LeftOnly => (2, "Left only"),
        Status::RightOnly => (3, "Right only"),
        Status::TypeMismatch => (4, "Type differs"),
        Status::Error => (5, "Error"),
    }
}

fn passes_filter(status: Status, filter: i32) -> bool {
    match filter {
        1 => status != Status::Identical,
        2 => status == Status::LeftOnly,
        3 => status == Status::RightOnly,
        4 => status == Status::Identical,
        _ => true,
    }
}

/// Recompute the visible rows from the comparison, the filter and the
/// collapsed folders.
fn rebuild_rows(ctrl: &Ctrl, w: &MainWindow) {
    let (result, collapsed) = {
        let c = ctrl.borrow();
        (c.result.clone(), c.collapsed.clone())
    };
    let Some(result) = result else {
        w.set_rows(ModelRc::new(VecModel::<FolderRow>::default()));
        return;
    };
    let filter = w.get_filter_index();

    // Folders that contain at least one matching entry stay visible.
    let mut keep_dirs: HashSet<&Path> = HashSet::new();
    if filter != 0 {
        for e in result.entries.iter().filter(|e| !e.is_dir()) {
            if passes_filter(e.status, filter) {
                for a in e.rel.ancestors().skip(1) {
                    if !a.as_os_str().is_empty() {
                        keep_dirs.insert(a);
                    }
                }
            }
        }
    }

    let mut visible = Vec::new();
    let mut rows = Vec::new();
    for (i, e) in result.entries.iter().enumerate() {
        let hidden_by_collapse = e
            .rel
            .ancestors()
            .skip(1)
            .any(|a| !a.as_os_str().is_empty() && collapsed.contains(a));
        if hidden_by_collapse {
            continue;
        }
        let shown = if e.is_dir() {
            filter == 0 || keep_dirs.contains(e.rel.as_path()) || passes_filter(e.status, filter)
        } else {
            passes_filter(e.status, filter)
        };
        if !shown {
            continue;
        }
        visible.push(i);
        let (kind, label) = status_kind(e);
        let side = |m: &Option<Meta>| -> (String, String) {
            match m {
                Some(m) if m.kind == EntryKind::File => (
                    format_bytes(m.size),
                    m.mtime.map(format_time).unwrap_or_default(),
                ),
                Some(m) => (String::new(), m.mtime.map(format_time).unwrap_or_default()),
                None => (String::new(), String::new()),
            }
        };
        let (ls, lt) = side(&e.left);
        let (rs, rt) = side(&e.right);
        rows.push(FolderRow {
            name: SharedString::from(
                e.rel
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
            depth: e.rel.components().count() as i32 - 1,
            is_dir: e.is_dir(),
            expanded: !collapsed.contains(e.rel.as_path()),
            status: SharedString::from(label),
            kind,
            newer: match e.newer {
                Some(Newer::Left) => 1,
                Some(Newer::Right) => 2,
                None => 0,
            },
            left_size: SharedString::from(ls),
            left_time: SharedString::from(lt),
            right_size: SharedString::from(rs),
            right_time: SharedString::from(rt),
        });
    }
    ctrl.borrow_mut().visible = visible;
    w.set_selected_row(-1);
    w.set_rows(ModelRc::new(VecModel::from(rows)));
}

fn toggle_dir(ctrl: &Ctrl, w: &MainWindow, row: i32) {
    let rel = {
        let c = ctrl.borrow();
        let Some(result) = &c.result else { return };
        let Some(&idx) = c.visible.get(row as usize) else {
            return;
        };
        result.entries[idx].rel.clone()
    };
    {
        let mut c = ctrl.borrow_mut();
        if !c.collapsed.remove(&rel) {
            c.collapsed.insert(rel);
        }
    }
    rebuild_rows(ctrl, w);
}

fn row_activated(ctrl: &Ctrl, w: &MainWindow, row: i32) {
    let (entry, left, right) = {
        let c = ctrl.borrow();
        let Some(result) = &c.result else { return };
        let Some(&idx) = c.visible.get(row as usize) else {
            return;
        };
        let e = result.entries[idx].clone();
        (e, result.left_root.clone(), result.right_root.clone())
    };
    if entry.is_dir() {
        toggle_dir(ctrl, w, row);
        return;
    }
    let is_file = |m: &Option<Meta>| m.as_ref().map(|m| m.kind == EntryKind::File);
    match (is_file(&entry.left), is_file(&entry.right)) {
        (Some(true), Some(true)) | (Some(true), None) | (None, Some(true)) => {
            open_text_diff(ctrl, w, &left.join(&entry.rel), &right.join(&entry.rel));
        }
        _ => w.set_status(SharedString::from("Only files can be compared in detail.")),
    }
}

// ---------------------------------------------------------------------------
// Text diff windows
// ---------------------------------------------------------------------------

/// A text file read for comparison.
struct LoadedText {
    text: String,
    /// False when the file is not valid UTF-8. It is shown with replacement
    /// characters and never written back, which would corrupt it.
    utf8: bool,
}

fn read_text_file(p: &Path) -> Result<LoadedText, String> {
    let md = std::fs::metadata(p).map_err(|e| format!("{}: {e}", p.display()))?;
    if md.len() > MAX_TEXT_BYTES {
        return Err(format!(
            "{} is too large to show as text ({}).",
            p.display(),
            format_bytes(md.len())
        ));
    }
    let bytes = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
    if looks_binary(&bytes) {
        return Err(format!("{} looks like a binary file.", p.display()));
    }
    Ok(match String::from_utf8(bytes) {
        Ok(text) => LoadedText { text, utf8: true },
        Err(e) => LoadedText {
            text: String::from_utf8_lossy(e.as_bytes()).into_owned(),
            utf8: false,
        },
    })
}

/// Open the diff of two paths. A side whose file does not exist (but whose
/// path is given) is shown empty and is created if the user copies into it.
fn open_text_diff(ctrl: &Ctrl, main: &MainWindow, left: &Path, right: &Path) {
    let load = |p: &Path| -> Result<Option<LoadedText>, String> {
        if p.exists() {
            read_text_file(p).map(Some)
        } else {
            Ok(None)
        }
    };
    let (l, r) = match (load(left), load(right)) {
        (Ok(l), Ok(r)) => (l, r),
        (Err(e), _) | (_, Err(e)) => {
            main.set_status(SharedString::from(e));
            return;
        }
    };
    if l.is_none() && r.is_none() {
        main.set_status(SharedString::from("Neither file exists."));
        return;
    }
    show_diff_window(ctrl, main, left, right, l, r);
}

struct DiffState {
    left: String,
    right: String,
    left_path: PathBuf,
    right_path: PathBuf,
    diff: TextDiff,
    /// Hunk most recently navigated to.
    current: Option<usize>,
    dirty_left: bool,
    dirty_right: bool,
    /// Earlier (left, right, dirty_left, dirty_right) states for Undo.
    history: Vec<(String, String, bool, bool)>,
}

fn show_diff_window(
    ctrl: &Ctrl,
    main: &MainWindow,
    left_path: &Path,
    right_path: &Path,
    left: Option<LoadedText>,
    right: Option<LoadedText>,
) {
    let win = match TextDiffWindow::new() {
        Ok(w) => w,
        Err(e) => {
            main.set_status(SharedString::from(format!("Could not open window: {e}")));
            return;
        }
    };
    let editable = left.as_ref().map(|t| t.utf8).unwrap_or(true)
        && right.as_ref().map(|t| t.utf8).unwrap_or(true);
    let title_of = |p: &Path, t: &Option<LoadedText>| {
        if t.is_some() {
            p.display().to_string()
        } else {
            format!("{} (missing)", p.display())
        }
    };
    win.set_theme_dark(main.get_theme_dark());
    win.set_base_font_size(main.get_base_font_size());
    win.set_window_icon(main.get_window_icon());
    win.set_mono(SharedString::from(mono_font()));
    win.set_editable(editable);
    win.set_left_title(SharedString::from(title_of(left_path, &left)));
    win.set_right_title(SharedString::from(title_of(right_path, &right)));
    win.set_window_title(SharedString::from(format!(
        "{} \u{2194} {}",
        short_name(&left_path.to_string_lossy()),
        short_name(&right_path.to_string_lossy())
    )));

    let state = Rc::new(RefCell::new(DiffState {
        left: left.map(|t| t.text).unwrap_or_default(),
        right: right.map(|t| t.text).unwrap_or_default(),
        left_path: left_path.to_path_buf(),
        right_path: right_path.to_path_buf(),
        diff: TextDiff::default(),
        current: None,
        dirty_left: false,
        dirty_right: false,
        history: Vec::new(),
    }));
    recompute_diff(&win, &state);
    if !editable {
        win.set_status(SharedString::from(
            "Not valid UTF-8: shown read-only so the file cannot be damaged.",
        ));
    }

    {
        let (w, st) = (win.as_weak(), state.clone());
        win.on_options_changed(move || {
            if let Some(w) = w.upgrade() {
                st.borrow_mut().current = None;
                recompute_diff(&w, &st);
            }
        });
    }
    {
        let (w, st) = (win.as_weak(), state.clone());
        win.on_next_diff(move || {
            if let Some(w) = w.upgrade() {
                step_hunk(&w, &st, true);
            }
        });
    }
    {
        let (w, st) = (win.as_weak(), state.clone());
        win.on_prev_diff(move || {
            if let Some(w) = w.upgrade() {
                step_hunk(&w, &st, false);
            }
        });
    }
    {
        let (w, st) = (win.as_weak(), state.clone());
        win.on_copy_hunk(move |hunk, to_right| {
            if let Some(w) = w.upgrade() {
                copy_hunk_ui(&w, &st, hunk as usize, to_right);
            }
        });
    }
    {
        let (w, st) = (win.as_weak(), state.clone());
        win.on_undo(move || {
            if let Some(w) = w.upgrade() {
                {
                    let mut s = st.borrow_mut();
                    if let Some((l, r, dl, dr)) = s.history.pop() {
                        s.left = l;
                        s.right = r;
                        s.dirty_left = dl;
                        s.dirty_right = dr;
                        s.current = None;
                    }
                }
                recompute_diff(&w, &st);
            }
        });
    }
    for to_left in [true, false] {
        let (w, st, ctrl, main) = (win.as_weak(), state.clone(), ctrl.clone(), main.as_weak());
        let handler = move || {
            let Some(w) = w.upgrade() else { return };
            let res = {
                let mut s = st.borrow_mut();
                let (path, text) = if to_left {
                    (s.left_path.clone(), s.left.clone())
                } else {
                    (s.right_path.clone(), s.right.clone())
                };
                let r = comparecaracal_core::merge::save_text(&path, &text);
                if r.is_ok() {
                    if to_left {
                        s.dirty_left = false;
                    } else {
                        s.dirty_right = false;
                    }
                }
                r.map(|_| path)
            };
            match res {
                Ok(path) => {
                    refresh_diff_flags(&w, &st);
                    w.set_status(SharedString::from(format!("Saved {}", path.display())));
                    // Refresh the folder view when this came from one.
                    if let Some(m) = main.upgrade() {
                        if ctrl.borrow().result.is_some() {
                            m.invoke_compare();
                        }
                    }
                }
                Err(e) => w.set_status(SharedString::from(format!("Save failed: {e}"))),
            }
        };
        if to_left {
            win.on_save_left(handler);
        } else {
            win.on_save_right(handler);
        }
    }

    let id = {
        let mut c = ctrl.borrow_mut();
        let id = c.next_window_id;
        c.next_window_id += 1;
        id
    };
    let forget = {
        let ctrl = ctrl.clone();
        move || {
            let ctrl = ctrl.clone();
            // Drop our handle on the next turn of the event loop; we may be
            // inside the window's own callback.
            slint::Timer::single_shot(Duration::from_millis(0), move || {
                ctrl.borrow_mut().diff_windows.retain(|(i, _)| *i != id);
            });
        }
    };
    {
        let (w, st, forget) = (win.as_weak(), state.clone(), forget.clone());
        win.window().on_close_requested(move || {
            let dirty = {
                let s = st.borrow();
                s.dirty_left || s.dirty_right
            };
            if dirty {
                if let Some(w) = w.upgrade() {
                    w.set_show_discard(true);
                }
                return slint::CloseRequestResponse::KeepWindowShown;
            }
            forget();
            slint::CloseRequestResponse::HideWindow
        });
    }
    {
        let w = win.as_weak();
        win.on_cancel_close(move || {
            if let Some(w) = w.upgrade() {
                w.set_show_discard(false);
            }
        });
    }
    {
        let (w, st) = (win.as_weak(), state.clone());
        win.on_discard_close(move || {
            {
                let mut s = st.borrow_mut();
                s.dirty_left = false;
                s.dirty_right = false;
            }
            if let Some(w) = w.upgrade() {
                w.set_show_discard(false);
                let _ = w.hide();
            }
            forget();
        });
    }
    if win.show().is_ok() {
        ctrl.borrow_mut().diff_windows.push((id, win));
    }
}

/// Copy one difference between the sides and mark the destination modified.
fn copy_hunk_ui(win: &TextDiffWindow, state: &Rc<RefCell<DiffState>>, hunk: usize, to_right: bool) {
    {
        let mut s = state.borrow_mut();
        let from = if to_right { Side::Left } else { Side::Right };
        let Some(lines) = comparecaracal_core::merge::copy_hunk(&s.diff, hunk, from) else {
            return;
        };
        let snapshot = (s.left.clone(), s.right.clone(), s.dirty_left, s.dirty_right);
        s.history.push(snapshot);
        if s.history.len() > 200 {
            s.history.remove(0);
        }
        if to_right {
            s.right = comparecaracal_core::merge::join_like(&lines, &s.right);
            s.dirty_right = true;
        } else {
            s.left = comparecaracal_core::merge::join_like(&lines, &s.left);
            s.dirty_left = true;
        }
        s.current = None;
    }
    recompute_diff(win, state);
}

fn refresh_diff_flags(win: &TextDiffWindow, state: &Rc<RefCell<DiffState>>) {
    let s = state.borrow();
    win.set_dirty_left(s.dirty_left);
    win.set_dirty_right(s.dirty_right);
    win.set_can_undo(!s.history.is_empty());
}

fn recompute_diff(win: &TextDiffWindow, state: &Rc<RefCell<DiffState>>) {
    let opts = TextDiffOptions {
        whitespace: match win.get_whitespace_index() {
            1 => Whitespace::Trim,
            2 => Whitespace::All,
            _ => Whitespace::Exact,
        },
        ignore_case: win.get_ignore_case(),
    };
    {
        let mut st = state.borrow_mut();
        let diff = diff_text(&st.left, &st.right, &opts);
        let mut hunk_at = std::collections::HashMap::new();
        for (i, h) in diff.hunks.iter().enumerate() {
            hunk_at.insert(h.start, i as i32);
        }
        let rows: Vec<DiffRow> = diff
            .rows
            .iter()
            .enumerate()
            .map(|(i, r)| to_diff_row(r, hunk_at.get(&i).copied().unwrap_or(-1)))
            .collect();
        win.set_diff_count(diff.hunks.len() as i32);
        win.set_status(SharedString::from(if diff.is_identical() {
            "The files are identical.".to_string()
        } else {
            match diff.hunks.len() {
                1 => "1 difference".to_string(),
                n => format!("{n} differences"),
            }
        }));
        win.set_rows(ModelRc::new(VecModel::from(rows)));
        st.diff = diff;
    }
    refresh_diff_flags(win, state);
}

fn step_hunk(win: &TextDiffWindow, state: &Rc<RefCell<DiffState>>, forward: bool) {
    let mut st = state.borrow_mut();
    let n = st.diff.hunks.len();
    if n == 0 {
        return;
    }
    let next = match (st.current, forward) {
        (None, true) => 0,
        (None, false) => n - 1,
        (Some(c), true) => (c + 1) % n,
        (Some(c), false) => (c + n - 1) % n,
    };
    st.current = Some(next);
    let row = st.diff.hunks[next].start;
    win.set_goto_row(row as i32);
    win.set_goto_serial(win.get_goto_serial() + 1);
    win.set_status(SharedString::from(format!(
        "Difference {} of {}",
        next + 1,
        n
    )));
}

fn expand_tabs(s: &str) -> String {
    s.replace('\t', "    ")
}

fn to_diff_row(r: &comparecaracal_core::textdiff::Row, hunk: i32) -> DiffRow {
    let seg_model = |line: &Option<comparecaracal_core::textdiff::Line>| -> ModelRc<DiffSeg> {
        let Some(l) = line else {
            return ModelRc::default();
        };
        if l.changed.is_empty() {
            return ModelRc::default();
        }
        let mut segs = Vec::new();
        let mut pos = 0usize;
        for ch in &l.changed {
            if ch.start > pos {
                segs.push(DiffSeg {
                    text: SharedString::from(expand_tabs(&l.text[pos..ch.start])),
                    changed: false,
                });
            }
            segs.push(DiffSeg {
                text: SharedString::from(expand_tabs(&l.text[ch.clone()])),
                changed: true,
            });
            pos = ch.end;
        }
        if pos < l.text.len() {
            segs.push(DiffSeg {
                text: SharedString::from(expand_tabs(&l.text[pos..])),
                changed: false,
            });
        }
        ModelRc::new(VecModel::from(segs))
    };
    DiffRow {
        kind: match r.kind {
            RowKind::Equal => 0,
            RowKind::Changed => 1,
            RowKind::LeftOnly => 2,
            RowKind::RightOnly => 3,
        },
        left_no: SharedString::from(
            r.left
                .as_ref()
                .map(|l| l.number.to_string())
                .unwrap_or_default(),
        ),
        right_no: SharedString::from(
            r.right
                .as_ref()
                .map(|l| l.number.to_string())
                .unwrap_or_default(),
        ),
        left_text: SharedString::from(
            r.left
                .as_ref()
                .map(|l| expand_tabs(&l.text))
                .unwrap_or_default(),
        ),
        right_text: SharedString::from(
            r.right
                .as_ref()
                .map(|l| expand_tabs(&l.text))
                .unwrap_or_default(),
        ),
        left_segs: seg_model(&r.left),
        right_segs: seg_model(&r.right),
        has_left: r.left.is_some(),
        has_right: r.right.is_some(),
        hunk,
    }
}

fn short_name(p: &str) -> String {
    Path::new(p)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.to_string())
}

/// Monospaced font family for the platform.
fn mono_font() -> &'static str {
    if cfg!(target_os = "macos") {
        "Menlo"
    } else if cfg!(target_os = "windows") {
        "Consolas"
    } else {
        "DejaVu Sans Mono"
    }
}

// ---------------------------------------------------------------------------
// Sync
// ---------------------------------------------------------------------------

fn sync_mode_for(index: i32) -> SyncMode {
    match index {
        1 => SyncMode::Mirror { from: Side::Right },
        2 => SyncMode::Update { from: Side::Left },
        3 => SyncMode::Update { from: Side::Right },
        4 => SyncMode::TwoWay,
        _ => SyncMode::Mirror { from: Side::Left },
    }
}

fn open_sync_dialog(ctrl: &Ctrl, w: &MainWindow) {
    if ctrl.borrow().result.is_none() || w.get_busy() {
        w.set_status(SharedString::from("Compare two folders first."));
        return;
    }
    w.set_sync_progress(SharedString::new());
    w.set_sync_running(false);
    refresh_plan(ctrl, w);
    w.set_show_sync(true);
}

fn describe_action(a: &Action) -> (String, i32) {
    let name = a.rel.display().to_string();
    match &a.kind {
        ActionKind::Copy { from: Side::Left } => (
            format!(
                "Copy left \u{2192} right   {name}   ({})",
                format_bytes(a.bytes)
            ),
            0,
        ),
        ActionKind::Copy { from: Side::Right } => (
            format!(
                "Copy right \u{2192} left   {name}   ({})",
                format_bytes(a.bytes)
            ),
            0,
        ),
        ActionKind::MakeDir { on } => (
            format!(
                "Create folder on {}   {name}",
                if *on == Side::Left { "left" } else { "right" }
            ),
            1,
        ),
        ActionKind::Delete { on } => (
            format!(
                "Delete from {}   {name}",
                if *on == Side::Left { "left" } else { "right" }
            ),
            2,
        ),
        ActionKind::Skip => (
            format!(
                "Skip   {name}   ({})",
                a.note.as_deref().unwrap_or("not synchronized")
            ),
            3,
        ),
    }
}

fn refresh_plan(ctrl: &Ctrl, w: &MainWindow) {
    let plan = {
        let c = ctrl.borrow();
        match &c.result {
            Some(r) => build_plan(r, sync_mode_for(w.get_sync_mode_index())),
            None => Vec::new(),
        }
    };
    let rows: Vec<PlanRow> = plan
        .iter()
        .map(|a| {
            let (text, kind) = describe_action(a);
            PlanRow {
                checked: a.selected,
                selectable: a.kind != ActionKind::Skip,
                text: SharedString::from(text),
                kind,
            }
        })
        .collect();
    ctrl.borrow_mut().plan = plan;
    w.set_plan_rows(ModelRc::new(VecModel::from(rows)));
    update_sync_summary(ctrl, w);
}

fn update_sync_summary(ctrl: &Ctrl, w: &MainWindow) {
    let s = summarize(&ctrl.borrow().plan);
    let trash = ctrl.borrow().settings.use_trash;
    let mut text = format!(
        "{} files to copy ({}), {} folders to create, {} to delete",
        s.copies,
        format_bytes(s.bytes),
        s.dirs,
        s.deletes
    );
    if s.skipped > 0 {
        text.push_str(&format!(", {} skipped", s.skipped));
    }
    if s.deletes > 0 {
        text.push_str(if trash {
            ". Deleted items go to the Trash."
        } else {
            ". Deleted items are removed permanently."
        });
    }
    w.set_sync_summary(SharedString::from(text));
    w.set_sync_has_deletes(s.deletes > 0);
}

fn start_sync(ctrl: &Ctrl, w: &MainWindow) {
    let (plan, result, delete_mode, tx) = {
        let c = ctrl.borrow();
        let Some(result) = c.result.clone() else {
            return;
        };
        (
            c.plan.clone(),
            result,
            if c.settings.use_trash {
                DeleteMode::Trash
            } else {
                DeleteMode::Permanent
            },
            c.tx.clone(),
        )
    };
    let s = summarize(&plan);
    if s.copies + s.dirs + s.deletes == 0 {
        w.set_show_sync(false);
        return;
    }
    let cancel = CancelToken::new();
    ctrl.borrow_mut().sync_cancel = Some(cancel.clone());
    w.set_sync_running(true);
    w.set_sync_progress(SharedString::from("Starting…"));
    std::thread::spawn(move || {
        let ptx = tx.clone();
        let res = execute(
            &plan,
            &result.left_root,
            &result.right_root,
            &ExecOptions { delete_mode },
            &cancel,
            &move |p| {
                let _ = ptx.send(Msg::SyncProgress(p));
            },
        );
        let _ = tx.send(Msg::SyncDone(res.map_err(|e| e.to_string())));
    });
}

fn on_sync_done(ctrl: &Ctrl, w: &MainWindow, r: Result<Report, String>) {
    w.set_sync_running(false);
    w.set_show_sync(false);
    ctrl.borrow_mut().sync_cancel = None;
    match r {
        Ok(rep) => {
            let mut msg = format!(
                "Synchronized: {} done, {} copied.",
                rep.succeeded,
                format_bytes(rep.bytes_copied)
            );
            if !rep.failed.is_empty() {
                let (p, e) = &rep.failed[0];
                msg = format!(
                    "{} actions failed. First: {}: {e}",
                    rep.failed.len(),
                    p.display()
                );
            }
            w.set_status(SharedString::from(msg));
        }
        Err(e) => {
            w.set_status(SharedString::from(if e == "operation cancelled" {
                "Synchronization stopped.".to_string()
            } else {
                format!("Synchronization failed: {e}")
            }));
        }
    }
    // Show the new state of the folders.
    start_compare_run(ctrl, w);
}

// ---------------------------------------------------------------------------
// Theme / fonts / system colors
// ---------------------------------------------------------------------------

fn apply_system_colors(w: &MainWindow) {
    if let Some(c) = crate::sys_colors::system_colors() {
        let theme = w.global::<Theme>();
        let col = |c: crate::sys_colors::Rgb| {
            slint::Brush::SolidColor(slint::Color::from_rgb_u8(c.r, c.g, c.b))
        };
        theme.set_sys_highlight(col(c.highlight));
        theme.set_sys_highlight_text(col(c.highlight_text));
        theme.set_sys_accent(col(c.accent));
        theme.set_has_sys_colors(true);
    }
}

fn apply_font_index(w: &MainWindow, index: i32) {
    let system_px = crate::sys_colors::system_font_size();
    let px = Settings {
        font_size: Settings::font_size_from_index(index),
        ..Default::default()
    }
    .font_size_px(system_px);
    w.set_base_font_size(px);
}

fn set_theme_everywhere(ctrl: &Ctrl, w: &MainWindow, dark: bool) {
    w.set_theme_dark(dark);
    for (_, d) in &ctrl.borrow().diff_windows {
        d.set_theme_dark(dark);
    }
}

fn sync_font_to_diff_windows(ctrl: &Ctrl, w: &MainWindow) {
    for (_, d) in &ctrl.borrow().diff_windows {
        d.set_base_font_size(w.get_base_font_size());
    }
}

// ---------------------------------------------------------------------------
// License dialog
// ---------------------------------------------------------------------------

fn open_license_dialog(ctrl: &Ctrl, w: &MainWindow) {
    let (email, key) = {
        let c = ctrl.borrow();
        (
            c.settings.license_email.clone(),
            crate::license_mgr::format_key(&c.settings.license_key),
        )
    };
    let valid = crate::license_mgr::is_valid(&key, &email);
    w.set_license_email(SharedString::from(email));
    w.set_license_key(SharedString::from(key));
    w.set_license_valid(valid);
    w.set_license_msg(SharedString::from(""));
    w.set_show_license(true);
}

fn license_save(ctrl: &Ctrl, w: &MainWindow) {
    let email = w.get_license_email().trim().to_string();
    let key = crate::license_mgr::normalize_key(&w.get_license_key());
    let result = {
        let mut c = ctrl.borrow_mut();
        c.settings.license_email = email;
        c.settings.license_key = key;
        c.settings.save()
    };
    match result {
        Ok(()) => {
            w.set_show_license(false);
            w.set_status(SharedString::from("License saved. Thank you!"));
            let licensed = ctrl.borrow().settings.is_licensed();
            w.set_about_licensed(licensed);
            if licensed {
                w.set_show_splash(false);
            }
        }
        Err(e) => {
            w.set_license_msg(SharedString::from(format!("Couldn't save settings: {e}")));
        }
    }
}

// ---------------------------------------------------------------------------
// Settings dialog
// ---------------------------------------------------------------------------

fn open_settings_dialog(ctrl: &Ctrl, w: &MainWindow) {
    let dark = ctrl.borrow().settings.theme_is_dark();
    w.set_settings_theme_index(if dark { 1 } else { 0 });
    set_theme_everywhere(ctrl, w, dark);
    ctrl.borrow_mut().theme_before_settings = dark;
    let font_idx = ctrl.borrow().settings.font_size_index();
    w.set_settings_font_index(font_idx);
    apply_font_index(w, font_idx);
    ctrl.borrow_mut().font_index_before_settings = font_idx;
    {
        let c = ctrl.borrow();
        w.set_settings_mode_index(c.settings.mode_index());
        w.set_settings_show_hidden(c.settings.show_hidden);
        w.set_settings_use_trash(c.settings.use_trash);
    }
    w.set_show_settings(true);
}

fn settings_save(ctrl: &Ctrl, w: &MainWindow) {
    let dark = w.get_settings_theme_index() != 0;
    let font_idx = w.get_settings_font_index();
    let result = {
        let mut c = ctrl.borrow_mut();
        c.settings.theme = if dark { "Dark".into() } else { "Light".into() };
        c.settings.font_size = Settings::font_size_from_index(font_idx);
        c.settings.compare_mode = Settings::mode_from_index(w.get_settings_mode_index());
        c.settings.show_hidden = w.get_settings_show_hidden();
        c.settings.use_trash = w.get_settings_use_trash();
        c.settings.save()
    };
    apply_font_index(w, font_idx);
    sync_font_to_diff_windows(ctrl, w);
    // New defaults apply to the next comparison.
    w.set_mode_index(w.get_settings_mode_index());
    w.set_show_hidden(w.get_settings_show_hidden());
    match result {
        Ok(()) => w.set_status(SharedString::from("Settings saved.")),
        Err(e) => w.set_status(SharedString::from(format!("Failed to save settings: {e}"))),
    }
    w.set_show_settings(false);
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn pick_folder(current: &str) -> Option<String> {
    let mut dlg = rfd::FileDialog::new();
    let start = clean_path(current);
    if start.is_dir() {
        dlg = dlg.set_directory(start);
    }
    dlg.pick_folder().map(|p| p.to_string_lossy().into_owned())
}

fn format_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    format!("{v:.1} {}", UNITS[u])
}

fn format_time(t: std::time::SystemTime) -> String {
    let dt: chrono::DateTime<chrono::Local> = t.into();
    dt.format("%Y-%m-%d %H:%M:%S").to_string()
}

fn load_app_icon() -> Option<slint::Image> {
    let bytes = include_bytes!("resources/app_icon_256.png");
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    let mut buf = SharedPixelBuffer::<slint::Rgba8Pixel>::new(w, h);
    buf.make_mut_bytes().copy_from_slice(&img.into_raw());
    Some(slint::Image::from_rgba8(buf))
}

fn webbrowser_open(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(url)
            .spawn()
            .map(|_| ())
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()
            .map(|_| ())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_are_humanized() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
    }

    #[test]
    fn paths_are_cleaned() {
        assert_eq!(clean_path("  \"/a/b\" "), PathBuf::from("/a/b"));
        assert_eq!(clean_path("/x"), PathBuf::from("/x"));
        if let Some(home) = dirs::home_dir() {
            assert_eq!(clean_path("~/docs"), home.join("docs"));
            assert_eq!(clean_path("~"), home);
        }
        assert_eq!(clean_path("~user/x"), PathBuf::from("~user/x"));
    }

    #[test]
    fn plan_filter_logic() {
        assert!(passes_filter(Status::Different, 1));
        assert!(!passes_filter(Status::Identical, 1));
        assert!(passes_filter(Status::LeftOnly, 2));
        assert!(!passes_filter(Status::RightOnly, 2));
        assert!(passes_filter(Status::Identical, 0));
    }

    #[test]
    fn sync_mode_indexes() {
        assert_eq!(sync_mode_for(0), SyncMode::Mirror { from: Side::Left });
        assert_eq!(sync_mode_for(3), SyncMode::Update { from: Side::Right });
        assert_eq!(sync_mode_for(4), SyncMode::TwoWay);
    }
}
