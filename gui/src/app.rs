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
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use comparecaracal_core::compare::{Phase, Progress, Refreshed};
use comparecaracal_core::fileops;
use comparecaracal_core::hashcache::{HashCache, SqliteHashCache, DEFAULT_MAX_ENTRIES};
use comparecaracal_core::sync::{
    build_plan, execute, summarize, Action, ActionKind, DeleteMode, ExecOptions, ExecProgress,
    Report, Side, SyncMode,
};
use comparecaracal_core::textdiff::{
    diff_text, looks_binary, RowKind, TextDiff, TextDiffOptions, Whitespace,
};
use comparecaracal_core::{
    compare_dirs, run_content_jobs, CancelToken, CompareMode, CompareOptions, ContentJob,
    DiffResult, EntryKind, Filter, Meta, Newer, Status,
};
use slint::{ComponentHandle, Model, ModelRc, SharedPixelBuffer, SharedString, VecModel};

use crate::colors::{self, HighlightColors};
use crate::filters::{self, NamedFilter};
use crate::license_mgr::{Prefs, Settings, NAG_EVERY};
use crate::selection::{self, RowRef, SelItem, Selection};
#[cfg(test)]
use glowingcat_rust_kit::AppSettings as _;

slint::include_modules!();

/// Command-line flag marking a window opened by File > New.
const NEW_WINDOW_ARG: &str = "--new-window";

/// Largest file opened in the text diff window.
const MAX_TEXT_BYTES: u64 = 50 * 1024 * 1024;

/// Messages from worker threads to the UI thread.
enum Msg {
    Progress(Progress),
    CompareDone(Result<DiffResult, String>),
    SyncProgress(ExecProgress),
    SyncDone(Result<Report, String>),
    /// A copy, move or delete of selected items finished; the text is the
    /// status line to show. `refresh` is the already-updated comparison, when
    /// the worker could compute it.
    OpDone {
        id: u64,
        text: String,
        refresh: Option<OpRefresh>,
    },
    /// Progress of a running copy, move or delete: the status-bar text and how
    /// far along.
    OpProgress {
        id: u64,
        text: String,
        fraction: f32,
    },
    /// An incremental refresh recomputed because the comparison changed (for
    /// example another operation finished first) while it was being made.
    Refreshed {
        refresh: Option<OpRefresh>,
        attempt: u32,
    },
    /// The background content check started another pair of files.
    DeepProgress {
        gen: u64,
        started: usize,
        current: String,
    },
    /// The content check finished one pair of files.
    DeepResult {
        gen: u64,
        index: usize,
        outcome: Result<bool, String>,
    },
    DeepDone {
        gen: u64,
        cancelled: bool,
    },
}

/// An incremental update of the comparison computed by a worker: the result it
/// started from and the updated one. It is applied only if the window still
/// shows that same starting result.
struct OpRefresh {
    base: Arc<DiffResult>,
    refreshed: Refreshed,
    /// What the operation changed, to redo the refresh on a newer result.
    touched: Vec<PathBuf>,
    copied: Vec<PathBuf>,
}

/// A copy, move or delete running on a worker thread.
struct RunningOp {
    id: u64,
    kind: OpKind,
    /// The side a copy or move goes to ("left" or "right").
    dest: String,
    cancel: CancelToken,
    /// The selected items, and the sides (0 left, 1 right) the operation
    /// reads or changes. Used to refuse an overlapping operation.
    rels: Vec<PathBuf>,
    sides: [bool; 2],
}

/// What the running background operation is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpKind {
    Copy,
    Move,
    Delete,
}

/// An action waiting for the user to confirm it.
enum Pending {
    Copy {
        side: usize,
        rels: Vec<PathBuf>,
    },
    Move {
        side: usize,
        rels: Vec<PathBuf>,
    },
    Delete {
        side: usize,
        rels: Vec<PathBuf>,
    },
    /// Compare, after the "content comparisons take longer" notice.
    Compare,
    /// Stop a running copy, move or delete (by id), after the warning about a
    /// partial result.
    StopTransfer {
        id: u64,
    },
}

struct Controller {
    settings: Settings,
    /// Selected items in the Side-by-Side lists (one set per list).
    selection: Selection,
    /// The model behind the folder rows, kept so selection changes can update
    /// single rows.
    rows_model: Rc<VecModel<FolderRow>>,
    /// "Compare to…": the item (list, relative path) waiting for a partner.
    pick: Option<(usize, PathBuf)>,
    /// Confirmation dialog in progress.
    pending: Option<Pending>,
    /// Item being renamed (list, relative path).
    rename_target: Option<(usize, PathBuf)>,
    /// Copies, moves and deletes running on worker threads, oldest first.
    ops: Vec<RunningOp>,
    next_op_id: u64,
    /// The status-bar rows for `ops`.
    ops_model: Rc<VecModel<OpRow>>,
    /// Content check (hash or byte by byte) running in the background after
    /// the quick size and date comparison.
    deep_cancel: Option<CancelToken>,
    /// Bumped whenever a content check starts or is replaced, so messages from
    /// an older check are ignored.
    deep_gen: u64,
    /// The content mode requested for the comparison now being scanned.
    deep_mode: Option<CompareMode>,
    deep_tolerance: Duration,
    /// Entries whose contents have not been checked yet.
    deep_pending: HashSet<usize>,
    /// The mode the latest comparison was made with. A refresh after a copy,
    /// move, rename or delete uses it, whatever the toolbar shows now.
    result_mode: CompareMode,
    /// Hash cache lookups (hits, misses) when the running content check began.
    deep_cache_base: (u64, u64),
    /// The running content check is a hash check that uses the cache.
    deep_uses_cache: bool,
    /// Remembered file hashes (None when switched off or unavailable).
    hash_cache: Option<Arc<SqliteHashCache>>,
    deep_total: usize,
    deep_done: usize,
    /// A finished check changed what the current Show filter lists.
    deep_needs_rebuild: bool,
    /// Keep the open/closed folders when the next result arrives even though
    /// its roots differ (set after "Set as Base", which re-maps them).
    keep_open_once: bool,
    theme_before_settings: bool,
    /// Highlight colors in use, index 0 = Light, 1 = Dark. Edited live by the
    /// Settings dialog; written back to `settings` on Save, reset on Cancel.
    colors: [HighlightColors; 2],
    /// A refresh was requested while a comparison was running; it starts as
    /// soon as that one stops. `queued_from_user` is true if any of the queued
    /// requests came from the user (so it is recorded in Recents).
    refresh_queued: bool,
    queued_from_user: bool,
    /// Hides the donation splash again after a while.
    splash_timer: slint::Timer,
    /// Show the splash when the running synchronization finishes.
    nag_after_sync: bool,
    /// Name of the filter open in the editor (None when adding a new one).
    filter_editing: Option<String>,
    /// Rows of the highlight-color editor in the Settings dialog.
    hl_model: Rc<VecModel<HlRow>>,
    font_index_before_settings: i32,
    /// The latest comparison.
    result: Option<Arc<DiffResult>>,
    /// Unified view: folders (relative paths) the user collapsed.
    collapsed: HashSet<PathBuf>,
    /// Side-by-Side view: folders the user expanded (all start closed).
    expanded: HashSet<PathBuf>,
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

    let ctrl = new_controller(Settings::load(), tx);

    window.set_app_version(SharedString::from(env!("CARGO_PKG_VERSION")));
    #[cfg(not(target_os = "macos"))]
    window.set_use_slint_menubar(true);
    if let Some(icon) = load_app_icon() {
        window.set_app_icon(icon.clone());
        window.set_window_icon(icon);
    }

    {
        let mut c = ctrl.borrow_mut();
        c.colors = [
            c.settings.highlight_light.clone(),
            c.settings.highlight_dark.clone(),
        ];
        window.set_highlight_rows(ModelRc::from(c.hl_model.clone()));
    }
    window.set_highlight_presets(ModelRc::new(VecModel::from(
        colors::PRESETS
            .iter()
            .map(|h| {
                let [r, g, b] = colors::parse_hex(h).unwrap_or([128, 128, 128]);
                Swatch {
                    color: slint::Color::from_rgb_u8(r, g, b),
                    hex: SharedString::from(*h),
                }
            })
            .collect::<Vec<_>>(),
    )));
    window.set_context_modifier(ctrl.borrow().settings.context_modifier_index());
    window.set_context_modifier_names(ModelRc::new(VecModel::from(context_modifier_names())));
    let licensed = ctrl.borrow().settings.is_licensed();
    window.set_about_licensed(licensed);
    let dark = ctrl.borrow().settings.theme_is_dark();
    window.set_theme_dark(dark);
    apply_highlight_colors(&ctrl, &window);
    window.set_settings_theme_index(if dark { 1 } else { 0 });
    {
        let idx = ctrl.borrow().settings.font_size_index();
        window.set_settings_font_index(idx);
        apply_font_index(&window, idx);
    }
    apply_system_colors(&window);

    // A window opened with File > New starts with empty paths; otherwise
    // restore the last session. Command-line arguments override either.
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let fresh = args.iter().any(|a| a == NEW_WINDOW_ARG);
    args.retain(|a| a != NEW_WINDOW_ARG);
    {
        let c = ctrl.borrow();
        if !fresh {
            window.set_left_path(SharedString::from(c.settings.last_left.clone()));
            window.set_right_path(SharedString::from(c.settings.last_right.clone()));
        }
        window.set_mode_index(c.settings.mode_index());
        window.set_view_mode(c.settings.view_mode_index());
    }
    // Paths from the OS (command line, Open With, a drop on the icon) fill both
    // sides, and the compare then starts on its own.
    // Also drop the empty or unexpanded "%2" the Windows Explorer verb can pass
    // when only one item is selected.
    args.retain(|a| !a.starts_with("-psn_") && !a.trim().is_empty() && a != "%2");
    let start_paths: Option<(PathBuf, PathBuf)> = if let Some(a) = args.first() {
        window.set_left_path(SharedString::from(a.clone()));
        if let Some(b) = args.get(1) {
            window.set_right_path(SharedString::from(b.clone()));
            Some((clean_path(a), clean_path(b)))
        } else {
            None
        }
    } else {
        None
    };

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
                drain_messages(&ctrl, &w, &rx);
            },
        );
    }

    #[cfg(target_os = "macos")]
    let _macos_menu = crate::menu_macos::install(&window);
    // Items dropped on the Dock icon while the app is running open a new window.
    #[cfg(target_os = "macos")]
    crate::open_macos::install();

    // A window opened from the File menu does not nag again at startup.
    if !licensed && !fresh {
        show_nag(&ctrl, &window);
    }

    // One path from the launcher: the second item of the same selection may
    // still arrive as a separate open event (macOS).
    if args.len() == 1 {
        STARTUP_SINGLE.with(|c| {
            *c.borrow_mut() = Some((window.as_weak(), ctrl.clone(), std::time::Instant::now()));
        });
    }
    // Start once the event loop is running, so a window opened by the compare
    // is not created before the main window is on screen.
    if let Some((a, b)) = start_paths {
        if compare_on_open(&a, &b) {
            let (ctrl, weak) = (ctrl.clone(), window.as_weak());
            slint::Timer::single_shot(Duration::from_millis(50), move || {
                if let Some(w) = weak.upgrade() {
                    start_compare_run(&ctrl, &w, false);
                }
            });
        }
    }

    install_drag_and_drop(&window, &ctrl);
    refresh_recents(&ctrl, &window);
    refresh_filter_ui(&ctrl, &window);

    window.run()
}

/// Handle everything the worker threads have sent. A burst of progress
/// messages collapses into the latest one.
fn drain_messages(ctrl: &Ctrl, w: &MainWindow, rx: &Receiver<Msg>) {
    let mut last_progress = None;
    let mut last_sync_progress = None;
    let mut last_deep: Option<(usize, String)> = None;
    let mut last_op: HashMap<u64, (String, f32)> = HashMap::new();
    let mut deep_results: Vec<(usize, Result<bool, String>)> = Vec::new();
    while let Ok(msg) = rx.try_recv() {
        let gen_now = ctrl.borrow().deep_gen;
        match msg {
            Msg::Progress(p) => last_progress = Some(p),
            Msg::SyncProgress(p) => last_sync_progress = Some(p),
            Msg::CompareDone(r) => on_compare_done(ctrl, w, r),
            Msg::SyncDone(r) => on_sync_done(ctrl, w, r),
            Msg::OpDone { id, text, refresh } => {
                last_op.remove(&id);
                on_op_done(ctrl, w, id, text, refresh);
            }
            Msg::OpProgress { id, text, fraction } => {
                last_op.insert(id, (text, fraction));
            }
            Msg::Refreshed { refresh, attempt } => on_refreshed(ctrl, w, refresh, attempt),
            Msg::DeepProgress {
                gen,
                started,
                current,
            } if gen == gen_now => last_deep = Some((started, current)),
            Msg::DeepResult {
                gen,
                index,
                outcome,
            } if gen == gen_now => deep_results.push((index, outcome)),
            Msg::DeepDone { gen, cancelled } if gen == gen_now => {
                // Results come first, then the end of the check.
                apply_deep_results(ctrl, w, std::mem::take(&mut deep_results));
                finish_deep(ctrl, w, cancelled);
                last_deep = None;
            }
            // Messages from a check that was replaced.
            Msg::DeepProgress { .. } | Msg::DeepResult { .. } | Msg::DeepDone { .. } => {}
        }
    }
    apply_deep_results(ctrl, w, deep_results);
    for (id, (text, fraction)) in last_op {
        set_op_row(ctrl, id, Some(text), fraction);
    }
    if let Some((started, current)) = last_deep {
        if w.get_deep_running() {
            let total = ctrl.borrow().deep_total;
            w.set_deep_text(SharedString::from(format!(
                "Comparing {} of {}: {current}",
                started.min(total),
                total
            )));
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
}

fn progress_text(p: Progress) -> String {
    match p.phase {
        Phase::Scanning => "Scanning folders…".to_string(),
        Phase::Comparing => format!("Comparing contents: {} of {}", p.done, p.total),
    }
}

/// Open the hash cache unless the user switched it off. A cache that cannot be
/// opened just means hashes are computed each time.
fn open_hash_cache(settings: &Settings) -> Option<Arc<SqliteHashCache>> {
    if !settings.use_hash_cache {
        return None;
    }
    let path = crate::license_mgr::hash_cache_path()?;
    SqliteHashCache::open(&path, settings.hash_cache_max)
        .ok()
        .map(Arc::new)
}

fn new_controller(settings: Settings, tx: Sender<Msg>) -> Ctrl {
    let hash_cache = open_hash_cache(&settings);
    Rc::new(RefCell::new(Controller {
        settings,
        selection: Selection::default(),
        rows_model: Rc::new(VecModel::default()),
        pick: None,
        pending: None,
        rename_target: None,
        ops: Vec::new(),
        next_op_id: 1,
        ops_model: Rc::new(VecModel::default()),
        keep_open_once: false,
        deep_cancel: None,
        deep_gen: 0,
        deep_mode: None,
        deep_tolerance: Duration::from_secs(2),
        deep_pending: HashSet::new(),
        result_mode: CompareMode::Metadata,
        deep_cache_base: (0, 0),
        deep_uses_cache: false,
        hash_cache,
        deep_total: 0,
        deep_done: 0,
        deep_needs_rebuild: false,
        theme_before_settings: true,
        refresh_queued: false,
        queued_from_user: false,
        splash_timer: slint::Timer::default(),
        nag_after_sync: false,
        filter_editing: None,
        colors: [HighlightColors::light(), HighlightColors::dark()],
        hl_model: Rc::new(VecModel::default()),
        font_index_before_settings: 0,
        result: None,
        collapsed: HashSet::new(),
        expanded: HashSet::new(),
        visible: Vec::new(),
        cancel: None,
        tx,
        plan: Vec::new(),
        sync_cancel: None,
        diff_windows: Vec::new(),
        next_window_id: 0,
    }))
}

/// Register every UI callback against the controller.
fn wire_callbacks(window: &MainWindow, ctrl: &Ctrl) {
    window.set_ops(ModelRc::from(ctrl.borrow().ops_model.clone()));
    {
        let h = window.as_weak();
        window.on_new_window(move || {
            if let Err(e) = open_new_window(&[]) {
                if let Some(w) = h.upgrade() {
                    w.set_status(SharedString::from(format!(
                        "Could not open a new window: {e}"
                    )));
                }
            }
        });
    }
    // ---- Compare ----
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_compare(move || {
            if let Some(w) = h.upgrade() {
                compare_pressed(&ctrl, &w);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_open_recent(move |i| {
            if let Some(w) = h.upgrade() {
                let pair = ctrl.borrow().settings.recent.get(i as usize).cloned();
                if let Some((l, r)) = pair {
                    w.set_left_path(SharedString::from(l));
                    w.set_right_path(SharedString::from(r));
                    start_compare_run(&ctrl, &w, true);
                }
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_clear_recents(move || {
            if let Some(w) = h.upgrade() {
                {
                    let mut c = ctrl.borrow_mut();
                    c.settings.recent.clear();
                    let _ = c.settings.save();
                }
                refresh_recents(&ctrl, &w);
            }
        });
    }
    {
        let ctrl = ctrl.clone();
        window.on_cancel_compare(move || {
            let c = ctrl.borrow();
            if let Some(t) = &c.cancel {
                t.cancel();
            }
            // The content check ends on its own and reports back.
            if let Some(t) = &c.deep_cancel {
                t.cancel();
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_browse_left(move || {
            if let Some(w) = h.upgrade() {
                if let Some(p) = pick_folder(w.get_left_path().as_str()) {
                    w.set_left_path(SharedString::from(p));
                    refresh_compare(&ctrl, &w, true);
                }
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_browse_right(move || {
            if let Some(w) = h.upgrade() {
                if let Some(p) = pick_folder(w.get_right_path().as_str()) {
                    w.set_right_path(SharedString::from(p));
                    refresh_compare(&ctrl, &w, true);
                }
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_up_left(move || {
            if let Some(w) = h.upgrade() {
                go_up(&ctrl, &w, true, false);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_up_right(move || {
            if let Some(w) = h.upgrade() {
                go_up(&ctrl, &w, false, true);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_up_both(move || {
            if let Some(w) = h.upgrade() {
                go_up(&ctrl, &w, true, true);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_swap_sides(move || {
            if let Some(w) = h.upgrade() {
                let (l, r) = (w.get_left_path(), w.get_right_path());
                w.set_left_path(r);
                w.set_right_path(l);
                refresh_compare(&ctrl, &w, true);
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
        window.on_view_mode_changed(move |mode| {
            if let Some(w) = h.upgrade() {
                {
                    let mut c = ctrl.borrow_mut();
                    c.settings.view_mode = Prefs::view_mode_from_index(mode);
                    let _ = c.settings.save();
                }
                rebuild_rows(&ctrl, &w);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_toggle_dir(move |i, all| {
            if let Some(w) = h.upgrade() {
                toggle_dir(&ctrl, &w, i, all);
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

    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_op_stop(move |id| {
            if let Some(w) = h.upgrade() {
                ask_stop_transfer(&ctrl, &w, id as u64);
            }
        });
    }
    // ---- Selection and the right-click menu ----
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_row_clicked(move |row, side, shift, toggle| {
            if let Some(w) = h.upgrade() {
                on_row_clicked(&ctrl, &w, row, side, shift, toggle);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_row_context(move |row, side| {
            if let Some(w) = h.upgrade() {
                on_row_context(&ctrl, &w, row, side);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_ctx_action(move |id| {
            if let Some(w) = h.upgrade() {
                on_ctx_action(&ctrl, &w, id.as_str());
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_pick_cancel(move || {
            if let Some(w) = h.upgrade() {
                cancel_pick(&ctrl, &w);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_confirm_yes(move || {
            if let Some(w) = h.upgrade() {
                confirm_yes(&ctrl, &w);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_confirm_no(move || {
            if let Some(w) = h.upgrade() {
                ctrl.borrow_mut().pending = None;
                w.set_show_confirm(false);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_rename_ok(move || {
            if let Some(w) = h.upgrade() {
                rename_ok(&ctrl, &w);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_rename_cancel(move || {
            if let Some(w) = h.upgrade() {
                ctrl.borrow_mut().rename_target = None;
                w.set_show_rename(false);
            }
        });
    }

    // ---- Named filters ----
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_filter_selected(move |i| {
            if let Some(w) = h.upgrade() {
                select_filter(&ctrl, &w, i);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_filter_add(move || {
            if let Some(w) = h.upgrade() {
                open_filter_dialog(&ctrl, &w, None);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_filter_edit(move || {
            if let Some(w) = h.upgrade() {
                let name = ctrl.borrow().settings.active_filter.clone();
                if !name.is_empty() {
                    open_filter_dialog(&ctrl, &w, Some(name));
                }
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_filter_save(move || {
            if let Some(w) = h.upgrade() {
                save_filter_dialog(&ctrl, &w);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_filter_delete(move || {
            if let Some(w) = h.upgrade() {
                delete_filter_dialog(&ctrl, &w);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_filter_cancel(move || {
            if let Some(w) = h.upgrade() {
                ctrl.borrow_mut().filter_editing = None;
                w.set_show_filter_edit(false);
            }
        });
    }
    {
        let h = window.as_weak();
        window.on_filter_clear(move || {
            if let Some(w) = h.upgrade() {
                w.set_fe_include_files(SharedString::new());
                w.set_fe_exclude_files(SharedString::new());
                w.set_fe_include_folders(SharedString::new());
                w.set_fe_exclude_folders(SharedString::new());
            }
        });
    }

    // ---- Merge three files ----
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_open_merge3(move || {
            if let Some(w) = h.upgrade() {
                open_merge3_dialog(&ctrl, &w);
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
                // The splash would land on top of the Sync dialog, so it waits
                // until the synchronization has finished.
                let due = count_use(&ctrl);
                ctrl.borrow_mut().nag_after_sync = due;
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
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_quit(move || {
            if let Some(w) = h.upgrade() {
                request_quit(&ctrl, &w);
            }
        });
    }
    {
        // The window's close button and Cmd-W are held back too.
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.window().on_close_requested(move || {
            if let Some(w) = h.upgrade() {
                if let Some(what) = work_in_progress(&ctrl, &w) {
                    let mut text = what.to_string();
                    if let Some(first) = text.get_mut(0..1) {
                        first.make_ascii_uppercase();
                    }
                    ask_wait(&ctrl, &w, &text);
                    return slint::CloseRequestResponse::KeepWindowShown;
                }
            }
            slint::CloseRequestResponse::HideWindow
        });
    }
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
        let _ = glowingcat_rust_kit::browser::open(&url);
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
                reset_colors_from_settings(&ctrl);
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
        window.on_clear_hash_cache(move || {
            if let Some(w) = h.upgrade() {
                clear_hash_cache(&ctrl, &w);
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
                refresh_highlight_rows(&ctrl, idx != 0);
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_highlight_hex_edited(move |i, text| {
            if let Some(w) = h.upgrade() {
                let dark = w.get_settings_theme_index() != 0;
                let ok = ctrl.borrow_mut().colors[dark as usize].set(i as usize, text.as_str());
                if ok {
                    // Update only this row's swatch so the field being typed
                    // in keeps its focus and caret.
                    let model = ctrl.borrow().hl_model.clone();
                    if let Some(mut row) = model.row_data(i as usize) {
                        let [r, g, b] = colors::parse_hex(text.as_str()).unwrap_or([0, 0, 0]);
                        row.color = slint::Color::from_rgb_u8(r, g, b);
                        model.set_row_data(i as usize, row);
                    }
                    apply_highlight_colors(&ctrl, &w);
                }
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_highlight_picked(move |i, hex| {
            if let Some(w) = h.upgrade() {
                let dark = w.get_settings_theme_index() != 0;
                if ctrl.borrow_mut().colors[dark as usize].set(i as usize, hex.as_str()) {
                    refresh_highlight_rows(&ctrl, dark);
                    apply_highlight_colors(&ctrl, &w);
                }
            }
        });
    }
    {
        let (ctrl, h) = (ctrl.clone(), window.as_weak());
        window.on_highlight_reset(move || {
            if let Some(w) = h.upgrade() {
                let dark = w.get_settings_theme_index() != 0;
                ctrl.borrow_mut().colors[dark as usize] = HighlightColors::defaults(dark);
                refresh_highlight_rows(&ctrl, dark);
                apply_highlight_colors(&ctrl, &w);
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

/// The saved filter currently selected, if any.
fn active_filter(ctrl: &Ctrl) -> Option<NamedFilter> {
    let c = ctrl.borrow();
    let name = &c.settings.active_filter;
    if name.is_empty() {
        return None;
    }
    c.settings.filters.iter().find(|f| &f.name == name).cloned()
}

fn compare_options(ctrl: &Ctrl, w: &MainWindow) -> CompareOptions {
    CompareOptions {
        mode: match w.get_mode_index() {
            1 => CompareMode::Hash,
            2 => CompareMode::Bytes,
            _ => CompareMode::Metadata,
        },
        filter: effective_filter(active_filter(ctrl)),
        ..Default::default()
    }
}

/// The rules a comparison runs with. With no filter (None) nothing is
/// included or excluded by pattern and hidden items stay hidden; with a filter
/// they are shown only if that filter's "Show hidden files" box is set.
fn effective_filter(active: Option<NamedFilter>) -> Filter {
    active.map(|f| f.filter).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Named filters
// ---------------------------------------------------------------------------

/// Push the saved filter names and the active one into the toolbar menu. An
/// active name that no longer exists is cleared.
fn refresh_filter_ui(ctrl: &Ctrl, w: &MainWindow) {
    {
        let mut c = ctrl.borrow_mut();
        let known = c
            .settings
            .filters
            .iter()
            .any(|f| f.name == c.settings.active_filter);
        if !known {
            c.settings.active_filter.clear();
        }
    }
    let c = ctrl.borrow();
    let names: Vec<SharedString> = filters::sorted_names(&c.settings.filters)
        .into_iter()
        .map(SharedString::from)
        .collect();
    w.set_filter_names(ModelRc::new(VecModel::from(names)));
    w.set_active_filter(SharedString::from(c.settings.active_filter.clone()));
}

/// A filter change takes effect right away.
fn rerun_after_filter_change(ctrl: &Ctrl, w: &MainWindow) {
    refresh_compare(ctrl, w, false);
}

/// Whether a refresh should run for these paths: both sides are filled in,
/// and a pair of plain files is only compared when the user asked for it
/// (a filter change must not pop open another diff window).
fn refresh_wanted(left: &str, right: &str, from_user: bool) -> bool {
    let (l, r) = (clean_path(left), clean_path(right));
    if l.as_os_str().is_empty() || r.as_os_str().is_empty() {
        return false;
    }
    from_user || !(l.is_file() && r.is_file())
}

thread_local! {
    /// The main window that was opened with a single path, and when.
    static STARTUP_SINGLE: RefCell<Option<(slint::Weak<MainWindow>, Ctrl, std::time::Instant)>> =
        const { RefCell::new(None) };
}

/// Paths from OS open events that arrive just after the app was launched with
/// a single path belong to that same selection: put the next one on the empty
/// right side and compare. Returns false when the paths were not used.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn complete_startup_selection(paths: &[String]) -> bool {
    STARTUP_SINGLE.with(|c| {
        let Some((weak, ctrl, at)) = c.borrow_mut().take() else {
            return false;
        };
        let Some(w) = weak.upgrade() else {
            return false;
        };
        if at.elapsed() > Duration::from_secs(10) || !w.get_right_path().trim().is_empty() {
            return false;
        }
        let (Some(first), Some(second)) = (paths.first(), paths.get(1).or(paths.first())) else {
            return false;
        };
        // The batch may repeat the path already used on the left.
        let left = w.get_left_path().to_string();
        let right = if *first != left { first } else { second };
        if *right == left {
            return false;
        }
        w.set_right_path(SharedString::from(right.clone()));
        if compare_on_open(&clean_path(&left), &clean_path(right)) {
            start_compare_run(&ctrl, &w, false);
        }
        true
    })
}

/// Whether two paths handed to the app (arguments, Open With, a drop) can be
/// compared at once: two files (text diff) or two folders (folder compare).
fn compare_on_open(a: &Path, b: &Path) -> bool {
    (a.is_file() && b.is_file()) || (a.is_dir() && b.is_dir())
}

/// Re-run the comparison for the paths in the window. If one is already
/// running it is cancelled and the new one starts as soon as it stops.
fn refresh_compare(ctrl: &Ctrl, w: &MainWindow, from_user: bool) {
    if w.get_sync_running()
        || !refresh_wanted(
            w.get_left_path().as_str(),
            w.get_right_path().as_str(),
            from_user,
        )
    {
        return;
    }
    if w.get_busy() {
        let mut c = ctrl.borrow_mut();
        c.refresh_queued = true;
        c.queued_from_user |= from_user;
        if let Some(t) = &c.cancel {
            t.cancel();
        }
        return;
    }
    start_compare_run(ctrl, w, from_user);
}

fn select_filter(ctrl: &Ctrl, w: &MainWindow, index: i32) {
    let name = if index < 0 {
        String::new()
    } else {
        let names = filters::sorted_names(&ctrl.borrow().settings.filters);
        match names.get(index as usize) {
            Some(n) => n.clone(),
            None => return,
        }
    };
    {
        let mut c = ctrl.borrow_mut();
        c.settings.active_filter = name.clone();
        let _ = c.settings.save();
    }
    refresh_filter_ui(ctrl, w);
    w.set_status(SharedString::from(if name.is_empty() {
        "Filter: None".to_string()
    } else {
        format!("Filter: {name}")
    }));
    rerun_after_filter_change(ctrl, w);
}

/// Open the filter editor to add a filter (`editing` None) or edit one.
fn open_filter_dialog(ctrl: &Ctrl, w: &MainWindow, editing: Option<String>) {
    let existing = editing.as_ref().and_then(|name| {
        ctrl.borrow()
            .settings
            .filters
            .iter()
            .find(|f| &f.name == name)
            .cloned()
    });
    let f = existing.clone().unwrap_or_default();
    w.set_fe_title(SharedString::from(if existing.is_some() {
        "Edit Filter"
    } else {
        "Add Filter"
    }));
    w.set_fe_name(SharedString::from(f.name.clone()));
    w.set_fe_include_files(SharedString::from(filters::join_patterns(
        &f.filter.include_files,
    )));
    w.set_fe_exclude_files(SharedString::from(filters::join_patterns(
        &f.filter.exclude_files,
    )));
    w.set_fe_include_folders(SharedString::from(filters::join_patterns(
        &f.filter.include_folders,
    )));
    w.set_fe_exclude_folders(SharedString::from(filters::join_patterns(
        &f.filter.exclude_folders,
    )));
    w.set_fe_show_hidden(f.filter.show_hidden);
    w.set_fe_error(SharedString::new());
    w.set_fe_can_delete(existing.is_some());
    w.set_fe_confirm_delete(false);
    ctrl.borrow_mut().filter_editing = existing.map(|f| f.name);
    w.set_show_filter_edit(true);
}

fn save_filter_dialog(ctrl: &Ctrl, w: &MainWindow) {
    let editing = ctrl.borrow().filter_editing.clone();
    let name = match filters::validate_name(
        w.get_fe_name().as_str(),
        editing.as_deref(),
        &ctrl.borrow().settings.filters,
    ) {
        Ok(n) => n,
        Err(e) => {
            w.set_fe_error(SharedString::from(e));
            return;
        }
    };
    let filter = Filter {
        include_files: filters::parse_patterns(w.get_fe_include_files().as_str()),
        exclude_files: filters::parse_patterns(w.get_fe_exclude_files().as_str()),
        include_folders: filters::parse_patterns(w.get_fe_include_folders().as_str()),
        exclude_folders: filters::parse_patterns(w.get_fe_exclude_folders().as_str()),
        show_hidden: w.get_fe_show_hidden(),
    };
    if let Err(e) = filter.compile() {
        w.set_fe_error(SharedString::from(e.to_string()));
        return;
    }
    let result = {
        let mut c = ctrl.borrow_mut();
        filters::upsert(
            &mut c.settings.filters,
            editing.as_deref(),
            NamedFilter {
                name: name.clone(),
                filter,
            },
        );
        c.settings.active_filter = name.clone();
        c.filter_editing = None;
        c.settings.save()
    };
    w.set_show_filter_edit(false);
    refresh_filter_ui(ctrl, w);
    w.set_status(SharedString::from(match result {
        Ok(()) => format!("Filter: {name}"),
        Err(e) => format!("Filter applied, but saving failed: {e}"),
    }));
    rerun_after_filter_change(ctrl, w);
}

fn delete_filter_dialog(ctrl: &Ctrl, w: &MainWindow) {
    let editing = ctrl.borrow().filter_editing.clone();
    if let Some(name) = editing {
        let mut c = ctrl.borrow_mut();
        c.settings.filters.retain(|f| f.name != name);
        if c.settings.active_filter == name {
            c.settings.active_filter.clear();
        }
        c.filter_editing = None;
        let _ = c.settings.save();
    }
    w.set_show_filter_edit(false);
    refresh_filter_ui(ctrl, w);
    w.set_status(SharedString::from("Filter deleted."));
    rerun_after_filter_change(ctrl, w);
}

/// The folder that holds `path`, or None for a blank path or a filesystem root.
fn parent_dir(path: &str) -> Option<String> {
    let p = clean_path(path);
    if p.as_os_str().is_empty() {
        return None;
    }
    let parent = p.parent()?;
    if parent.as_os_str().is_empty() {
        return None;
    }
    Some(parent.to_string_lossy().into_owned())
}

/// Move one or both sides up to their parent folder.
fn go_up(ctrl: &Ctrl, w: &MainWindow, left: bool, right: bool) {
    let mut moved = 0;
    if left {
        if let Some(p) = parent_dir(w.get_left_path().as_str()) {
            w.set_left_path(SharedString::from(p));
            moved += 1;
        }
    }
    if right {
        if let Some(p) = parent_dir(w.get_right_path().as_str()) {
            w.set_right_path(SharedString::from(p));
            moved += 1;
        }
    }
    if moved == 0 {
        w.set_status(SharedString::from(
            "Already at the top: there is no parent folder.",
        ));
    } else {
        refresh_compare(ctrl, w, true);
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

/// Open another compare window. Each window is its own instance of the app,
/// with its own folders, results and filter, so they cannot interfere. `paths`
/// (at most two) are put in the new window as the left and right sides.
pub(crate) fn open_new_window(paths: &[String]) -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    #[cfg(target_os = "macos")]
    {
        // Inside an app bundle, ask the system for a second instance so it gets
        // a proper Dock entry. Running from a build folder falls through.
        if let Some(bundle) = exe
            .ancestors()
            .find(|p| p.extension().is_some_and(|e| e == "app"))
        {
            return std::process::Command::new("open")
                .arg("-n")
                .arg(bundle)
                .args(["--args", NEW_WINDOW_ARG])
                .args(paths)
                .spawn()
                .map(|_| ());
        }
    }
    std::process::Command::new(exe)
        .arg(NEW_WINDOW_ARG)
        .args(paths)
        .spawn()
        .map(|_| ())
}

/// The user pressed Compare. Hash and byte-by-byte comparisons first show a
/// notice that they can take longer.
fn compare_pressed(ctrl: &Ctrl, w: &MainWindow) {
    let content_mode = w.get_mode_index() != 0;
    if content_mode && !ctrl.borrow().settings.skip_slow_warning && !w.get_busy() {
        ask_confirm(
            ctrl,
            w,
            "Content comparison can take longer",
            "Hash and byte-by-byte comparisons read every file that has the same \
             size on both sides, so they can take much longer than comparing \
             size and date.\n\nThe quick size and date result appears first. \
             The file contents are then checked in the background and the list \
             updates as each file is finished.",
            "Compare",
            Pending::Compare,
        );
        w.set_confirm_skip_option(true);
        return;
    }
    run_compare_press(ctrl, w);
}

fn run_compare_press(ctrl: &Ctrl, w: &MainWindow) {
    let due = count_use(ctrl);
    start_compare_run(ctrl, w, true);
    if due {
        show_nag(ctrl, w);
    }
}

/// Count a press of Compare or Synchronize; true when the splash is due.
fn count_use(ctrl: &Ctrl) -> bool {
    let mut c = ctrl.borrow_mut();
    let due = c.settings.register_use(NAG_EVERY);
    let _ = c.settings.save();
    due
}

/// Show the donation splash; it hides itself after 20 seconds.
fn show_nag(ctrl: &Ctrl, w: &MainWindow) {
    w.set_show_splash(true);
    let weak = w.as_weak();
    ctrl.borrow().splash_timer.start(
        slint::TimerMode::SingleShot,
        Duration::from_secs(20),
        move || {
            if let Some(w) = weak.upgrade() {
                w.set_show_splash(false);
            }
        },
    );
}

/// Run the comparison of the two paths in the window. `from_user` is true when
/// the paths came from the user (typed, browsed, dropped or picked from
/// Recents) and false for command-line arguments and the refresh after a sync;
/// only user comparisons are added to Recents.
fn start_compare_run(ctrl: &Ctrl, w: &MainWindow, from_user: bool) {
    if w.get_busy() {
        return;
    }
    let left = clean_path(w.get_left_path().as_str());
    let right = clean_path(w.get_right_path().as_str());
    if left.as_os_str().is_empty() || right.as_os_str().is_empty() {
        w.set_status(SharedString::from("Choose a left and a right folder."));
        return;
    }
    if from_user && left.exists() && right.exists() {
        {
            let mut c = ctrl.borrow_mut();
            c.settings
                .remember(&left.to_string_lossy(), &right.to_string_lossy());
            c.settings.compare_mode = Prefs::mode_from_index(w.get_mode_index());
            let _ = c.settings.save();
        }
        refresh_recents(ctrl, w);
    }
    // Two files go straight to the text diff.
    if left.is_file() && right.is_file() {
        open_text_diff(ctrl, w, &left, &right);
        return;
    }
    let opts = compare_options(ctrl, w);
    // Hash and byte-by-byte comparisons start with the quick size and date
    // pass, so the list appears at once; the contents are checked afterwards in
    // the background.
    cancel_deep(ctrl, w);
    let content_mode = (opts.mode != CompareMode::Metadata).then_some(opts.mode);
    {
        let mut c = ctrl.borrow_mut();
        c.deep_mode = content_mode;
        c.result_mode = opts.mode;
        c.deep_tolerance = opts.mtime_tolerance;
    }
    let opts = CompareOptions {
        mode: CompareMode::Metadata,
        ..opts
    };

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
    let queued = {
        let mut c = ctrl.borrow_mut();
        c.cancel = None;
        let q = std::mem::take(&mut c.refresh_queued);
        let from_user = std::mem::take(&mut c.queued_from_user);
        q.then_some(from_user)
    };
    if let Some(from_user) = queued {
        // The paths or filter changed while this ran; its result is stale.
        start_compare_run(ctrl, w, from_user);
        return;
    }
    match r {
        Ok(res) => {
            w.set_summary(SharedString::from(summary_text(&res)));
            let mut cm = ctrl.borrow_mut();
            // A refresh of the same folders (after a copy, a rename, a filter
            // change, a swap…) keeps the folders the user has open. Showing
            // different folders starts closed again.
            let same_folders = cm
                .result
                .as_ref()
                .is_some_and(|prev| same_roots(prev, &res));
            let keep_open = std::mem::take(&mut cm.keep_open_once) || same_folders;
            cm.result = Some(Arc::new(res));
            if !keep_open {
                cm.collapsed.clear();
                cm.expanded.clear();
            }
            cm.selection.clear();
            cm.pick = None;
            drop(cm);
            w.set_selected_row(-1);
            start_deep(ctrl, w);
            rebuild_rows(ctrl, w);
        }
        Err(e) => {
            ctrl.borrow_mut().deep_mode = None;
            if e == "operation cancelled" {
                w.set_status(SharedString::from("Compare cancelled."));
            } else {
                w.set_status(SharedString::from(format!("Compare failed: {e}")));
            }
        }
    }
}

/// The count line while contents are still being checked: the quick size and
/// date result is not final, so it must not claim the folders are identical.
fn provisional_summary(res: &DiffResult) -> String {
    if res.is_identical() {
        "No differences so far (checking contents…)".to_string()
    } else {
        format!("{} (checking contents…)", summary_text(res))
    }
}

/// The count line shown beside the status bar.
fn summary_text(res: &DiffResult) -> String {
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
    summary
}

fn newer_code(e: &comparecaracal_core::DiffEntry) -> i32 {
    match e.newer {
        Some(Newer::Left) => 1,
        Some(Newer::Right) => 2,
        None => 0,
    }
}

// ---------------------------------------------------------------------------
// Background content check (hash / byte by byte)
// ---------------------------------------------------------------------------

/// Stop a content check and forget its progress. Late messages from it are
/// ignored.
fn cancel_deep(ctrl: &Ctrl, w: &MainWindow) {
    let mut c = ctrl.borrow_mut();
    if let Some(t) = c.deep_cancel.take() {
        t.cancel();
    }
    c.deep_gen += 1;
    c.deep_pending.clear();
    c.deep_needs_rebuild = false;
    drop(c);
    w.set_deep_running(false);
}

/// After the quick size and date comparison of a hash or byte-by-byte
/// request, check the contents of the same-size files on a worker thread.
fn start_deep(ctrl: &Ctrl, w: &MainWindow) {
    let (mode, result) = {
        let mut c = ctrl.borrow_mut();
        let Some(mode) = c.deep_mode.take() else {
            return;
        };
        let Some(result) = c.result.clone() else {
            return;
        };
        (mode, result)
    };
    let jobs = result.content_jobs();
    // Only the job list goes to the thread, so the result stays uniquely owned
    // here and can be updated in place as answers arrive.
    drop(result);
    start_deep_jobs(ctrl, w, mode, jobs);
}

/// Run content checks for `jobs` on a worker thread, showing progress and
/// folding the answers into the result as they arrive.
fn start_deep_jobs(ctrl: &Ctrl, w: &MainWindow, mode: CompareMode, jobs: Vec<ContentJob>) {
    if jobs.is_empty() {
        return;
    }
    let token = CancelToken::new();
    let (gen, tx, cache) = {
        let mut c = ctrl.borrow_mut();
        c.deep_gen += 1;
        c.deep_cancel = Some(token.clone());
        c.deep_pending = jobs.iter().map(|j| j.index).collect();
        c.deep_total = jobs.len();
        c.deep_done = 0;
        c.deep_needs_rebuild = false;
        // Only Hash mode reads the cache; byte-by-byte never does.
        let cache = (mode == CompareMode::Hash)
            .then(|| c.hash_cache.clone())
            .flatten();
        c.deep_uses_cache = cache.is_some();
        if let Some(cache) = &cache {
            c.deep_cache_base = (cache.hits(), cache.misses());
        }
        (c.deep_gen, c.tx.clone(), cache)
    };
    w.set_deep_fraction(0.0);
    if let Some(r) = &ctrl.borrow().result {
        w.set_summary(SharedString::from(provisional_summary(r)));
    }
    w.set_deep_text(SharedString::from(format!(
        "Checking the contents of {} files…",
        jobs.len()
    )));
    w.set_deep_running(true);
    std::thread::spawn(move || {
        let res = run_content_jobs(
            &jobs,
            mode,
            cache.as_deref().map(|c| c as &dyn HashCache),
            &token,
            &|job, started| {
                // Plenty for the status line without flooding the channel.
                if started <= 20 || started % 5 == 0 {
                    let _ = tx.send(Msg::DeepProgress {
                        gen,
                        started,
                        current: base_name(&job.rel),
                    });
                }
            },
            &|job, outcome| {
                let _ = tx.send(Msg::DeepResult {
                    gen,
                    index: job.index,
                    outcome,
                });
            },
        );
        let _ = tx.send(Msg::DeepDone {
            gen,
            cancelled: res.is_err(),
        });
    });
}

/// Fold finished content checks into the result and the visible rows.
fn apply_deep_results(ctrl: &Ctrl, w: &MainWindow, results: Vec<(usize, Result<bool, String>)>) {
    if results.is_empty() {
        return;
    }
    let filter = w.get_filter_index();
    let mut c = ctrl.borrow_mut();
    let Some(mut arc) = c.result.take() else {
        return;
    };
    let tolerance = c.deep_tolerance;
    let res = Arc::make_mut(&mut arc);
    let mut touched = Vec::with_capacity(results.len());
    for (index, outcome) in results {
        let Some(old) = res.entries.get(index).map(|e| e.status) else {
            continue;
        };
        res.apply_content_result(index, outcome, tolerance);
        if passes_filter(old, filter) != passes_filter(res.entries[index].status, filter) {
            c.deep_needs_rebuild = true;
        }
        c.deep_pending.remove(&index);
        c.deep_done += 1;
        touched.push(index);
    }
    // Update the rows that are on screen, without rebuilding the list.
    let row_of: HashMap<usize, usize> = c
        .visible
        .iter()
        .enumerate()
        .map(|(row, &entry)| (entry, row))
        .collect();
    for index in touched {
        let Some(&row) = row_of.get(&index) else {
            continue;
        };
        let Some(mut r) = c.rows_model.row_data(row) else {
            continue;
        };
        let e = &res.entries[index];
        let (kind, label) = status_kind(e);
        r.kind = kind;
        r.status = SharedString::from(label);
        r.newer = newer_code(e);
        c.rows_model.set_row_data(row, r);
    }
    let fraction = c.deep_done as f32 / c.deep_total.max(1) as f32;
    let summary = provisional_summary(res);
    c.result = Some(arc);
    drop(c);
    w.set_deep_fraction(fraction);
    w.set_summary(SharedString::from(summary));
}

/// The content check ended, finished or stopped.
fn finish_deep(ctrl: &Ctrl, w: &MainWindow, cancelled: bool) {
    let (rebuild, summary) = {
        let mut c = ctrl.borrow_mut();
        c.deep_cancel = None;
        c.deep_pending.clear();
        let rebuild = std::mem::take(&mut c.deep_needs_rebuild) || cancelled;
        (rebuild, c.result.as_ref().map(|r| summary_text(r)))
    };
    w.set_deep_running(false);
    if let Some(summary) = summary {
        w.set_summary(SharedString::from(summary));
    }
    if rebuild {
        rebuild_rows(ctrl, w);
    }
    let reused = {
        let c = ctrl.borrow();
        match (&c.hash_cache, c.deep_uses_cache) {
            (Some(cache), true) => Some((
                cache.hits() - c.deep_cache_base.0,
                cache.misses() - c.deep_cache_base.1,
            )),
            _ => None,
        }
    };
    if reused.is_some() {
        // New hashes were stored; keep the cache within its configured size.
        prune_hash_cache(ctrl);
    }
    let mut text = if cancelled {
        "Content check stopped. Files not yet checked show their size and date result.".to_string()
    } else {
        "Content check finished.".to_string()
    };
    if let Some((hits, misses)) = reused.filter(|&(h, m)| h + m > 0) {
        text.push_str(&format!(
            " {} reused from the hash cache, {} computed.",
            plural(hits as usize, "file", "files"),
            misses
        ));
    }
    w.set_status(SharedString::from(text));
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
    let side_by_side = w.get_view_mode() == 1;
    let (result, collapsed, expanded, pending) = {
        let c = ctrl.borrow();
        (
            c.result.clone(),
            c.collapsed.clone(),
            c.expanded.clone(),
            c.deep_pending.clone(),
        )
    };
    // Unified starts fully open; Side-by-Side starts fully closed.
    let is_closed = |p: &Path| {
        if side_by_side {
            !expanded.contains(p)
        } else {
            collapsed.contains(p)
        }
    };
    w.set_has_result(result.is_some());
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
            .any(|a| !a.as_os_str().is_empty() && is_closed(a));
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
        let (kind, label) = if pending.contains(&i) {
            (0, "Checking…")
        } else {
            status_kind(e)
        };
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
            expanded: !is_closed(e.rel.as_path()),
            status: SharedString::from(label),
            kind,
            newer: newer_code(e),
            left_size: SharedString::from(ls),
            left_time: SharedString::from(lt),
            right_size: SharedString::from(rs),
            right_time: SharedString::from(rt),
            has_left: e.left.is_some(),
            has_right: e.right.is_some(),
            left_dir: matches!(&e.left, Some(m) if m.kind == EntryKind::Dir),
            right_dir: matches!(&e.right, Some(m) if m.kind == EntryKind::Dir),
            sel_left: 0,
            sel_right: 0,
        });
    }
    // Selected items that are no longer visible are dropped, then each row
    // gets its selection state.
    {
        let mut c = ctrl.borrow_mut();
        let refs = row_refs(&result, &visible);
        c.selection.prune_to_visible(&refs);
        for (row, &idx) in rows.iter_mut().zip(&visible) {
            let rel = &result.entries[idx].rel;
            row.sel_left = c.selection.state(selection::LEFT, rel);
            row.sel_right = c.selection.state(selection::RIGHT, rel);
        }
        c.visible = visible;
    }
    w.set_selected_row(-1);
    let model = Rc::new(VecModel::from(rows));
    ctrl.borrow_mut().rows_model = model.clone();
    w.set_rows(ModelRc::from(model));
}

fn row_refs<'a>(result: &'a DiffResult, visible: &[usize]) -> Vec<RowRef<'a>> {
    visible
        .iter()
        .map(|&i| {
            let e = &result.entries[i];
            RowRef {
                rel: e.rel.as_path(),
                exists: [e.left.is_some(), e.right.is_some()],
            }
        })
        .collect()
}

/// Push the current selection state into the rows that changed.
fn refresh_selection_flags(ctrl: &Ctrl) {
    let c = ctrl.borrow();
    let Some(result) = &c.result else { return };
    for (i, &idx) in c.visible.iter().enumerate() {
        let rel = &result.entries[idx].rel;
        let (l, r) = (
            c.selection.state(selection::LEFT, rel),
            c.selection.state(selection::RIGHT, rel),
        );
        if let Some(mut row) = c.rows_model.row_data(i) {
            if row.sel_left != l || row.sel_right != r {
                row.sel_left = l;
                row.sel_right = r;
                c.rows_model.set_row_data(i, row);
            }
        }
    }
}

/// Whether two results show the same two folders (in either order).
fn same_roots(a: &DiffResult, b: &DiffResult) -> bool {
    (a.left_root == b.left_root && a.right_root == b.right_root)
        || (a.left_root == b.right_root && a.right_root == b.left_root)
}

/// After a folder becomes the new base, keep the entries inside it (relative to
/// the new base) and drop the rest.
fn rebase_paths(set: &mut HashSet<PathBuf>, base: &Path) {
    *set = set
        .drain()
        .filter_map(|p| {
            p.strip_prefix(base)
                .ok()
                .filter(|rest| !rest.as_os_str().is_empty())
                .map(Path::to_path_buf)
        })
        .collect();
}

/// After a rename, entries at or below the old path move to the new path.
fn rename_paths(set: &mut HashSet<PathBuf>, from: &Path, to: &Path) {
    *set = set
        .drain()
        .map(|p| match p.strip_prefix(from) {
            Ok(rest) => to.join(rest),
            Err(_) => p,
        })
        .collect();
}

/// Open or close a folder in a view's state set. `holds_expanded` says what
/// the set records: the open folders (Side-by-Side) or the closed ones
/// (Unified). With `all`, every folder in `descendants` follows the clicked
/// folder: if it was open they all close, otherwise they all open.
fn toggle_folder_state(
    set: &mut HashSet<PathBuf>,
    holds_expanded: bool,
    rel: &Path,
    descendants: &[PathBuf],
    all: bool,
) {
    let open = set.contains(rel) == holds_expanded;
    let make_open = !open;
    let apply = |set: &mut HashSet<PathBuf>, p: &Path| {
        // The set holds this folder when (open and tracking open) or
        // (closed and tracking closed).
        if make_open == holds_expanded {
            set.insert(p.to_path_buf());
        } else {
            set.remove(p);
        }
    };
    apply(set, rel);
    if all {
        for d in descendants {
            apply(set, d);
        }
    }
}

fn toggle_dir(ctrl: &Ctrl, w: &MainWindow, row: i32, all: bool) {
    let (rel, descendants) = {
        let c = ctrl.borrow();
        let Some(result) = &c.result else { return };
        let Some(&idx) = c.visible.get(row as usize) else {
            return;
        };
        let rel = result.entries[idx].rel.clone();
        let descendants: Vec<PathBuf> = if all {
            result
                .entries
                .iter()
                .filter(|e| e.is_dir() && e.rel != rel && e.rel.starts_with(&rel))
                .map(|e| e.rel.clone())
                .collect()
        } else {
            Vec::new()
        };
        (rel, descendants)
    };
    {
        let mut c = ctrl.borrow_mut();
        if w.get_view_mode() == 1 {
            toggle_folder_state(&mut c.expanded, true, &rel, &descendants, all);
        } else {
            toggle_folder_state(&mut c.collapsed, false, &rel, &descendants, all);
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
        toggle_dir(ctrl, w, row, false);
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
    {
        let dark = main.get_theme_dark();
        let pal = colors::palette(&ctrl.borrow().colors[dark as usize], dark);
        push_palette(&win.global::<Theme>(), &win.global::<CompareColors>(), &pal);
    }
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
        win.set_max_cols(max_cols(&rows));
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

/// Characters in the longest line of the rows; sets the horizontal scroll range.
fn max_cols(rows: &[DiffRow]) -> i32 {
    rows.iter()
        .map(|r| {
            r.left_text
                .chars()
                .count()
                .max(r.right_text.chars().count())
        })
        .max()
        .unwrap_or(0) as i32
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

// ---------------------------------------------------------------------------
// Selection, right-click menu and actions on selected items
// ---------------------------------------------------------------------------

fn entry_of<'a>(result: &'a DiffResult, rel: &Path) -> Option<&'a comparecaracal_core::DiffEntry> {
    result
        .entries
        .binary_search_by(|e| e.rel.as_path().cmp(rel))
        .ok()
        .map(|i| &result.entries[i])
}

fn core_side(side: usize) -> Side {
    if side == selection::LEFT {
        Side::Left
    } else {
        Side::Right
    }
}

fn side_title(side: usize) -> &'static str {
    if side == selection::LEFT {
        "Left"
    } else {
        "Right"
    }
}

fn root_of(result: &DiffResult, side: usize) -> &Path {
    if side == selection::LEFT {
        &result.left_root
    } else {
        &result.right_root
    }
}

fn snapshot(ctrl: &Ctrl) -> Option<(Arc<DiffResult>, Vec<usize>)> {
    let c = ctrl.borrow();
    c.result.clone().map(|r| (r, c.visible.clone()))
}

/// The active list and its selected items, if any.
fn selected_items(ctrl: &Ctrl) -> Option<(Arc<DiffResult>, usize, Vec<PathBuf>)> {
    let (result, visible) = snapshot(ctrl)?;
    let (side, rels) = {
        let c = ctrl.borrow();
        let refs = row_refs(&result, &visible);
        (c.selection.active, c.selection.active_items(&refs))
    };
    (!rels.is_empty()).then_some((result, side, rels))
}

fn cancel_pick(ctrl: &Ctrl, w: &MainWindow) {
    ctrl.borrow_mut().pick = None;
    w.set_pick_banner(SharedString::new());
}

fn on_row_clicked(ctrl: &Ctrl, w: &MainWindow, row: i32, side: i32, shift: bool, toggle: bool) {
    let (row, side) = (row as usize, side as usize);
    let pick = ctrl.borrow().pick.clone();
    if let Some((pside, prel)) = pick {
        finish_pick(ctrl, w, pside, prel, side, row);
        return;
    }
    let Some((result, visible)) = snapshot(ctrl) else {
        return;
    };
    {
        let refs = row_refs(&result, &visible);
        ctrl.borrow_mut()
            .selection
            .click(side, row, &refs, shift, toggle);
    }
    refresh_selection_flags(ctrl);
}

fn on_row_context(ctrl: &Ctrl, w: &MainWindow, row: i32, side: i32) {
    let (row, side) = (row as usize, side as usize);
    let Some((result, visible)) = snapshot(ctrl) else {
        w.set_ctx_items(ModelRc::default());
        return;
    };
    // (A separate statement: holding `borrow()` across `borrow_mut()` panics.)
    let picking = ctrl.borrow().pick.is_some();
    let show = !picking && {
        let refs = row_refs(&result, &visible);
        ctrl.borrow_mut().selection.context_click(side, row, &refs)
    };
    refresh_selection_flags(ctrl);
    let specs = if show {
        let rels = selected_items(ctrl).map(|(_, _, r)| r).unwrap_or_default();
        selection::context_menu(side, &sel_items(&result, &rels, side))
    } else {
        Vec::new()
    };
    let height: f32 = specs
        .iter()
        .map(|m| if m.separator { 9.0 } else { 28.0 })
        .sum();
    // No copy, move, delete or rename while a comparison is scanning.
    let scanning = w.get_busy();
    let items: Vec<CtxItem> = specs
        .into_iter()
        .map(|m| CtxItem {
            id: SharedString::from(m.id),
            text: SharedString::from(m.label),
            enabled: m.enabled
                && !(scanning && matches!(m.id, "copy" | "move" | "delete" | "rename")),
            separator: m.separator,
        })
        .collect();
    w.set_ctx_height(height);
    w.set_ctx_items(ModelRc::new(VecModel::from(items)));
}

fn sel_items(result: &DiffResult, rels: &[PathBuf], side: usize) -> Vec<SelItem> {
    rels.iter()
        .filter_map(|r| entry_of(result, r))
        .filter_map(|e| {
            let (here, other) = if side == selection::LEFT {
                (&e.left, &e.right)
            } else {
                (&e.right, &e.left)
            };
            Some(SelItem {
                here: here.as_ref()?.kind,
                other: other.as_ref().map(|m| m.kind),
            })
        })
        .collect()
}

fn on_ctx_action(ctrl: &Ctrl, w: &MainWindow, id: &str) {
    let Some((result, side, rels)) = selected_items(ctrl) else {
        return;
    };
    let first = rels[0].clone();
    // Say why before any confirmation, not after it.
    if matches!(id, "copy" | "move" | "delete" | "rename") {
        let sides = if matches!(id, "copy" | "move") {
            [true, true]
        } else {
            let mut s = [false; 2];
            s[side] = true;
            s
        };
        if let Some(why) = op_blocked(ctrl, w, &rels, sides) {
            w.set_status(SharedString::from(why));
            return;
        }
    }
    match id {
        "base" | "base-both" => {
            let (left, right) = base_paths(
                &result.left_root,
                &result.right_root,
                side,
                &first,
                id == "base-both",
            );
            {
                // Folders open inside the new base stay open.
                let mut c = ctrl.borrow_mut();
                rebase_paths(&mut c.expanded, &first);
                rebase_paths(&mut c.collapsed, &first);
                c.keep_open_once = true;
            }
            let show = |p: &Path| SharedString::from(p.to_string_lossy().into_owned());
            if let Some(p) = &left {
                w.set_left_path(show(p));
            }
            if let Some(p) = &right {
                w.set_right_path(show(p));
            }
            // Same refresh as Browse: compare now and record it in Recents.
            refresh_compare(ctrl, w, true);
        }
        "copy" => start_transfer(ctrl, w, side, rels, false),
        "move" => start_transfer(ctrl, w, side, rels, true),
        "delete" => {
            let (message, ok) = {
                let trash = ctrl.borrow().settings.use_trash;
                let names: Vec<String> = rels
                    .iter()
                    .take(5)
                    .map(|r| r.display().to_string())
                    .collect();
                let more = rels.len().saturating_sub(5);
                let mut list = names.join("\n");
                if more > 0 {
                    list.push_str(&format!("\n…and {more} more"));
                }
                let how = if trash {
                    "They will be moved to the Trash."
                } else {
                    "They will be deleted permanently. This cannot be undone."
                };
                (
                    format!(
                        "From the {} side:\n{list}\n\n{how}",
                        side_title(side).to_lowercase()
                    ),
                    if trash { "Move to Trash" } else { "Delete" },
                )
            };
            let title = if rels.len() == 1 {
                "Delete this item?".to_string()
            } else {
                format!("Delete {} items?", rels.len())
            };
            ask_confirm(
                ctrl,
                w,
                &title,
                &message,
                ok,
                Pending::Delete { side, rels },
            );
        }
        "rename" => {
            if rels.len() != 1 {
                return;
            }
            let name = first
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            ctrl.borrow_mut().rename_target = Some((side, first.clone()));
            w.set_rename_title(SharedString::from(format!(
                "{} side: {}",
                side_title(side),
                first.display()
            )));
            w.set_rename_text(SharedString::from(name));
            w.set_rename_error(SharedString::new());
            w.set_show_rename(true);
        }
        "show-os" => {
            if rels.len() != 1 {
                return;
            }
            let path = root_of(&result, side).join(&first);
            if let Err(e) = show_in_os(&path) {
                w.set_status(SharedString::from(format!(
                    "Could not open the folder: {e}"
                )));
            }
        }
        "compare-other" => compare_items(ctrl, w, &first, &first),
        "compare-pick" => {
            let other = 1 - side;
            ctrl.borrow_mut().pick = Some((side, first.clone()));
            w.set_pick_banner(SharedString::from(format!(
                "Select an item in the {} list to compare with \"{}\".",
                side_title(other).to_lowercase(),
                first.display()
            )));
        }
        _ => {}
    }
}

/// The new folder paths for "Set as Base" (`both` false: only the side the
/// item is on) and "Set Both as Base" (both sides, same relative folder).
fn base_paths(
    left_root: &Path,
    right_root: &Path,
    side: usize,
    rel: &Path,
    both: bool,
) -> (Option<PathBuf>, Option<PathBuf>) {
    let left = left_root.join(rel);
    let right = right_root.join(rel);
    if both {
        (Some(left), Some(right))
    } else if side == selection::LEFT {
        (Some(left), None)
    } else {
        (None, Some(right))
    }
}

/// Show an item in the system file manager: the folder that contains it opens
/// with the item selected (Finder and Explorer). Linux file managers have no
/// common way to select, so there the containing folder opens.
fn show_in_os(path: &Path) -> std::io::Result<()> {
    use std::process::Command;
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg("-R").arg(path).spawn().map(|_| ())
    }
    #[cfg(target_os = "windows")]
    {
        // Explorer wants the path and the switch as one argument.
        Command::new("explorer")
            .arg(format!("/select,{}", path.display()))
            .spawn()
            .map(|_| ())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let folder = path.parent().unwrap_or(path);
        Command::new("xdg-open").arg(folder).spawn().map(|_| ())
    }
}

/// Second click of "Compare to…".
fn finish_pick(ctrl: &Ctrl, w: &MainWindow, pside: usize, prel: PathBuf, side: usize, row: usize) {
    if side == pside {
        w.set_status(SharedString::from(format!(
            "Choose the item to compare with in the {} list.",
            side_title(1 - pside).to_lowercase()
        )));
        return;
    }
    let Some((result, visible)) = snapshot(ctrl) else {
        return;
    };
    let Some(&idx) = visible.get(row) else { return };
    let entry = &result.entries[idx];
    let exists = if side == selection::LEFT {
        entry.left.is_some()
    } else {
        entry.right.is_some()
    };
    if !exists {
        return;
    }
    let clicked = entry.rel.clone();
    cancel_pick(ctrl, w);
    if pside == selection::LEFT {
        compare_items(ctrl, w, &prel, &clicked);
    } else {
        compare_items(ctrl, w, &clicked, &prel);
    }
}

/// Compare the left item with the right item: two files open the diff, two
/// folders become the new bases of the two sides.
fn compare_items(ctrl: &Ctrl, w: &MainWindow, left_rel: &Path, right_rel: &Path) {
    let Some((result, _)) = snapshot(ctrl) else {
        return;
    };
    let (lp, rp) = (
        result.left_root.join(left_rel),
        result.right_root.join(right_rel),
    );
    if lp.is_dir() && rp.is_dir() {
        w.set_left_path(SharedString::from(lp.to_string_lossy().into_owned()));
        w.set_right_path(SharedString::from(rp.to_string_lossy().into_owned()));
        refresh_compare(ctrl, w, true);
    } else if lp.is_file() && rp.is_file() {
        open_text_diff(ctrl, w, &lp, &rp);
    } else {
        w.set_status(SharedString::from(
            "A file can only be compared with a file, and a folder with a folder.",
        ));
    }
}

fn ask_confirm(ctrl: &Ctrl, w: &MainWindow, title: &str, message: &str, ok: &str, p: Pending) {
    ctrl.borrow_mut().pending = Some(p);
    w.set_confirm_info(false);
    w.set_confirm_skip_option(false);
    w.set_confirm_skip(false);
    w.set_confirm_cancel(SharedString::from("Cancel"));
    w.set_confirm_title(SharedString::from(title));
    w.set_confirm_message(SharedString::from(message));
    w.set_confirm_ok(SharedString::from(ok));
    w.set_show_confirm(true);
}

/// Copy or move the items to the other side, asking first when that would
/// replace files that already exist there.
fn start_transfer(ctrl: &Ctrl, w: &MainWindow, side: usize, rels: Vec<PathBuf>, is_move: bool) {
    let Some((result, _)) = snapshot(ctrl) else {
        return;
    };
    let plan = match fileops::plan_copy(
        root_of(&result, side),
        root_of(&result, 1 - side),
        core_side(side),
        &rels,
        true,
    ) {
        Ok(p) => p,
        Err(e) => {
            w.set_status(SharedString::from(format!("Cannot copy: {e}")));
            return;
        }
    };
    let replaced = fileops::existing_targets(&plan.actions, root_of(&result, 1 - side));
    let verb = if is_move { "Move" } else { "Copy" };
    if replaced == 0 {
        run_transfer(ctrl, w, side, rels, is_move);
        return;
    }
    let dest = side_title(1 - side).to_lowercase();
    let pending = if is_move {
        Pending::Move { side, rels }
    } else {
        Pending::Copy { side, rels }
    };
    ask_confirm(
        ctrl,
        w,
        "Replace existing files?",
        &format!(
            "{replaced} file(s) in the {dest} folder will be replaced by the version being {}.",
            if is_move { "moved" } else { "copied" }
        ),
        &format!("{verb} and Replace"),
        pending,
    );
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// "3 files and 2 folders", "1 file", "2 folders", or "nothing".
fn count_phrase(files: usize, folders: usize) -> String {
    match (files, folders) {
        (0, 0) => "nothing".to_string(),
        (f, 0) => plural(f, "file", "files"),
        (0, d) => plural(d, "folder", "folders"),
        (f, d) => format!(
            "{} and {}",
            plural(f, "file", "files"),
            plural(d, "folder", "folders")
        ),
    }
}

/// The status line after a copy or move: what was done, what was skipped
/// because the other side already had it, and what failed or was stopped.
fn transfer_message(kind: OpKind, rep: &Report, dest: &str) -> String {
    let (done, doing) = if kind == OpKind::Move {
        ("Moved", "Moving")
    } else {
        ("Copied", "Copying")
    };
    let what = count_phrase(rep.files, rep.folders);
    let size = if rep.bytes_copied > 0 {
        format!(" ({})", format_bytes(rep.bytes_copied))
    } else {
        String::new()
    };
    let skipped = if rep.skipped > 0 {
        format!(
            " {} already up to date, not copied.",
            plural(rep.skipped, "file was", "files were")
        )
    } else {
        String::new()
    };
    if rep.cancelled {
        let kept = if kind == OpKind::Move {
            "The originals were kept."
        } else {
            "Nothing was removed."
        };
        return if rep.files + rep.folders == 0 {
            format!("{doing} stopped before anything was done. {kept}")
        } else {
            format!(
                "{doing} stopped after {what}{size}. Items already copied remain in the {dest} folder. {kept}"
            )
        };
    }
    if let Some((p, e)) = rep.failed.first() {
        return format!(
            "{done} {what}{size}; {} failed. First: {}: {e}",
            rep.failed.len(),
            base_name(p)
        );
    }
    if rep.files + rep.folders == 0 {
        return if rep.skipped > 0 {
            format!(
                "Nothing to {}:{skipped} ({dest} folder)",
                if kind == OpKind::Move { "move" } else { "copy" }
            )
        } else {
            "Nothing to do.".to_string()
        };
    }
    format!("{done} {what}{size} to the {dest} side.{skipped}")
}

/// The status line after a delete.
fn delete_message(rep: &fileops::RemoveReport, trash: bool) -> String {
    let what = count_phrase(rep.files, rep.folders);
    let (done, rest) = if trash {
        ("Moved", " to the Trash")
    } else {
        ("Deleted", "")
    };
    if rep.cancelled {
        return if rep.files + rep.folders == 0 {
            "Deleting stopped before anything was deleted.".to_string()
        } else {
            format!("Deleting stopped after {what}{rest}. The rest was left in place.")
        };
    }
    if let Some((p, e)) = rep.failed.first() {
        return format!(
            "{done} {what}{rest}; {} could not be deleted. First: {}: {e}",
            rep.failed.len(),
            base_name(p)
        );
    }
    if rep.files + rep.folders == 0 {
        return "Nothing to delete.".to_string();
    }
    format!("{done} {what}{rest}.")
}

/// The red X was pressed: warn about the partial result, then stop.
fn ask_stop_transfer(ctrl: &Ctrl, w: &MainWindow, id: u64) {
    let (kind, dest, trash) = {
        let c = ctrl.borrow();
        let Some(op) = c.ops.iter().find(|o| o.id == id) else {
            return;
        };
        (op.kind, op.dest.clone(), c.settings.use_trash)
    };
    let (title, message) = match kind {
        OpKind::Move => (
            "Stop moving?".to_string(),
            format!(
                "Files that have already been copied stay in the {dest} folder, and \
                 the originals are not removed, so some items will exist on both \
                 sides. The file being copied right now is not left half-written."
            ),
        ),
        OpKind::Copy => (
            "Stop copying?".to_string(),
            format!(
                "Files that have already been copied stay in the {dest} folder, so \
                 the copy will be incomplete. The file being copied right now is \
                 not left half-written."
            ),
        ),
        OpKind::Delete => (
            "Stop deleting?".to_string(),
            if trash {
                "Items already moved to the Trash stay there (you can restore them \
                 from the Trash). The rest will be left where they are."
                    .to_string()
            } else {
                "Items already deleted are gone and cannot be restored. The rest \
                 will be left where they are."
                    .to_string()
            },
        ),
    };
    ask_confirm(
        ctrl,
        w,
        &title,
        &message,
        "Stop",
        Pending::StopTransfer { id },
    );
    w.set_confirm_cancel(SharedString::from("Keep going"));
}

/// Names of the menu-key choices, as this platform's keyboard calls them.
fn context_modifier_names() -> Vec<SharedString> {
    let names: [&str; 4] = if cfg!(target_os = "macos") {
        ["None", "Control", "Option", "Command"]
    } else {
        ["None", "Control", "Alt", "Windows"]
    };
    names.iter().map(|n| SharedString::from(*n)).collect()
}

/// Just the file or folder name of a path, for the status bar.
fn base_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

/// Status-bar text for a copy or move: which item, how many, and the bytes.
fn transfer_text(verb: &str, p: &ExecProgress) -> String {
    let n = (p.actions_done + 1).min(p.actions_total.max(1));
    let mut text = format!(
        "{verb} {n} of {}: {}",
        p.actions_total,
        base_name(&p.current)
    );
    if p.bytes_total > 0 {
        text.push_str(&format!(
            " ({} of {})",
            format_bytes(p.bytes_done),
            format_bytes(p.bytes_total)
        ));
    }
    text
}

/// How far along a copy or move is, from 0 to 1. Bytes when there are any,
/// otherwise the count of items (folders and empty files carry no bytes).
fn transfer_fraction(p: &ExecProgress) -> f32 {
    if p.bytes_total > 0 {
        p.bytes_done as f32 / p.bytes_total as f32
    } else {
        p.actions_done as f32 / p.actions_total.max(1) as f32
    }
    .clamp(0.0, 1.0)
}

/// A progress callback for a worker thread that sends the status-bar text to
/// the window, at most every 60 ms so a big file does not flood it.
fn progress_reporter(tx: Sender<Msg>, id: u64, verb: &'static str) -> impl Fn(ExecProgress) + Sync {
    let started = std::time::Instant::now();
    let last_sent = std::sync::atomic::AtomicU64::new(u64::MAX);
    move |p: ExecProgress| {
        let now = started.elapsed().as_millis() as u64;
        let prev = last_sent.load(std::sync::atomic::Ordering::Relaxed);
        let finished = p.actions_done >= p.actions_total;
        if prev == u64::MAX || now.saturating_sub(prev) >= 60 || finished {
            last_sent.store(now, std::sync::atomic::Ordering::Relaxed);
            let _ = tx.send(Msg::OpProgress {
                id,
                text: transfer_text(verb, &p),
                fraction: transfer_fraction(&p),
            });
        }
    }
}

/// Start the background operation's bookkeeping: the status-bar bar, the
/// token the red X uses, and what is running.
fn begin_op(
    ctrl: &Ctrl,
    kind: OpKind,
    dest: String,
    rels: &[PathBuf],
    sides: [bool; 2],
) -> (u64, CancelToken, Sender<Msg>) {
    let cancel = CancelToken::new();
    let (id, tx, model) = {
        let mut c = ctrl.borrow_mut();
        let id = c.next_op_id;
        c.next_op_id += 1;
        c.ops.push(RunningOp {
            id,
            kind,
            dest,
            cancel: cancel.clone(),
            rels: rels.to_vec(),
            sides,
        });
        (id, c.tx.clone(), c.ops_model.clone())
    };
    let verb = match kind {
        OpKind::Copy => "Copying",
        OpKind::Move => "Moving",
        OpKind::Delete => "Deleting",
    };
    model.push(OpRow {
        id: id as i32,
        text: SharedString::from(format!("{verb}…")),
        fraction: 0.0,
    });
    (id, cancel, tx)
}

/// Update an operation's status-bar row. `None` text keeps the current text.
fn set_op_row(ctrl: &Ctrl, id: u64, text: Option<String>, fraction: f32) {
    let model = ctrl.borrow().ops_model.clone();
    let Some(row) =
        (0..model.row_count()).find(|&i| model.row_data(i).is_some_and(|r| r.id as u64 == id))
    else {
        // Late progress from an operation that already ended.
        return;
    };
    let mut r = model.row_data(row).unwrap();
    if let Some(t) = text {
        r.text = SharedString::from(t);
    }
    r.fraction = fraction;
    model.set_row_data(row, r);
}

/// Whether two sets of selected items overlap: the same item, or one inside
/// the other.
fn items_overlap(a: &[PathBuf], b: &[PathBuf]) -> bool {
    a.iter()
        .any(|x| b.iter().any(|y| x.starts_with(y) || y.starts_with(x)))
}

/// Why a new copy, move, delete or rename of `rels` on `sides` cannot start
/// now: a comparison is scanning, or a running operation works on the same
/// items. `None` when it may start.
fn op_blocked(ctrl: &Ctrl, w: &MainWindow, rels: &[PathBuf], sides: [bool; 2]) -> Option<String> {
    if w.get_busy() {
        return Some(
            "Wait for the comparison to finish before copying, moving, deleting or renaming."
                .to_string(),
        );
    }
    let c = ctrl.borrow();
    let clash = c
        .ops
        .iter()
        .find(|o| (0..2).any(|s| o.sides[s] && sides[s]) && items_overlap(&o.rels, rels))?;
    let what = match clash.kind {
        OpKind::Copy => "copy",
        OpKind::Move => "move",
        OpKind::Delete => "delete",
    };
    Some(format!(
        "Those items are part of the {what} that is still running. Wait for it to finish."
    ))
}

fn run_transfer(ctrl: &Ctrl, w: &MainWindow, side: usize, rels: Vec<PathBuf>, is_move: bool) {
    let Some((result, _)) = snapshot(ctrl) else {
        return;
    };
    // A copy reads one side and writes the other.
    if let Some(why) = op_blocked(ctrl, w, &rels, [true, true]) {
        w.set_status(SharedString::from(why));
        return;
    }
    let kind = if is_move { OpKind::Move } else { OpKind::Copy };
    let dest = side_title(1 - side).to_lowercase();
    let (id, cancel, tx) = begin_op(ctrl, kind, dest.clone(), &rels, [true, true]);
    let verb = if is_move { "Moving" } else { "Copying" };
    let (left, right) = (result.left_root.clone(), result.right_root.clone());
    let opts = refresh_options(ctrl, w);
    std::thread::spawn(move || {
        let report = progress_reporter(tx.clone(), id, verb);
        let res = if is_move {
            fileops::move_items(&left, &right, core_side(side), &rels, &cancel, &report)
        } else {
            fileops::copy_items(&left, &right, core_side(side), &rels, &cancel, &report)
        };
        let (text, refresh) = match res {
            Ok(rep) => (
                transfer_message(kind, &rep, &dest),
                refresh_after(&result, &opts, &rep.touched, &rep.copied),
            ),
            Err(e) => (
                format!("{} failed: {e}", if is_move { "Move" } else { "Copy" }),
                None,
            ),
        };
        let _ = tx.send(Msg::OpDone { id, text, refresh });
    });
}

fn run_delete(ctrl: &Ctrl, w: &MainWindow, side: usize, rels: Vec<PathBuf>) {
    let Some((result, _)) = snapshot(ctrl) else {
        return;
    };
    let mut sides = [false; 2];
    sides[side] = true;
    if let Some(why) = op_blocked(ctrl, w, &rels, sides) {
        w.set_status(SharedString::from(why));
        return;
    }
    let trash = ctrl.borrow().settings.use_trash;
    let mode = if trash {
        DeleteMode::Trash
    } else {
        DeleteMode::Permanent
    };
    let (id, cancel, tx) = begin_op(ctrl, OpKind::Delete, String::new(), &rels, sides);
    let root = root_of(&result, side).to_path_buf();
    let opts = refresh_options(ctrl, w);
    std::thread::spawn(move || {
        let report = progress_reporter(tx.clone(), id, "Deleting");
        let rep = fileops::remove_items_with(&root, &rels, mode, &cancel, &report);
        let refresh = refresh_after(&result, &opts, &rep.touched, &[]);
        let _ = tx.send(Msg::OpDone {
            id,
            text: delete_message(&rep, trash),
            refresh,
        });
    });
}

/// A copy, move, delete or synchronization is running, so the app must not
/// quit: files would be left half done.
fn work_in_progress(ctrl: &Ctrl, w: &MainWindow) -> Option<&'static str> {
    if !ctrl.borrow().ops.is_empty() {
        Some("a copy, move or delete")
    } else if w.get_sync_running() {
        Some("a synchronization")
    } else {
        None
    }
}

/// Tell the user why the app cannot close right now.
fn ask_wait(ctrl: &Ctrl, w: &MainWindow, what: &str) {
    ctrl.borrow_mut().pending = None;
    w.set_confirm_title(SharedString::from("Still working"));
    w.set_confirm_message(SharedString::from(format!(
        "{what} is still running. Quitting now would leave files partly done.\n\n\
         Wait for it to finish, or stop it with the red X in the status bar first."
    )));
    w.set_confirm_ok(SharedString::from("OK"));
    w.set_confirm_skip_option(false);
    w.set_confirm_skip(false);
    w.set_confirm_cancel(SharedString::from("Cancel"));
    w.set_confirm_info(true);
    w.set_show_confirm(true);
}

/// Quit, unless work is in progress.
fn request_quit(ctrl: &Ctrl, w: &MainWindow) {
    match work_in_progress(ctrl, w) {
        Some(what) => {
            let mut text = what.to_string();
            if let Some(first) = text.get_mut(0..1) {
                first.make_ascii_uppercase();
            }
            ask_wait(ctrl, w, &text);
        }
        None => {
            let _ = slint::quit_event_loop();
        }
    }
}

/// The options an incremental refresh classifies with: the filter now in
/// effect and the mode and tolerance the shown result was made with.
fn refresh_options(ctrl: &Ctrl, w: &MainWindow) -> CompareOptions {
    let mut opts = compare_options(ctrl, w);
    let c = ctrl.borrow();
    opts.mode = c.result_mode;
    opts.mtime_tolerance = c.deep_tolerance;
    opts
}

/// Update `base` for the paths an operation touched, looking at nothing else.
/// `None` when that fails, in which case the caller rescans everything.
fn refresh_after(
    base: &Arc<DiffResult>,
    opts: &CompareOptions,
    touched: &[PathBuf],
    copied: &[PathBuf],
) -> Option<OpRefresh> {
    let refreshed = base
        .refresh_entries(touched, copied, opts, &CancelToken::new())
        .ok()?;
    Some(OpRefresh {
        base: base.clone(),
        refreshed,
        touched: touched.to_vec(),
        copied: copied.to_vec(),
    })
}

/// Show an incremental refresh. Returns false, changing nothing, when the
/// window no longer shows the result it was computed from (a new comparison
/// started, or a content check already changed the entries); the caller then
/// rescans. A running content check is restarted for the entries still
/// unchecked plus the ones that changed.
fn apply_refresh(ctrl: &Ctrl, w: &MainWindow, r: OpRefresh) -> bool {
    let (mode, mut rels) = {
        let c = ctrl.borrow();
        let same = c
            .result
            .as_ref()
            .is_some_and(|cur| Arc::ptr_eq(cur, &r.base));
        if !same || c.cancel.is_some() || w.get_busy() {
            return false;
        }
        let unchecked: Vec<PathBuf> = c
            .deep_pending
            .iter()
            .filter_map(|&i| r.base.entries.get(i))
            .map(|e| e.rel.clone())
            .collect();
        (c.result_mode, unchecked)
    };
    // Entry positions change, so a running check cannot continue as it is.
    cancel_deep(ctrl, w);
    let Refreshed {
        result, pending, ..
    } = r.refreshed;
    drop(r.base);
    rels.extend(pending);
    let jobs = if mode == CompareMode::Metadata {
        Vec::new()
    } else {
        result.content_jobs_for(&rels)
    };
    w.set_summary(SharedString::from(summary_text(&result)));
    {
        // Other operations may still be running, and the user may be choosing
        // items for the next one: keep the selection, minus what is gone.
        let mut c = ctrl.borrow_mut();
        let exists = |rel: &PathBuf, side: usize| {
            result
                .entries
                .binary_search_by(|e| e.rel.cmp(rel))
                .ok()
                .map(|i| &result.entries[i])
                .is_some_and(|e| {
                    if side == 0 {
                        e.left.is_some()
                    } else {
                        e.right.is_some()
                    }
                })
        };
        for (side, set) in c.selection.sets.iter_mut().enumerate() {
            set.retain(|r| exists(r, side));
        }
        if c.pick
            .as_ref()
            .is_some_and(|(side, rel)| !exists(rel, *side))
        {
            c.pick = None;
        }
        c.result = Some(Arc::new(result));
    }
    start_deep_jobs(ctrl, w, mode, jobs);
    rebuild_rows(ctrl, w);
    refresh_selection_flags(ctrl);
    true
}

fn on_op_done(ctrl: &Ctrl, w: &MainWindow, id: u64, msg: String, refresh: Option<OpRefresh>) {
    {
        let mut c = ctrl.borrow_mut();
        c.ops.retain(|o| o.id != id);
        let model = c.ops_model.clone();
        if let Some(row) =
            (0..model.row_count()).find(|&i| model.row_data(i).is_some_and(|r| r.id as u64 == id))
        {
            model.remove(row);
        }
        // The operation ended while the "stop?" question was still open.
        if matches!(c.pending, Some(Pending::StopTransfer { id: p }) if p == id) {
            c.pending = None;
            w.set_show_confirm(false);
        }
    }
    apply_or_redo_refresh(ctrl, w, refresh, 0);
    // The refresh clears the status line; show the outcome after it.
    w.set_status(SharedString::from(msg));
}

/// How many times an incremental refresh is redone on a newer result before
/// giving up and rescanning.
const REFRESH_ATTEMPTS: u32 = 3;

/// Show an incremental refresh. When the comparison changed while it was being
/// made (another operation finished first), redo it on a worker for the newer
/// result; rescan only if that keeps failing or nothing better is possible.
fn apply_or_redo_refresh(ctrl: &Ctrl, w: &MainWindow, refresh: Option<OpRefresh>, attempt: u32) {
    let Some(r) = refresh else {
        refresh_compare(ctrl, w, false);
        return;
    };
    let current = ctrl.borrow().result.clone();
    let redo = current.filter(|cur| {
        !Arc::ptr_eq(cur, &r.base)
            && same_roots(cur, &r.base)
            && !w.get_busy()
            && attempt < REFRESH_ATTEMPTS
    });
    if let Some(cur) = redo {
        let (touched, copied) = (r.touched, r.copied);
        drop(r.base);
        let opts = refresh_options(ctrl, w);
        let tx = ctrl.borrow().tx.clone();
        std::thread::spawn(move || {
            let refresh = refresh_after(&cur, &opts, &touched, &copied);
            let _ = tx.send(Msg::Refreshed {
                refresh,
                attempt: attempt + 1,
            });
        });
        return;
    }
    if !apply_refresh(ctrl, w, r) {
        refresh_compare(ctrl, w, false);
    }
}

/// A redone incremental refresh arrived.
fn on_refreshed(ctrl: &Ctrl, w: &MainWindow, refresh: Option<OpRefresh>, attempt: u32) {
    // Keep whatever the status line says about the operation that finished.
    let status = w.get_status();
    apply_or_redo_refresh(ctrl, w, refresh, attempt);
    if w.get_status().is_empty() {
        w.set_status(status);
    }
}

fn confirm_yes(ctrl: &Ctrl, w: &MainWindow) {
    w.set_show_confirm(false);
    // Take it first: the actions below borrow the controller themselves.
    let pending = ctrl.borrow_mut().pending.take();
    match pending {
        Some(Pending::Copy { side, rels }) => run_transfer(ctrl, w, side, rels, false),
        Some(Pending::Move { side, rels }) => run_transfer(ctrl, w, side, rels, true),
        Some(Pending::Delete { side, rels }) => run_delete(ctrl, w, side, rels),
        Some(Pending::StopTransfer { id }) => {
            // The worker notices at its next step and reports back.
            let fraction = {
                let c = ctrl.borrow();
                let Some(op) = c.ops.iter().find(|o| o.id == id) else {
                    return;
                };
                op.cancel.cancel();
                let model = c.ops_model.clone();
                (0..model.row_count())
                    .filter_map(|i| model.row_data(i))
                    .find(|r| r.id as u64 == id)
                    .map(|r| r.fraction)
                    .unwrap_or(0.0)
            };
            set_op_row(ctrl, id, Some("Stopping…".to_string()), fraction);
        }
        Some(Pending::Compare) => {
            if w.get_confirm_skip() {
                let mut c = ctrl.borrow_mut();
                c.settings.skip_slow_warning = true;
                let _ = c.settings.save();
            }
            run_compare_press(ctrl, w);
        }
        None => {}
    }
}

fn rename_ok(ctrl: &Ctrl, w: &MainWindow) {
    let Some((side, rel)) = ctrl.borrow().rename_target.clone() else {
        return;
    };
    let Some((result, _)) = snapshot(ctrl) else {
        return;
    };
    let mut sides = [false; 2];
    sides[side] = true;
    if let Some(why) = op_blocked(ctrl, w, std::slice::from_ref(&rel), sides) {
        w.set_rename_error(SharedString::from(why));
        return;
    }
    match fileops::rename_item(root_of(&result, side), &rel, w.get_rename_text().as_str()) {
        Ok(new_rel) => {
            {
                let mut c = ctrl.borrow_mut();
                c.rename_target = None;
                rename_paths(&mut c.expanded, &rel, &new_rel);
                rename_paths(&mut c.collapsed, &rel, &new_rel);
            }
            w.set_show_rename(false);
            let opts = refresh_options(ctrl, w);
            let refresh = refresh_after(&result, &opts, &[rel.clone(), new_rel.clone()], &[]);
            if !refresh.is_some_and(|r| apply_refresh(ctrl, w, r)) {
                refresh_compare(ctrl, w, false);
            }
            w.set_status(SharedString::from(format!(
                "Renamed to {}",
                new_rel.display()
            )));
        }
        Err(e) => w.set_rename_error(SharedString::from(e.to_string())),
    }
}

// ---------------------------------------------------------------------------
// Recents and drag-and-drop
// ---------------------------------------------------------------------------

/// Shorten a path for a menu: `~` for the home folder, and an ellipsis in the
/// middle when it is longer than `max` characters.
fn abbreviate_path(p: &str, max: usize) -> String {
    let mut s = p.to_string();
    if let Some(home) = dirs::home_dir() {
        let home = home.to_string_lossy();
        if !home.is_empty() && s.starts_with(home.as_ref()) {
            s = format!("~{}", &s[home.len()..]);
        }
    }
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max || max < 8 {
        return s;
    }
    let keep = max - 1;
    let head = keep / 2;
    let tail = keep - head;
    let h: String = chars[..head].iter().collect();
    let t: String = chars[chars.len() - tail..].iter().collect();
    format!("{h}\u{2026}{t}")
}

fn recent_label(left: &str, right: &str) -> String {
    format!(
        "{}  \u{2194}  {}",
        abbreviate_path(left, 40),
        abbreviate_path(right, 40)
    )
}

/// Push the saved recent comparisons into the File > Recents menu.
fn refresh_recents(ctrl: &Ctrl, w: &MainWindow) {
    let labels: Vec<String> = ctrl
        .borrow()
        .settings
        .recent
        .iter()
        .map(|(l, r)| recent_label(l, r))
        .collect();
    #[cfg(target_os = "macos")]
    crate::menu_macos::set_recents(&labels);
    let model: Vec<SharedString> = labels.into_iter().map(SharedString::from).collect();
    w.set_recent_labels(ModelRc::new(VecModel::from(model)));
}

/// Dropping a file or folder on a half of the window sets that side's path.
/// Two items dropped together fill left then right.
fn install_drag_and_drop(window: &MainWindow, ctrl: &Ctrl) {
    use crate::dnd::{assign, Callbacks, Side};
    let hover_weak = window.as_weak();
    let drop_weak = window.as_weak();
    let ctrl = ctrl.clone();
    crate::dnd::install(
        window,
        Callbacks {
            hover: Box::new(move |side| {
                if let Some(w) = hover_weak.upgrade() {
                    w.set_drop_hover(match side {
                        None => 0,
                        Some(Side::Left) => 1,
                        Some(Side::Right) => 2,
                    });
                }
            }),
            dropped: Box::new(move |side, paths| {
                let Some(w) = drop_weak.upgrade() else { return };
                // Without a pointer position, fill an empty side first.
                let side = side.unwrap_or(if w.get_left_path().trim().is_empty() {
                    Side::Left
                } else {
                    Side::Right
                });
                let (l, r) = assign(&paths, side);
                let show = |p: &Path| SharedString::from(p.to_string_lossy().into_owned());
                if let Some(l) = &l {
                    w.set_left_path(show(l));
                }
                if let Some(r) = &r {
                    w.set_right_path(show(r));
                }
                let msg = match (&l, &r) {
                    (Some(l), Some(_)) => format!(
                        "Set left to {} and right from the second item.",
                        l.display()
                    ),
                    (Some(l), None) => format!("Left set to {}", l.display()),
                    (None, Some(r)) => format!("Right set to {}", r.display()),
                    (None, None) => return,
                };
                w.set_status(SharedString::from(msg));
                refresh_compare(&ctrl, &w, true);
            }),
        },
    );
}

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
    if !ctrl.borrow().ops.is_empty() {
        w.set_status(SharedString::from(
            "Wait for the running copy, move or delete to finish before synchronizing.",
        ));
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
    start_compare_run(ctrl, w, false);
    if std::mem::take(&mut ctrl.borrow_mut().nag_after_sync) {
        show_nag(ctrl, w);
    }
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
    apply_highlight_colors(ctrl, w);
}

fn brush4(c: colors::Rgba) -> slint::Brush {
    slint::Brush::SolidColor(slint::Color::from_argb_u8(c[3], c[0], c[1], c[2]))
}

fn brush3(c: colors::Rgb) -> slint::Brush {
    slint::Brush::SolidColor(slint::Color::from_rgb_u8(c[0], c[1], c[2]))
}

/// Push a derived palette into one window's `Theme` global.
fn push_palette(t: &Theme<'_>, cc: &CompareColors<'_>, p: &colors::Palette) {
    cc.set_row_bg_different(brush4(p.row_bg[0]));
    cc.set_row_bg_left(brush4(p.row_bg[1]));
    cc.set_row_bg_right(brush4(p.row_bg[2]));
    cc.set_row_bg_mismatch(brush4(p.row_bg[3]));
    cc.set_row_bg_error(brush4(p.row_bg[4]));
    cc.set_fg_different(brush3(p.fg[0]));
    cc.set_fg_left(brush3(p.fg[1]));
    cc.set_fg_right(brush3(p.fg[2]));
    cc.set_fg_mismatch(brush3(p.fg[3]));
    cc.set_fg_error(brush3(p.fg[4]));
    cc.set_line_bg_different(brush4(p.line_bg[0]));
    cc.set_line_bg_left(brush4(p.line_bg[1]));
    cc.set_line_bg_right(brush4(p.line_bg[2]));
    cc.set_diff_changed_strong(brush4(p.changed_text));
    // The user's Highlight color wins over the OS selection color.
    t.set_user_highlight(brush3(p.highlight));
    t.set_user_highlight_text(brush3(p.highlight_text));
    t.set_has_user_highlight(true);
}

/// Apply the highlight colors for the current theme to every window.
fn apply_highlight_colors(ctrl: &Ctrl, w: &MainWindow) {
    let dark = w.get_theme_dark();
    let pal = colors::palette(&ctrl.borrow().colors[dark as usize], dark);
    push_palette(&w.global::<Theme>(), &w.global::<CompareColors>(), &pal);
    for (_, d) in &ctrl.borrow().diff_windows {
        push_palette(&d.global::<Theme>(), &d.global::<CompareColors>(), &pal);
    }
}

/// Rebuild the Settings dialog's color rows for a theme.
fn refresh_highlight_rows(ctrl: &Ctrl, dark: bool) {
    let c = ctrl.borrow();
    let set = &c.colors[dark as usize];
    let rows: Vec<HlRow> = (0..colors::COUNT)
        .map(|i| {
            let hex = set.get(i);
            let [r, g, b] = colors::parse_hex(hex).unwrap_or([128, 128, 128]);
            HlRow {
                label: SharedString::from(colors::LABELS[i]),
                color: slint::Color::from_rgb_u8(r, g, b),
                hex: SharedString::from(hex),
            }
        })
        .collect();
    c.hl_model.set_vec(rows);
}

/// Throw away unsaved color edits.
fn reset_colors_from_settings(ctrl: &Ctrl) {
    let mut c = ctrl.borrow_mut();
    c.colors = [
        c.settings.highlight_light.clone(),
        c.settings.highlight_dark.clone(),
    ];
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
    reset_colors_from_settings(ctrl);
    refresh_highlight_rows(ctrl, dark);
    apply_highlight_colors(ctrl, w);
    let font_idx = ctrl.borrow().settings.font_size_index();
    w.set_settings_font_index(font_idx);
    apply_font_index(w, font_idx);
    ctrl.borrow_mut().font_index_before_settings = font_idx;
    {
        let c = ctrl.borrow();
        w.set_settings_mode_index(c.settings.mode_index());
        w.set_settings_use_trash(c.settings.use_trash);
        w.set_settings_slow_warning(!c.settings.skip_slow_warning);
        w.set_settings_use_hash_cache(c.settings.use_hash_cache);
        w.set_settings_cache_max(SharedString::from(crate::license_mgr::group_digits(
            c.settings.hash_cache_max,
        )));
        w.set_settings_error(SharedString::new());
        w.set_settings_context_index(c.settings.context_modifier_index());
    }
    update_cache_info(ctrl, w);
    w.set_show_settings(true);
}

/// Bring the hash cache down to the configured size, on a worker thread (a
/// large delete can take a moment). Nothing happens if it is already within it.
fn prune_hash_cache(ctrl: &Ctrl) {
    let (cache, max) = {
        let c = ctrl.borrow();
        (c.hash_cache.clone(), c.settings.hash_cache_max)
    };
    if let Some(cache) = cache {
        std::thread::spawn(move || cache.prune(max));
    }
}

/// Say how much the hash cache holds, for the Settings dialog.
fn update_cache_info(ctrl: &Ctrl, w: &MainWindow) {
    let text = match &ctrl.borrow().hash_cache {
        Some(cache) => format!(
            "{} remembered.",
            plural(cache.len(), "file hash", "file hashes")
        ),
        None => "Not in use.".to_string(),
    };
    w.set_settings_cache_info(SharedString::from(text));
}

/// Forget every remembered hash (the Clear hash cache button).
fn clear_hash_cache(ctrl: &Ctrl, w: &MainWindow) {
    let cache = ctrl.borrow().hash_cache.clone();
    match cache {
        Some(c) => c.clear(),
        // Switched off right now: still empty the file on disk.
        None => {
            if let Some(c) = crate::license_mgr::hash_cache_path()
                .and_then(|p| SqliteHashCache::open(&p, DEFAULT_MAX_ENTRIES).ok())
            {
                c.clear();
            }
        }
    }
    update_cache_info(ctrl, w);
    w.set_status(SharedString::from("Hash cache cleared."));
}

fn settings_save(ctrl: &Ctrl, w: &MainWindow) {
    // Check what was typed before changing anything; the dialog stays open.
    let cache_max = match crate::license_mgr::parse_hash_cache_max(&w.get_settings_cache_max()) {
        Ok(n) => n,
        Err(e) => {
            w.set_settings_error(SharedString::from(e));
            return;
        }
    };
    w.set_settings_error(SharedString::new());
    let cap_lowered = cache_max < ctrl.borrow().settings.hash_cache_max;
    let dark = w.get_settings_theme_index() != 0;
    let font_idx = w.get_settings_font_index();
    let result = {
        let mut c = ctrl.borrow_mut();
        c.settings.theme = if dark { "Dark".into() } else { "Light".into() };
        c.settings.font_size = Settings::font_size_from_index(font_idx);
        c.settings.compare_mode = Prefs::mode_from_index(w.get_settings_mode_index());
        c.settings.use_trash = w.get_settings_use_trash();
        c.settings.skip_slow_warning = !w.get_settings_slow_warning();
        c.settings.use_hash_cache = w.get_settings_use_hash_cache();
        c.settings.hash_cache_max = cache_max;
        c.hash_cache = match (&c.hash_cache, c.settings.use_hash_cache) {
            (_, false) => None,
            (Some(open), true) => Some(open.clone()),
            (None, true) => open_hash_cache(&c.settings),
        };
        c.settings.context_modifier =
            Prefs::context_modifier_from_index(w.get_settings_context_index());
        c.settings.highlight_light = c.colors[0].clone();
        c.settings.highlight_dark = c.colors[1].clone();
        c.settings.save()
    };
    if cap_lowered {
        prune_hash_cache(ctrl);
    }
    apply_font_index(w, font_idx);
    sync_font_to_diff_windows(ctrl, w);
    w.set_context_modifier(w.get_settings_context_index());
    // New defaults apply to the next comparison.
    w.set_mode_index(w.get_settings_mode_index());
    match result {
        Ok(()) => w.set_status(SharedString::from("Settings saved.")),
        Err(e) => w.set_status(SharedString::from(format!("Failed to save settings: {e}"))),
    }
    w.set_show_settings(false);
}

// ---------------------------------------------------------------------------
// Three-way merge
// ---------------------------------------------------------------------------

thread_local! {
    /// Open merge windows; keeping the handle keeps the window alive.
    static MERGE_WINDOWS: RefCell<Vec<(u64, Merge3Window)>> = const { RefCell::new(Vec::new()) };
}

struct MergeState {
    m: comparecaracal_core::merge3::Merge3,
    /// Region index of each row in the change list.
    rows: Vec<usize>,
    /// Selected region.
    selected: Option<usize>,
    /// The output was edited by hand, so it no longer follows the choices.
    manual: bool,
    dirty: bool,
    left_path: PathBuf,
}

/// File > Merge Three Files: the left and right files come from the main
/// window when both are files, otherwise they are asked for. The common base
/// is always asked for.
///
/// The file dialogs are asynchronous. A blocking dialog would run its own
/// modal loop inside the event-loop callback that started it; on macOS winit
/// then aborts the process if it has an event to deliver meanwhile (for
/// example a drag in the dialog).
fn open_merge3_dialog(ctrl: &Ctrl, main: &MainWindow) {
    let from_field = |s: String| {
        let p = clean_path(&s);
        p.is_file().then_some(p)
    };
    let left_field = from_field(main.get_left_path().to_string());
    let right_field = from_field(main.get_right_path().to_string());
    let (ctrl, weak) = (ctrl.clone(), main.as_weak());
    let _ = slint::spawn_local(async move {
        let left = match left_field {
            Some(p) => p,
            None => match ask_file("Choose the left file", Path::new("")).await {
                Some(p) => p,
                None => return,
            },
        };
        let right = match right_field {
            Some(p) => p,
            None => match ask_file("Choose the right file", &left).await {
                Some(p) => p,
                None => return,
            },
        };
        let Some(base) =
            ask_file("Choose the common base file (the ancestor of both)", &left).await
        else {
            return;
        };
        if let Some(main) = weak.upgrade() {
            open_merge3(&ctrl, &main, &base, &left, &right);
        }
    });
}

/// Ask for one file without blocking the event loop. The dialog starts in the
/// folder of `near`.
async fn ask_file(title: &str, near: &Path) -> Option<PathBuf> {
    let mut d = rfd::AsyncFileDialog::new().set_title(title);
    if let Some(dir) = near.parent().filter(|p| p.is_dir()) {
        d = d.set_directory(dir);
    }
    d.pick_file().await.map(|h| h.path().to_path_buf())
}

fn open_merge3(ctrl: &Ctrl, main: &MainWindow, base: &Path, left: &Path, right: &Path) {
    let mut texts = Vec::new();
    for p in [base, left, right] {
        match read_text_file(p) {
            Ok(t) if t.utf8 => texts.push(t.text),
            Ok(_) => {
                main.set_status(SharedString::from(format!(
                    "{} is not valid UTF-8; it cannot be merged safely.",
                    p.display()
                )));
                return;
            }
            Err(e) => {
                main.set_status(SharedString::from(e));
                return;
            }
        }
    }
    let win = match Merge3Window::new() {
        Ok(w) => w,
        Err(e) => {
            main.set_status(SharedString::from(format!("Could not open window: {e}")));
            return;
        }
    };
    win.set_theme_dark(main.get_theme_dark());
    {
        let dark = main.get_theme_dark();
        let pal = colors::palette(&ctrl.borrow().colors[dark as usize], dark);
        push_palette(&win.global::<Theme>(), &win.global::<CompareColors>(), &pal);
    }
    win.set_base_font_size(main.get_base_font_size());
    win.set_window_icon(main.get_window_icon());
    win.set_mono(SharedString::from(mono_font()));
    win.set_left_title(SharedString::from(format!("Left: {}", left.display())));
    win.set_base_title(SharedString::from(format!("Base: {}", base.display())));
    win.set_right_title(SharedString::from(format!("Right: {}", right.display())));
    win.set_window_title(SharedString::from(format!(
        "Merge {} + {}",
        short_name(&left.to_string_lossy()),
        short_name(&right.to_string_lossy())
    )));

    let m = comparecaracal_core::merge3::Merge3::new(&texts[0], &texts[1], &texts[2]);
    let st = Rc::new(RefCell::new(MergeState {
        m,
        rows: Vec::new(),
        selected: None,
        manual: false,
        dirty: false,
        left_path: left.to_path_buf(),
    }));
    {
        let first = st.borrow().m.next_conflict(None);
        st.borrow_mut().selected = first;
    }
    merge3_render(&win, &st, true);

    {
        let (w, st) = (win.as_weak(), st.clone());
        win.on_select(move |row| {
            let Some(w) = w.upgrade() else { return };
            let region = st.borrow().rows.get(row as usize).copied();
            st.borrow_mut().selected = region;
            merge3_render(&w, &st, true);
        });
    }
    for forward in [true, false] {
        let (w, st) = (win.as_weak(), st.clone());
        let f = move || {
            let Some(w) = w.upgrade() else { return };
            let next = {
                let s = st.borrow();
                let from = s.selected;
                if forward {
                    s.m.next_conflict(from).or_else(|| s.m.next_conflict(None))
                } else {
                    s.m.prev_conflict(from)
                        .or_else(|| s.m.conflicts().last().copied())
                }
            };
            if next.is_none() {
                w.set_status(SharedString::from("There are no conflicts."));
                return;
            }
            st.borrow_mut().selected = next;
            merge3_render(&w, &st, true);
        };
        if forward {
            win.on_next_conflict(f);
        } else {
            win.on_prev_conflict(f);
        }
    }
    {
        let (w, st) = (win.as_weak(), st.clone());
        win.on_take(move |how| {
            use comparecaracal_core::merge3::Resolution;
            let Some(w) = w.upgrade() else { return };
            {
                let mut s = st.borrow_mut();
                let Some(sel) = s.selected else { return };
                let how = match how {
                    0 => Resolution::Left,
                    1 => Resolution::Right,
                    2 => Resolution::Both,
                    _ => Resolution::Base,
                };
                s.m.resolve(sel, how);
                s.dirty = true;
            }
            merge3_render(&w, &st, true);
        });
    }
    {
        let (w, st) = (win.as_weak(), st.clone());
        win.on_edited(move |_| {
            let Some(w) = w.upgrade() else { return };
            let mut s = st.borrow_mut();
            s.manual = true;
            s.dirty = true;
            w.set_manual(true);
            w.set_dirty(true);
            w.set_status(SharedString::from(
                "Edited by hand. Use Discard Manual Edits to go back to the Take choices.",
            ));
        });
    }
    {
        let (w, st) = (win.as_weak(), st.clone());
        win.on_discard_manual(move || {
            let Some(w) = w.upgrade() else { return };
            st.borrow_mut().manual = false;
            merge3_render(&w, &st, false);
        });
    }
    {
        let (w, st) = (win.as_weak(), st.clone());
        win.on_save(move || {
            let Some(w) = w.upgrade() else { return };
            let (manual, unresolved, left) = {
                let s = st.borrow();
                (s.manual, s.m.unresolved_count(), s.left_path.clone())
            };
            if !manual && unresolved > 0 {
                w.set_status(SharedString::from(format!(
                    "{unresolved} conflict(s) are not resolved. Take left, right or both for each, or edit the output."
                )));
                return;
            }
            let text = w.get_output().to_string();
            let mut d = rfd::FileDialog::new().set_title("Save merged file");
            if let Some(dir) = left.parent() {
                d = d.set_directory(dir);
            }
            if let Some(n) = left.file_name() {
                d = d.set_file_name(n.to_string_lossy());
            }
            let Some(path) = d.save_file() else { return };
            match comparecaracal_core::merge::save_text(&path, &text) {
                Ok(()) => {
                    st.borrow_mut().dirty = false;
                    w.set_dirty(false);
                    let marker = text.lines().any(|l| l.starts_with("<<<<<<< "));
                    w.set_status(SharedString::from(format!(
                        "Saved {}{}",
                        path.display(),
                        if marker { " (conflict markers are still in the text)" } else { "" }
                    )));
                }
                Err(e) => w.set_status(SharedString::from(format!("Save failed: {e}"))),
            }
        });
    }

    let id = {
        let mut c = ctrl.borrow_mut();
        let id = c.next_window_id;
        c.next_window_id += 1;
        id
    };
    let forget = move || {
        slint::Timer::single_shot(Duration::from_millis(0), move || {
            MERGE_WINDOWS.with(|m| m.borrow_mut().retain(|(i, _)| *i != id));
        });
    };
    {
        let (w, st) = (win.as_weak(), st.clone());
        win.window().on_close_requested(move || {
            if st.borrow().dirty {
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
        let w = win.as_weak();
        win.on_discard_close(move || {
            if let Some(w) = w.upgrade() {
                w.set_show_discard(false);
                let _ = w.hide();
            }
            forget();
        });
    }
    if win.show().is_ok() {
        MERGE_WINDOWS.with(|m| m.borrow_mut().push((id, win)));
    }
}

/// Byte offset of the start of line `line` (0-based) in `text`.
fn line_offset(text: &str, line: usize) -> usize {
    text.split_inclusive('\n').take(line).map(str::len).sum()
}

/// Refresh the merge window from its state. `goto` scrolls the output to the
/// selected region (not possible once the output has been edited by hand).
fn merge3_render(win: &Merge3Window, st: &Rc<RefCell<MergeState>>, goto: bool) {
    use comparecaracal_core::merge3::{Region, RegionKind, Resolution};
    let mut s = st.borrow_mut();
    let changed = s.m.changed();
    let mut items = Vec::new();
    let (mut nconf, mut nchg) = (0, 0);
    for &i in &changed {
        let Region::Changed {
            kind, resolution, ..
        } = &s.m.regions()[i]
        else {
            continue;
        };
        let (text, state) = if *kind == RegionKind::Conflict {
            nconf += 1;
            let how = match resolution {
                Resolution::Unresolved => "unresolved",
                Resolution::Left => "took left",
                Resolution::Right => "took right",
                Resolution::Both => "took both",
                Resolution::BothRightFirst => "took both",
                Resolution::Base => "took base",
                Resolution::Manual(_) => "edited",
            };
            (
                format!("Conflict {nconf}: {how}"),
                (*resolution != Resolution::Unresolved) as i32,
            )
        } else {
            nchg += 1;
            let who = match kind {
                RegionKind::LeftOnly => "left only",
                RegionKind::RightOnly => "right only",
                _ => "same on both",
            };
            (format!("Change {nchg}: {who}"), 2)
        };
        items.push(MergeItem {
            text: SharedString::from(text),
            state,
        });
    }
    s.rows = changed;
    let sel_row = s
        .selected
        .and_then(|r| s.rows.iter().position(|&x| x == r))
        .map(|p| p as i32)
        .unwrap_or(-1);
    win.set_items(ModelRc::new(VecModel::from(items)));
    win.set_selected(sel_row);
    win.set_unresolved(s.m.unresolved_count() as i32);
    win.set_manual(s.manual);
    win.set_dirty(s.dirty);
    let (l, b, r) = match s.selected.and_then(|i| s.m.regions().get(i)) {
        Some(Region::Changed {
            base, left, right, ..
        }) => (left.join("\n"), base.join("\n"), right.join("\n")),
        _ => Default::default(),
    };
    win.set_sel_left(SharedString::from(l));
    win.set_sel_base(SharedString::from(b));
    win.set_sel_right(SharedString::from(r));
    if !s.manual {
        win.set_output(SharedString::from(s.m.merged_text()));
        if goto {
            if let Some(range) = s.selected.and_then(|i| s.m.region_output_lines(i)) {
                let text = win.get_output().to_string();
                let a = line_offset(&text, range.start);
                let z = line_offset(&text, range.end).max(a);
                win.set_goto_start(a as i32);
                win.set_goto_end(z as i32);
                win.set_goto_serial(win.get_goto_serial() + 1);
            }
        }
    }
    win.set_status(SharedString::from(format!(
        "{nconf} conflict(s), {nchg} automatic change(s), {} unresolved",
        s.m.unresolved_count()
    )));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_files_or_two_folders_compare_on_open() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let (f1, f2) = (dir.join("Cargo.toml"), dir.join("build.rs"));
        let src = dir.join("src");
        assert!(compare_on_open(&f1, &f2));
        assert!(compare_on_open(dir, &src));
        assert!(!compare_on_open(&f1, &src));
        assert!(!compare_on_open(&f1, &dir.join("missing")));
    }

    #[test]
    fn longest_line_sets_scroll_width() {
        let row = |l: &str, r: &str| DiffRow {
            left_text: l.into(),
            right_text: r.into(),
            ..Default::default()
        };
        assert_eq!(max_cols(&[]), 0);
        assert_eq!(
            max_cols(&[row("abc", "abcdef"), row("héllo wörld", "")]),
            11
        );
    }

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
    fn long_paths_are_shortened_in_the_middle() {
        let s = abbreviate_path(
            "/a/very/long/path/that/keeps/going/and/going/to/some/file.txt",
            24,
        );
        assert_eq!(s.chars().count(), 24);
        assert!(s.contains('\u{2026}'));
        assert!(s.starts_with("/a/very/") && s.ends_with("file.txt"));
        assert_eq!(abbreviate_path("/short", 24), "/short");
        if let Some(home) = dirs::home_dir() {
            let p = format!("{}/docs", home.display());
            assert_eq!(abbreviate_path(&p, 40), "~/docs");
        }
    }

    #[test]
    fn recent_labels_show_both_sides() {
        assert_eq!(recent_label("/a", "/b"), "/a  \u{2194}  /b");
    }

    #[test]
    fn folder_toggle_single_and_recursive() {
        let a = Path::new("a");
        let kids = vec![PathBuf::from("a/b"), PathBuf::from("a/b/c")];
        // Side-by-Side: the set holds open folders; everything starts closed.
        let mut open: HashSet<PathBuf> = HashSet::new();
        toggle_folder_state(&mut open, true, a, &kids, false);
        assert_eq!(open, HashSet::from([PathBuf::from("a")]));
        toggle_folder_state(&mut open, true, a, &kids, true); // open -> close all
        assert!(open.is_empty());
        toggle_folder_state(&mut open, true, a, &kids, true); // closed -> open all
        assert_eq!(open.len(), 3);
        // Unified: the set holds closed folders; everything starts open.
        let mut closed: HashSet<PathBuf> = HashSet::new();
        toggle_folder_state(&mut closed, false, a, &kids, true); // open -> close all
        assert_eq!(closed.len(), 3);
        toggle_folder_state(&mut closed, false, a, &kids, true); // closed -> open all
        assert!(closed.is_empty());
        // A plain click leaves subfolders alone.
        let mut closed = HashSet::from([PathBuf::from("a/b")]);
        toggle_folder_state(&mut closed, false, a, &kids, false);
        assert_eq!(
            closed,
            HashSet::from([PathBuf::from("a/b"), PathBuf::from("a")])
        );
    }

    #[test]
    fn parent_folders() {
        assert_eq!(parent_dir("/a/b/c").as_deref(), Some("/a/b"));
        assert_eq!(parent_dir("/a/b/c/").as_deref(), Some("/a/b"));
        assert_eq!(parent_dir("  \"/a/b\" ").as_deref(), Some("/a"));
        assert_eq!(parent_dir("/a").as_deref(), Some("/"));
        assert_eq!(parent_dir("/"), None);
        assert_eq!(parent_dir(""), None);
        assert_eq!(parent_dir("   "), None);
        assert_eq!(parent_dir("relative"), None);
        assert_eq!(parent_dir("rel/leaf").as_deref(), Some("rel"));
    }

    #[test]
    fn hidden_items_follow_the_active_filter_only() {
        // None: hidden items stay hidden.
        assert!(!effective_filter(None).show_hidden);
        // A filter without the box set keeps them hidden.
        let plain = NamedFilter {
            name: "plain".into(),
            filter: Filter::default(),
        };
        assert!(!effective_filter(Some(plain)).show_hidden);
        // Only the filter's own checkbox reveals them.
        let shown = NamedFilter {
            name: "shown".into(),
            filter: Filter {
                show_hidden: true,
                ..Default::default()
            },
        };
        assert!(effective_filter(Some(shown)).show_hidden);
    }

    #[test]
    fn refresh_needs_both_sides_and_skips_file_pairs_unless_asked() {
        let dir = std::env::temp_dir().join(format!("cc-refresh-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.txt"), dir.join("b.txt"));
        std::fs::write(&a, "x").unwrap();
        std::fs::write(&b, "y").unwrap();
        let (a, b, d) = (
            a.to_string_lossy().into_owned(),
            b.to_string_lossy().into_owned(),
            dir.to_string_lossy().into_owned(),
        );
        // One side missing: nothing to compare yet.
        assert!(!refresh_wanted(&d, "", true));
        assert!(!refresh_wanted("  ", &d, false));
        // Two folders refresh for any reason.
        assert!(refresh_wanted(&d, &d, false));
        assert!(refresh_wanted(&d, &d, true));
        // Two files: only when the user asked (browse, drop, up), never for a
        // filter change.
        assert!(refresh_wanted(&a, &b, true));
        assert!(!refresh_wanted(&a, &b, false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_as_base_updates_the_right_paths() {
        let (l, r) = (Path::new("/data/left"), Path::new("/data/right"));
        let rel = Path::new("src/lib");
        // From the left list: only the left path changes.
        assert_eq!(
            base_paths(l, r, selection::LEFT, rel, false),
            (Some(PathBuf::from("/data/left/src/lib")), None)
        );
        // From the right list: only the right path changes.
        assert_eq!(
            base_paths(l, r, selection::RIGHT, rel, false),
            (None, Some(PathBuf::from("/data/right/src/lib")))
        );
        // Both: each side moves into the same folder.
        assert_eq!(
            base_paths(l, r, selection::LEFT, rel, true),
            (
                Some(PathBuf::from("/data/left/src/lib")),
                Some(PathBuf::from("/data/right/src/lib"))
            )
        );
    }

    #[test]
    fn rebasing_keeps_only_what_is_inside_the_new_base() {
        let mut set: HashSet<PathBuf> = ["a", "a/b", "a/b/c", "x/y", "ab"]
            .iter()
            .map(PathBuf::from)
            .collect();
        rebase_paths(&mut set, Path::new("a"));
        let want: HashSet<PathBuf> = ["b", "b/c"].iter().map(PathBuf::from).collect();
        assert_eq!(set, want);
    }

    #[test]
    fn renaming_moves_open_folders_with_it() {
        let mut set: HashSet<PathBuf> = ["a", "a/b", "other", "ab"]
            .iter()
            .map(PathBuf::from)
            .collect();
        rename_paths(&mut set, Path::new("a"), Path::new("z"));
        let want: HashSet<PathBuf> = ["z", "z/b", "other", "ab"]
            .iter()
            .map(PathBuf::from)
            .collect();
        assert_eq!(set, want);
    }

    fn exec_progress(
        done: usize,
        total: usize,
        b_done: u64,
        b_total: u64,
        cur: &str,
    ) -> ExecProgress {
        ExecProgress {
            actions_done: done,
            actions_total: total,
            bytes_done: b_done,
            bytes_total: b_total,
            current: PathBuf::from(cur),
        }
    }

    #[test]
    fn copy_progress_text_names_the_file_and_counts() {
        let p = exec_progress(4, 12, 1024 * 1024 * 3, 1024 * 1024 * 8, "docs/a.txt");
        assert_eq!(
            transfer_text("Copying", &p),
            "Copying 5 of 12: a.txt (3.0 MB of 8.0 MB)"
        );
        // Only folders or empty files: no byte figures.
        let q = exec_progress(0, 3, 0, 0, "newdir");
        assert_eq!(transfer_text("Moving", &q), "Moving 1 of 3: newdir");
        // Never "13 of 12".
        let done = exec_progress(12, 12, 8, 8, "z");
        assert!(transfer_text("Copying", &done).starts_with("Copying 12 of 12"));
    }

    #[test]
    fn the_status_shows_only_the_file_name() {
        assert_eq!(base_name(Path::new("docs/deep/readme.txt")), "readme.txt");
        assert_eq!(base_name(Path::new("a.txt")), "a.txt");
        assert_eq!(base_name(Path::new("some/folder")), "folder");
        let p = exec_progress(0, 3, 0, 0, "photos/2026/trip/img_001.jpg");
        assert_eq!(
            transfer_text("Deleting", &p),
            "Deleting 1 of 3: img_001.jpg"
        );
    }

    #[test]
    fn transfer_fraction_uses_bytes_then_item_count() {
        assert_eq!(transfer_fraction(&exec_progress(1, 4, 25, 100, "a")), 0.25);
        assert_eq!(transfer_fraction(&exec_progress(1, 4, 0, 0, "a")), 0.25);
        assert_eq!(transfer_fraction(&exec_progress(0, 0, 0, 0, "a")), 0.0);
        assert_eq!(transfer_fraction(&exec_progress(4, 4, 120, 100, "a")), 1.0);
    }

    #[test]
    fn counts_are_spelled_out() {
        assert_eq!(count_phrase(0, 0), "nothing");
        assert_eq!(count_phrase(1, 0), "1 file");
        assert_eq!(count_phrase(3, 0), "3 files");
        assert_eq!(count_phrase(0, 1), "1 folder");
        assert_eq!(count_phrase(0, 2), "2 folders");
        assert_eq!(count_phrase(1, 1), "1 file and 1 folder");
        assert_eq!(count_phrase(12, 3), "12 files and 3 folders");
    }

    fn report(files: usize, folders: usize) -> Report {
        Report {
            files,
            folders,
            ..Default::default()
        }
    }

    #[test]
    fn transfer_messages_report_counts_size_and_skipped_files() {
        let mut r = report(3, 2);
        r.bytes_copied = 5 * 1024 * 1024;
        assert_eq!(
            transfer_message(OpKind::Copy, &r, "right"),
            "Copied 3 files and 2 folders (5.0 MB) to the right side."
        );
        assert_eq!(
            transfer_message(OpKind::Move, &report(1, 0), "left"),
            "Moved 1 file to the left side."
        );
        r.skipped = 4;
        let m = transfer_message(OpKind::Copy, &r, "right");
        assert!(
            m.ends_with("4 files were already up to date, not copied."),
            "{m}"
        );
        let one = Report {
            skipped: 1,
            files: 2,
            ..Default::default()
        };
        assert!(
            transfer_message(OpKind::Copy, &one, "right").contains("1 file was already up to date")
        );
        // Everything was already there.
        let all_same = Report {
            skipped: 5,
            ..Default::default()
        };
        let m = transfer_message(OpKind::Copy, &all_same, "right");
        assert!(
            m.starts_with("Nothing to copy:") && m.contains("5 files were"),
            "{m}"
        );
        assert_eq!(
            transfer_message(OpKind::Copy, &Report::default(), "right"),
            "Nothing to do."
        );
    }

    #[test]
    fn stopped_and_failed_transfers_say_what_happened() {
        let stopped = Report {
            files: 2,
            folders: 1,
            cancelled: true,
            ..Default::default()
        };
        let m = transfer_message(OpKind::Copy, &stopped, "right");
        assert!(
            m.starts_with("Copying stopped after 2 files and 1 folder"),
            "{m}"
        );
        assert!(m.contains("remain in the right folder"), "{m}");
        let m = transfer_message(OpKind::Move, &stopped, "right");
        assert!(
            m.starts_with("Moving stopped after") && m.contains("originals were kept"),
            "{m}"
        );
        let m = transfer_message(
            OpKind::Copy,
            &Report {
                cancelled: true,
                ..Default::default()
            },
            "right",
        );
        assert_eq!(
            m,
            "Copying stopped before anything was done. Nothing was removed."
        );
        let failed = Report {
            files: 3,
            failed: vec![(PathBuf::from("a/b.txt"), "denied".to_string())],
            ..Default::default()
        };
        let m = transfer_message(OpKind::Copy, &failed, "right");
        assert!(
            m.contains("Copied 3 files; 1 failed. First: b.txt: denied"),
            "{m}"
        );
    }

    #[test]
    fn delete_messages_report_counts() {
        let ok = fileops::RemoveReport {
            files: 4,
            folders: 2,
            ..Default::default()
        };
        assert_eq!(delete_message(&ok, false), "Deleted 4 files and 2 folders.");
        assert_eq!(
            delete_message(&ok, true),
            "Moved 4 files and 2 folders to the Trash."
        );
        let stopped = fileops::RemoveReport {
            files: 3,
            cancelled: true,
            ..Default::default()
        };
        assert_eq!(
            delete_message(&stopped, false),
            "Deleting stopped after 3 files. The rest was left in place."
        );
        assert_eq!(
            delete_message(
                &fileops::RemoveReport {
                    cancelled: true,
                    ..Default::default()
                },
                false
            ),
            "Deleting stopped before anything was deleted."
        );
        let failed = fileops::RemoveReport {
            files: 1,
            failed: vec![(PathBuf::from("x"), "busy".into())],
            ..Default::default()
        };
        assert!(delete_message(&failed, false).contains("1 could not be deleted. First: x: busy"));
        assert_eq!(
            delete_message(&fileops::RemoveReport::default(), false),
            "Nothing to delete."
        );
    }

    #[test]
    fn sync_mode_indexes() {
        assert_eq!(sync_mode_for(0), SyncMode::Mirror { from: Side::Left });
        assert_eq!(sync_mode_for(3), SyncMode::Update { from: Side::Right });
        assert_eq!(sync_mode_for(4), SyncMode::TwoWay);
    }
}

/// End-to-end tests of the selection, right-click menu and item actions. They
/// build the real window on Slint's testing backend and drive the same
/// callbacks the mouse does, then check what happened on disk.
#[cfg(test)]
mod ui_tests {
    use super::*;
    use std::fs;

    struct Harness {
        w: MainWindow,
        ctrl: Ctrl,
        rx: Receiver<Msg>,
        l: PathBuf,
        r: PathBuf,
        _dir: tempfile::TempDir,
    }

    fn put(root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
    }

    fn harness() -> Harness {
        // The testing backend can be set up once per thread; a test may build
        // several windows.
        thread_local! {
            static BACKEND_READY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        if !BACKEND_READY.with(|r| r.replace(true)) {
            i_slint_backend_testing::init_no_event_loop();
        }
        let dir = tempfile::tempdir().unwrap();
        // Settings go to a folder inside the test's own temp dir.
        glowingcat_rust_kit::paths::set_home_for_thread(Some(dir.path().join("home")));
        let (l, r) = (dir.path().join("l"), dir.path().join("r"));
        put(&l, "a.txt", "left only file");
        put(&l, "both.txt", "same");
        put(&l, "dir/x.txt", "x");
        put(&l, "sub/s.txt", "S");
        put(&r, "both.txt", "same");
        put(&r, "dir/y.txt", "y");
        put(&r, "r_only.txt", "right only file");
        let (tx, rx) = channel();
        let settings = Settings {
            app: Prefs {
                use_trash: false, // tests must never touch the real Trash
                ..Prefs::defaults()
            },
            ..Settings::default()
        };
        let ctrl = new_controller(settings, tx);
        let w = MainWindow::new().unwrap();
        w.set_view_mode(1);
        w.set_filter_index(0); // show everything, including identical files
        wire_callbacks(&w, &ctrl);
        w.set_left_path(SharedString::from(l.to_string_lossy().into_owned()));
        w.set_right_path(SharedString::from(r.to_string_lossy().into_owned()));
        let h = Harness {
            w,
            ctrl,
            rx,
            l,
            r,
            _dir: dir,
        };
        recompare(&h);
        h
    }

    /// Run the comparison for the paths in the window and show the result.
    fn recompare(h: &Harness) {
        let (l, r) = (
            PathBuf::from(h.w.get_left_path().as_str()),
            PathBuf::from(h.w.get_right_path().as_str()),
        );
        let res = compare_dirs(
            &l,
            &r,
            &CompareOptions::default(),
            &CancelToken::new(),
            &|_| {},
        )
        .unwrap();
        on_compare_done(&h.ctrl, &h.w, Ok(res));
    }

    /// Wait for background work (copies, re-compares) to finish.
    fn settle(h: &Harness) {
        for _ in 0..100 {
            std::thread::sleep(Duration::from_millis(30));
            drain_messages(&h.ctrl, &h.w, &h.rx);
            let idle = |h: &Harness| {
                !h.w.get_busy() && !h.w.get_deep_running() && h.ctrl.borrow().ops.is_empty()
            };
            if idle(h) && h.rx.try_recv().is_err() {
                // One more pass in case a refresh was just queued.
                std::thread::sleep(Duration::from_millis(30));
                drain_messages(&h.ctrl, &h.w, &h.rx);
                if idle(h) {
                    return;
                }
            }
        }
        panic!("background work did not finish");
    }

    fn row(h: &Harness, name: &str) -> i32 {
        let rows = h.w.get_rows();
        (0..rows.row_count())
            .find(|&i| rows.row_data(i).is_some_and(|r| r.name == name))
            .unwrap_or_else(|| panic!("no row named {name}")) as i32
    }

    fn expand(h: &Harness, name: &str) {
        h.w.invoke_toggle_dir(row(h, name), false);
    }

    fn select(h: &Harness, name: &str, side: i32) {
        h.w.invoke_row_clicked(row(h, name), side, false, false);
    }

    fn open_menu(h: &Harness, name: &str, side: i32) -> Vec<(String, bool)> {
        h.w.invoke_row_context(row(h, name), side);
        let items = h.w.get_ctx_items();
        (0..items.row_count())
            .filter_map(|i| items.row_data(i))
            .filter(|it| !it.separator)
            .map(|it| (it.text.to_string(), it.enabled))
            .collect()
    }

    fn menu_has(menu: &[(String, bool)], text: &str) -> bool {
        menu.iter().any(|(t, _)| t == text)
    }

    fn menu_enabled(menu: &[(String, bool)], text: &str) -> bool {
        menu.iter().any(|(t, e)| t == text && *e)
    }

    #[test]
    fn right_click_opens_the_menu_without_panicking() {
        let h = harness();
        let menu = open_menu(&h, "a.txt", 0);
        for t in [
            "Set as Base",
            "Copy to Right",
            "Move to Right",
            "Delete…",
            "Rename…",
            "Show in OS",
            "Compare to Right",
            "Compare to…",
        ] {
            assert!(menu_has(&menu, t), "missing {t}: {menu:?}");
        }
        // A file that exists only here has nothing to compare with.
        assert!(!menu_enabled(&menu, "Compare to Right"));
        assert!(menu_enabled(&menu, "Copy to Right"));
        // The menu is built for the list that was clicked.
        let right = open_menu(&h, "r_only.txt", 1);
        assert!(menu_has(&right, "Copy to Left"), "{right:?}");
        assert!(h.w.get_ctx_height() > 100.0);
    }

    #[test]
    fn right_click_on_a_blank_cell_has_no_menu() {
        let h = harness();
        assert!(open_menu(&h, "a.txt", 1).is_empty());
    }

    #[test]
    fn copy_to_right_copies_the_file() {
        let h = harness();
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("copy".into());
        settle(&h);
        assert_eq!(
            fs::read_to_string(h.r.join("a.txt")).unwrap(),
            "left only file"
        );
        assert!(h.l.join("a.txt").exists(), "copy keeps the original");
    }

    #[test]
    fn copy_to_left_from_the_right_list() {
        let h = harness();
        select(&h, "r_only.txt", 1);
        h.w.invoke_ctx_action("copy".into());
        settle(&h);
        assert_eq!(
            fs::read_to_string(h.l.join("r_only.txt")).unwrap(),
            "right only file"
        );
    }

    #[test]
    fn copying_a_folder_brings_everything_in_it() {
        let h = harness();
        select(&h, "sub", 0);
        h.w.invoke_ctx_action("copy".into());
        settle(&h);
        assert_eq!(fs::read_to_string(h.r.join("sub/s.txt")).unwrap(), "S");
    }

    #[test]
    fn move_to_right_removes_the_original() {
        let h = harness();
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("move".into());
        settle(&h);
        assert!(h.r.join("a.txt").exists());
        assert!(!h.l.join("a.txt").exists());
    }

    #[test]
    fn multiple_selected_items_are_copied_together() {
        let h = harness();
        select(&h, "a.txt", 0);
        h.w.invoke_row_clicked(row(&h, "sub"), 0, false, true); // Ctrl/Cmd-click adds
        h.w.invoke_ctx_action("copy".into());
        settle(&h);
        assert!(h.r.join("a.txt").exists());
        assert!(h.r.join("sub/s.txt").exists());
    }

    #[test]
    fn copy_that_would_replace_a_file_asks_first() {
        let h = harness();
        put(&h.l, "both.txt", "NEW left version");
        recompare(&h);
        select(&h, "both.txt", 0);
        h.w.invoke_ctx_action("copy".into());
        assert!(h.w.get_show_confirm(), "replacing needs confirmation");
        assert_eq!(fs::read_to_string(h.r.join("both.txt")).unwrap(), "same");
        // Cancelling changes nothing.
        h.w.invoke_confirm_no();
        assert!(!h.w.get_show_confirm());
        assert_eq!(fs::read_to_string(h.r.join("both.txt")).unwrap(), "same");
        // Confirming copies.
        h.w.invoke_ctx_action("copy".into());
        h.w.invoke_confirm_yes();
        settle(&h);
        assert_eq!(
            fs::read_to_string(h.r.join("both.txt")).unwrap(),
            "NEW left version"
        );
    }

    #[test]
    fn delete_asks_and_only_deletes_when_confirmed() {
        let h = harness();
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("delete".into());
        assert!(h.w.get_show_confirm());
        h.w.invoke_confirm_no();
        assert!(h.l.join("a.txt").exists(), "cancel keeps the file");
        h.w.invoke_ctx_action("delete".into());
        h.w.invoke_confirm_yes();
        settle(&h);
        assert!(!h.l.join("a.txt").exists());
        assert!(h.l.join("both.txt").exists(), "other files are untouched");
    }

    #[test]
    fn delete_removes_a_selected_folder() {
        let h = harness();
        select(&h, "sub", 0);
        h.w.invoke_ctx_action("delete".into());
        h.w.invoke_confirm_yes();
        settle(&h);
        assert!(!h.l.join("sub").exists());
    }

    #[test]
    fn rename_changes_the_name_on_disk() {
        let h = harness();
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("rename".into());
        assert!(h.w.get_show_rename());
        assert_eq!(h.w.get_rename_text(), "a.txt");
        // A name that already exists is refused and the dialog stays open.
        h.w.set_rename_text("both.txt".into());
        h.w.invoke_rename_ok();
        assert!(h.w.get_show_rename());
        assert!(!h.w.get_rename_error().is_empty());
        assert!(h.l.join("a.txt").exists());
        h.w.set_rename_text("renamed.txt".into());
        h.w.invoke_rename_ok();
        settle(&h);
        assert!(!h.w.get_show_rename());
        assert!(h.l.join("renamed.txt").exists() && !h.l.join("a.txt").exists());
    }

    #[test]
    fn set_as_base_changes_that_side_and_recompares() {
        let h = harness();
        select(&h, "dir", 0);
        h.w.invoke_ctx_action("base".into());
        settle(&h);
        assert_eq!(
            h.w.get_left_path().as_str(),
            h.l.join("dir").to_string_lossy()
        );
        assert_eq!(
            h.w.get_right_path().as_str(),
            h.r.to_string_lossy(),
            "right unchanged"
        );
        let result = h.ctrl.borrow().result.clone().unwrap();
        assert_eq!(result.left_root, h.l.join("dir"));
        assert_eq!(result.right_root, h.r);
    }

    #[test]
    fn set_both_as_base_changes_both_sides_and_recompares() {
        let h = harness();
        select(&h, "dir", 0);
        let menu = open_menu(&h, "dir", 0);
        assert!(menu_has(&menu, "Set Both as Base"));
        h.w.invoke_ctx_action("base-both".into());
        settle(&h);
        assert_eq!(
            h.w.get_left_path().as_str(),
            h.l.join("dir").to_string_lossy()
        );
        assert_eq!(
            h.w.get_right_path().as_str(),
            h.r.join("dir").to_string_lossy()
        );
        let result = h.ctrl.borrow().result.clone().unwrap();
        assert_eq!(result.left_root, h.l.join("dir"));
        assert_eq!(result.right_root, h.r.join("dir"));
    }

    #[test]
    fn set_both_as_base_is_offered_only_when_both_sides_have_the_folder() {
        let h = harness();
        let only_left = open_menu(&h, "sub", 0);
        assert!(!menu_has(&only_left, "Set Both as Base"));
        let both = open_menu(&h, "dir", 0);
        assert!(menu_has(&both, "Set Both as Base"));
    }

    #[test]
    fn compare_to_the_other_side_opens_the_diff() {
        let h = harness();
        put(&h.l, "both.txt", "left version\n");
        put(&h.r, "both.txt", "right version\n");
        recompare(&h);
        select(&h, "both.txt", 0);
        let menu = open_menu(&h, "both.txt", 0);
        assert!(menu_enabled(&menu, "Compare to Right"));
        h.w.invoke_ctx_action("compare-other".into());
        assert_eq!(h.ctrl.borrow().diff_windows.len(), 1);
    }

    #[test]
    fn compare_to_picks_an_item_from_the_other_list() {
        let h = harness();
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("compare-pick".into());
        assert!(
            !h.w.get_pick_banner().is_empty(),
            "banner explains what to do"
        );
        // Clicking the same list does nothing yet.
        h.w.invoke_row_clicked(row(&h, "both.txt"), 0, false, false);
        assert_eq!(h.ctrl.borrow().diff_windows.len(), 0);
        assert!(!h.w.get_pick_banner().is_empty());
        // Picking an item in the other list compares the two files.
        h.w.invoke_row_clicked(row(&h, "r_only.txt"), 1, false, false);
        assert!(h.w.get_pick_banner().is_empty());
        assert_eq!(h.ctrl.borrow().diff_windows.len(), 1);
    }

    #[test]
    fn compare_to_can_be_cancelled() {
        let h = harness();
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("compare-pick".into());
        h.w.invoke_pick_cancel();
        assert!(h.w.get_pick_banner().is_empty());
        h.w.invoke_row_clicked(row(&h, "r_only.txt"), 1, false, false);
        assert_eq!(
            h.ctrl.borrow().diff_windows.len(),
            0,
            "no diff after cancelling"
        );
    }

    #[test]
    fn selection_keeps_one_active_list() {
        let h = harness();
        select(&h, "both.txt", 0);
        select(&h, "both.txt", 1);
        let r =
            h.w.get_rows()
                .row_data(row(&h, "both.txt") as usize)
                .unwrap();
        assert_eq!(
            (r.sel_left, r.sel_right),
            (1, 2),
            "left dimmed, right active"
        );
        // Actions follow the active (right) list: a copy goes to the left.
        let menu = open_menu(&h, "both.txt", 1);
        assert!(menu_has(&menu, "Copy to Left"), "{menu:?}");
    }

    #[test]
    fn nested_items_can_be_acted_on_after_expanding() {
        let h = harness();
        expand(&h, "dir");
        select(&h, "x.txt", 0);
        h.w.invoke_ctx_action("copy".into());
        settle(&h);
        assert_eq!(fs::read_to_string(h.r.join("dir/x.txt")).unwrap(), "x");
    }

    /// Right-click with the real pointer events, through the window's own mouse
    /// handlers, and pick a menu item from the popup.
    #[test]
    fn real_right_click_opens_the_popup_and_a_menu_item_runs() {
        use i_slint_backend_testing::{ElementHandle, ElementQuery};
        use slint::platform::{PointerEventButton, WindowEvent};
        let h = harness();
        h.w.show().unwrap();
        h.w.window()
            .set_size(slint::LogicalSize::new(1180.0, 720.0));
        // The mouse areas of the Side-by-Side rows: two per row, left then right.
        let mut areas: Vec<ElementHandle> = ElementQuery::from_root(&h.w)
            .match_descendants()
            .match_type_name("TouchArea")
            .find_all();
        areas.retain(|e| {
            let sz = e.size();
            sz.height > 20.0 && sz.height < 30.0 && sz.width > 300.0
        });
        assert!(!areas.is_empty(), "found no row mouse areas");
        let a_row = row(&h, "a.txt") as usize;
        let left_area = &areas[a_row * 2];
        let pos = left_area.absolute_position();
        let size = left_area.size();
        let at = slint::LogicalPosition::new(pos.x + size.width / 2.0, pos.y + size.height / 2.0);
        let win = h.w.window();
        win.dispatch_event(WindowEvent::PointerMoved { position: at });
        win.dispatch_event(WindowEvent::PointerPressed {
            position: at,
            button: PointerEventButton::Right,
        });
        win.dispatch_event(WindowEvent::PointerReleased {
            position: at,
            button: PointerEventButton::Right,
        });
        assert!(
            h.w.get_ctx_items().row_count() > 0,
            "right-click built no menu"
        );
        // The item is selected and the popup is on screen with its entries.
        let r = h.w.get_rows().row_data(a_row).unwrap();
        assert_eq!(r.sel_left, 2, "the clicked item becomes the selection");
        let entry: Vec<_> =
            ElementHandle::find_by_accessible_label(&h.w, "Copy to Right").collect();
        assert!(!entry.is_empty(), "the popup menu is not showing");
        // Choosing an entry runs the action.
        entry[0].invoke_accessible_default_action();
        settle(&h);
        assert_eq!(
            fs::read_to_string(h.r.join("a.txt")).unwrap(),
            "left only file"
        );
    }

    /// The mouse area for one list of one row (the areas come in left/right pairs).
    fn row_area(h: &Harness, name: &str, side: usize) -> slint::LogicalPosition {
        use i_slint_backend_testing::{ElementHandle, ElementQuery};
        let mut areas: Vec<ElementHandle> = ElementQuery::from_root(&h.w)
            .match_descendants()
            .match_type_name("TouchArea")
            .find_all();
        areas.retain(|e| {
            let sz = e.size();
            sz.height > 20.0 && sz.height < 30.0 && sz.width > 300.0
        });
        let e = &areas[row(h, name) as usize * 2 + side];
        let (p, sz) = (e.absolute_position(), e.size());
        slint::LogicalPosition::new(p.x + sz.width / 2.0, p.y + sz.height / 2.0)
    }

    fn click(h: &Harness, at: slint::LogicalPosition, button: slint::platform::PointerEventButton) {
        use slint::platform::WindowEvent;
        let win = h.w.window();
        win.dispatch_event(WindowEvent::PointerMoved { position: at });
        win.dispatch_event(WindowEvent::PointerPressed {
            position: at,
            button,
        });
        win.dispatch_event(WindowEvent::PointerReleased {
            position: at,
            button,
        });
    }

    #[test]
    fn real_left_clicks_select_in_each_list_independently() {
        use slint::platform::PointerEventButton::Left;
        let h = harness();
        h.w.show().unwrap();
        h.w.window()
            .set_size(slint::LogicalSize::new(1180.0, 720.0));
        click(&h, row_area(&h, "both.txt", 0), Left);
        click(&h, row_area(&h, "r_only.txt", 1), Left);
        let both =
            h.w.get_rows()
                .row_data(row(&h, "both.txt") as usize)
                .unwrap();
        let r_only =
            h.w.get_rows()
                .row_data(row(&h, "r_only.txt") as usize)
                .unwrap();
        assert_eq!(both.sel_left, 1, "left selection stays, dimmed");
        assert_eq!(r_only.sel_right, 2, "right list is now active");
        // A click back in the left list makes it active again.
        click(&h, row_area(&h, "a.txt", 0), Left);
        let a = h.w.get_rows().row_data(row(&h, "a.txt") as usize).unwrap();
        assert_eq!(a.sel_left, 2);
        let r_only =
            h.w.get_rows()
                .row_data(row(&h, "r_only.txt") as usize)
                .unwrap();
        assert_eq!(r_only.sel_right, 1);
    }

    /// What the two path boxes actually display (their text inputs), as opposed
    /// to the window properties behind them.
    fn displayed_paths(h: &Harness) -> Vec<String> {
        use i_slint_backend_testing::{AccessibleRole, ElementQuery};
        ElementQuery::from_root(&h.w)
            .match_descendants()
            .match_accessible_role(AccessibleRole::TextInput)
            .find_all()
            .iter()
            .filter_map(|e| e.accessible_value().map(|v| v.to_string()))
            .filter(|v| v.contains(std::path::MAIN_SEPARATOR))
            .fold(Vec::new(), |mut acc: Vec<String>, v| {
                // The same box can be reported more than once.
                if !acc.contains(&v) {
                    acc.push(v);
                }
                acc
            })
    }

    #[test]
    fn set_as_base_updates_the_displayed_path_boxes() {
        let h = harness();
        h.w.show().unwrap();
        select(&h, "dir", 0);
        h.w.invoke_ctx_action("base".into());
        settle(&h);
        let shown = displayed_paths(&h);
        let left = h.l.join("dir").to_string_lossy().into_owned();
        let right = h.r.to_string_lossy().into_owned();
        assert_eq!(shown, vec![left, right], "the boxes must show the new base");
    }

    #[test]
    fn set_both_as_base_updates_both_displayed_path_boxes() {
        let h = harness();
        h.w.show().unwrap();
        select(&h, "dir", 1);
        h.w.invoke_ctx_action("base-both".into());
        settle(&h);
        let shown = displayed_paths(&h);
        let left = h.l.join("dir").to_string_lossy().into_owned();
        let right = h.r.join("dir").to_string_lossy().into_owned();
        assert_eq!(shown, vec![left, right]);
    }

    #[test]
    fn set_as_base_on_a_nested_folder_with_real_clicks() {
        use i_slint_backend_testing::ElementHandle;
        use slint::platform::PointerEventButton::Right;
        let h = harness();
        put(&h.l, "dir/deep/z.txt", "z");
        put(&h.r, "dir/deep/z2.txt", "z2");
        recompare(&h);
        h.w.show().unwrap();
        h.w.window()
            .set_size(slint::LogicalSize::new(1180.0, 720.0));
        expand(&h, "dir");
        expand(&h, "deep");
        click(&h, row_area(&h, "deep", 0), Right);
        let entry: Vec<_> = ElementHandle::find_by_accessible_label(&h.w, "Set as Base").collect();
        assert!(!entry.is_empty(), "popup not showing");
        entry[0].invoke_accessible_default_action();
        settle(&h);
        let deep = h.l.join("dir").join("deep").to_string_lossy().into_owned();
        assert_eq!(h.w.get_left_path().as_str(), deep);
        assert_eq!(
            displayed_paths(&h),
            vec![deep, h.r.to_string_lossy().into_owned()]
        );
        let result = h.ctrl.borrow().result.clone().unwrap();
        assert_eq!(result.left_root, h.l.join("dir").join("deep"));
        // The list now shows the contents of the new base.
        assert!(h.w.get_rows().iter().any(|r| r.name == "z.txt"));
    }

    fn row_is_open(h: &Harness, name: &str) -> bool {
        h.w.get_rows()
            .row_data(row(h, name) as usize)
            .unwrap()
            .expanded
    }

    #[test]
    fn open_folders_stay_open_after_copy_move_delete_and_rename() {
        let h = harness();
        put(&h.l, "dir/deep/z.txt", "z");
        put(&h.l, "dir/more.txt", "m");
        recompare(&h);
        expand(&h, "dir");
        expand(&h, "deep");
        assert!(row_is_open(&h, "dir") && row_is_open(&h, "deep"));

        // Copy.
        select(&h, "more.txt", 0);
        h.w.invoke_ctx_action("copy".into());
        settle(&h);
        assert!(row_is_open(&h, "dir"), "copy collapsed the hierarchy");
        assert!(row_is_open(&h, "deep"), "copy collapsed a nested folder");

        // Move.
        select(&h, "z.txt", 0);
        h.w.invoke_ctx_action("move".into());
        settle(&h);
        assert!(row_is_open(&h, "dir") && row_is_open(&h, "deep"), "move");

        // Delete.
        select(&h, "x.txt", 0);
        h.w.invoke_ctx_action("delete".into());
        h.w.invoke_confirm_yes();
        settle(&h);
        assert!(row_is_open(&h, "dir") && row_is_open(&h, "deep"), "delete");

        // Rename a file inside the open folders.
        select(&h, "more.txt", 0);
        h.w.invoke_ctx_action("rename".into());
        h.w.set_rename_text("renamed.txt".into());
        h.w.invoke_rename_ok();
        settle(&h);
        assert!(row_is_open(&h, "dir") && row_is_open(&h, "deep"), "rename");
    }

    #[test]
    fn renaming_an_open_folder_keeps_it_open() {
        let h = harness();
        expand(&h, "dir");
        select(&h, "dir", 0);
        h.w.invoke_ctx_action("rename".into());
        h.w.set_rename_text("folder".into());
        h.w.invoke_rename_ok();
        settle(&h);
        assert!(row_is_open(&h, "folder"), "the renamed folder closed");
    }

    #[test]
    fn set_as_base_keeps_open_folders_below_the_new_base() {
        let h = harness();
        put(&h.l, "dir/deep/z.txt", "z");
        put(&h.l, "dir/deep/inner/q.txt", "q");
        recompare(&h);
        expand(&h, "dir");
        expand(&h, "deep");
        expand(&h, "inner");
        select(&h, "deep", 0);
        h.w.invoke_ctx_action("base".into());
        settle(&h);
        // "deep" is now the root; "inner" inside it is still open.
        assert!(
            row_is_open(&h, "inner"),
            "folders below the base should stay open"
        );
        assert!(h.w.get_rows().iter().any(|r| r.name == "q.txt"));
    }

    #[test]
    fn showing_other_folders_starts_closed_again() {
        let h = harness();
        expand(&h, "dir");
        assert!(row_is_open(&h, "dir"));
        // Browsing somewhere else: a fresh hierarchy.
        let other = h._dir.path().join("other");
        put(&other, "dir/f.txt", "f");
        h.w.set_left_path(other.to_string_lossy().into_owned().into());
        recompare(&h);
        assert!(!row_is_open(&h, "dir"));
    }

    #[test]
    fn filter_change_and_swap_keep_open_folders() {
        let h = harness();
        expand(&h, "dir");
        // Same folders, different order.
        let (l, r) = (h.w.get_left_path(), h.w.get_right_path());
        h.w.set_left_path(r);
        h.w.set_right_path(l);
        recompare(&h);
        assert!(
            row_is_open(&h, "dir"),
            "a swap should not collapse the tree"
        );
    }

    #[test]
    fn long_path_scrolls_to_follow_the_caret() {
        use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
        let h = harness();
        let long = format!("/very/long/path/{}/end", "folder-name/".repeat(30));
        h.w.set_left_path(long.clone().into());
        h.w.show().unwrap();
        h.w.window()
            .set_size(slint::LogicalSize::new(1180.0, 720.0));
        let input = || -> ElementHandle {
            ElementQuery::from_root(&h.w)
                .match_descendants()
                .match_accessible_role(AccessibleRole::TextInput)
                .find_all()
                .into_iter()
                .find(|e| e.accessible_value().is_some_and(|v| v == long.as_str()))
                .expect("left path box not found")
        };
        let at_start = input().absolute_position().x;
        let end = long.chars().count() as i32;
        // Caret to the end: the text slides left so the end is visible.
        input().set_accessible_selection_offsets(end, end);
        let at_end = input().absolute_position().x;
        assert!(
            at_end < at_start - 100.0,
            "text did not scroll: start {at_start}, end {at_end}"
        );
        // Caret back to the start: it scrolls back.
        input().set_accessible_selection_offsets(0, 0);
        let back = input().absolute_position().x;
        assert!(
            (back - at_start).abs() < 1.0,
            "text did not scroll back: {back} vs {at_start}"
        );
    }

    fn set_mtime(p: &Path, secs: u64) {
        let t = std::time::UNIX_EPOCH + Duration::from_secs(secs);
        fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }

    fn status_of(h: &Harness, name: &str) -> String {
        h.w.get_rows()
            .row_data(row(h, name) as usize)
            .unwrap()
            .status
            .to_string()
    }

    /// Two files the quick size/date pass gets wrong, plus ones it gets right.
    fn content_fixture(h: &Harness) {
        // Same size and time, different contents: quick says "same".
        put(&h.l, "sneaky.txt", "abcd");
        put(&h.r, "sneaky.txt", "abce");
        // Same contents, different time: quick says "different".
        put(&h.l, "moved.txt", "same text");
        put(&h.r, "moved.txt", "same text");
        for (root, name, secs) in [
            (&h.l, "sneaky.txt", 1000),
            (&h.r, "sneaky.txt", 1000),
            (&h.l, "moved.txt", 1000),
            (&h.r, "moved.txt", 90_000),
        ] {
            set_mtime(&root.join(name), secs);
        }
    }

    #[test]
    fn content_modes_show_the_quick_result_first_then_check_in_the_background() {
        let h = harness();
        content_fixture(&h);
        h.ctrl.borrow_mut().deep_mode = Some(CompareMode::Hash);
        recompare(&h); // the quick size/date pass, as start_compare_run does
                       // Straight away: settled files are final, same-size files are pending.
        assert_eq!(status_of(&h, "a.txt"), "Left only");
        assert_eq!(status_of(&h, "sneaky.txt"), "Checking…");
        assert_eq!(status_of(&h, "moved.txt"), "Checking…");
        assert!(h.w.get_deep_running());
        assert!(h.w.get_deep_text().contains("Checking the contents of"));
        // The background check corrects both.
        settle(&h);
        assert!(!h.w.get_deep_running());
        assert_eq!(status_of(&h, "sneaky.txt"), "Different");
        assert_eq!(status_of(&h, "moved.txt"), "Same");
        assert_eq!(status_of(&h, "a.txt"), "Left only");
    }

    #[test]
    fn byte_by_byte_gives_the_same_answers() {
        let h = harness();
        content_fixture(&h);
        h.ctrl.borrow_mut().deep_mode = Some(CompareMode::Bytes);
        recompare(&h);
        settle(&h);
        assert_eq!(status_of(&h, "sneaky.txt"), "Different");
        assert_eq!(status_of(&h, "moved.txt"), "Same");
    }

    #[test]
    fn size_and_date_mode_needs_no_background_check() {
        let h = harness();
        content_fixture(&h);
        recompare(&h);
        assert!(!h.w.get_deep_running());
        assert_eq!(status_of(&h, "sneaky.txt"), "Same");
        assert_eq!(status_of(&h, "moved.txt"), "Different");
    }

    #[test]
    fn the_status_bar_names_the_file_being_compared() {
        let h = harness();
        h.w.set_deep_running(true);
        {
            let mut c = h.ctrl.borrow_mut();
            c.deep_total = 5;
        }
        let gen = h.ctrl.borrow().deep_gen;
        h.ctrl
            .borrow()
            .tx
            .send(Msg::DeepProgress {
                gen,
                started: 2,
                current: "readme.txt".into(),
            })
            .unwrap();
        drain_messages(&h.ctrl, &h.w, &h.rx);
        assert_eq!(h.w.get_deep_text(), "Comparing 2 of 5: readme.txt");
        // A message from a replaced check is ignored.
        h.ctrl
            .borrow()
            .tx
            .send(Msg::DeepProgress {
                gen: gen + 7,
                started: 4,
                current: "stale.txt".into(),
            })
            .unwrap();
        drain_messages(&h.ctrl, &h.w, &h.rx);
        assert_eq!(h.w.get_deep_text(), "Comparing 2 of 5: readme.txt");
    }

    #[test]
    fn the_content_check_can_be_stopped() {
        let h = harness();
        content_fixture(&h);
        h.ctrl.borrow_mut().deep_mode = Some(CompareMode::Hash);
        recompare(&h);
        assert!(h.w.get_deep_running());
        h.w.invoke_cancel_compare();
        settle(&h);
        assert!(!h.w.get_deep_running());
        assert!(h.ctrl.borrow().deep_pending.is_empty());
        let rows = h.w.get_rows();
        assert!(
            (0..rows.row_count()).all(|i| rows.row_data(i).unwrap().status != "Checking…"),
            "nothing should be left marked as checking"
        );
    }

    #[test]
    fn a_new_comparison_ignores_a_running_content_check() {
        let h = harness();
        content_fixture(&h);
        h.ctrl.borrow_mut().deep_mode = Some(CompareMode::Hash);
        recompare(&h);
        let gen_before = h.ctrl.borrow().deep_gen;
        // A fresh comparison (size and date) replaces it.
        h.w.set_mode_index(0);
        start_compare_run(&h.ctrl, &h.w, false);
        assert!(!h.w.get_deep_running());
        assert!(h.ctrl.borrow().deep_gen > gen_before);
        settle(&h);
        assert_eq!(status_of(&h, "sneaky.txt"), "Same", "quick result stands");
    }

    #[test]
    fn sync_waits_for_the_content_check() {
        use i_slint_backend_testing::ElementHandle;
        let h = harness();
        h.w.show().unwrap();
        content_fixture(&h);
        let sync_enabled = || {
            ElementHandle::find_by_accessible_label(&h.w, "Synchronize…")
                .next()
                .and_then(|e| e.accessible_enabled())
        };
        recompare(&h);
        assert_eq!(sync_enabled(), Some(true));
        h.ctrl.borrow_mut().deep_mode = Some(CompareMode::Hash);
        recompare(&h);
        assert!(h.w.get_deep_running());
        assert_eq!(sync_enabled(), Some(false), "results are provisional");
        settle(&h);
        assert_eq!(sync_enabled(), Some(true));
    }

    #[test]
    fn hash_and_byte_compares_warn_first_and_can_be_silenced() {
        let h = harness();
        // Size and date: no notice.
        h.w.set_mode_index(0);
        h.w.invoke_compare();
        assert!(!h.w.get_show_confirm());
        settle(&h);
        // Hash: a notice, and Cancel does not compare.
        h.w.set_mode_index(1);
        h.w.invoke_compare();
        assert!(h.w.get_show_confirm());
        assert!(h.w.get_confirm_skip_option());
        assert!(h.w.get_confirm_title().contains("longer"));
        h.w.invoke_confirm_no();
        assert!(!h.w.get_busy());
        // Confirming compares, and "don't show again" is remembered.
        h.w.invoke_compare();
        h.w.set_confirm_skip(true);
        h.w.invoke_confirm_yes();
        assert!(h.w.get_busy() || h.w.get_deep_running() || h.ctrl.borrow().result.is_some());
        settle(&h);
        assert!(h.ctrl.borrow().settings.skip_slow_warning);
        // From now on no notice.
        h.w.set_mode_index(2);
        h.w.invoke_compare();
        assert!(!h.w.get_show_confirm());
        settle(&h);
    }

    thread_local! {
        /// The incremental refresh that came with the last finished operation.
        static LAST_REFRESH: RefCell<Option<OpRefresh>> = const { RefCell::new(None) };
    }

    thread_local! {
        /// The id of the operation the last `collect_until_done` saw finish.
        static LAST_ID: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    /// Hand the finished operation to the controller as the event loop would.
    fn finish(h: &Harness, text: String) {
        let refresh = LAST_REFRESH.with(|r| r.borrow_mut().take());
        on_op_done(&h.ctrl, &h.w, LAST_ID.with(|i| i.get()), text, refresh);
    }

    /// The status-bar rows of the running operations.
    fn op_rows(h: &Harness) -> Vec<OpRow> {
        h.w.get_ops().iter().collect()
    }

    fn op_text(h: &Harness) -> String {
        op_rows(h)
            .first()
            .expect("no operation row")
            .text
            .to_string()
    }

    fn op_fraction(h: &Harness) -> f32 {
        op_rows(h).first().expect("no operation row").fraction
    }

    /// Press the red X of the oldest running operation.
    fn stop_first(h: &Harness) {
        let id = op_rows(h).first().map(|r| r.id).unwrap_or(-1);
        h.w.invoke_op_stop(id);
    }

    fn op_cancelled(h: &Harness) -> bool {
        h.ctrl.borrow().ops[0].cancel.is_cancelled()
    }

    /// Show a made-up operation row (for layout tests).
    fn show_op(h: &Harness, text: &str, fraction: f32) {
        let model = h.ctrl.borrow().ops_model.clone();
        let row = OpRow {
            id: 1,
            text: text.into(),
            fraction,
        };
        if model.row_count() == 0 {
            model.push(row);
        } else {
            model.set_row_data(0, row);
        }
    }

    fn hide_ops(h: &Harness) {
        let model = h.ctrl.borrow().ops_model.clone();
        while model.row_count() > 0 {
            model.remove(0);
        }
    }

    /// Collect what the worker thread reports until the operation ends.
    fn collect_until_done(h: &Harness) -> (Vec<(String, f32)>, String) {
        LAST_REFRESH.with(|r| *r.borrow_mut() = None);
        let mut progress = Vec::new();
        loop {
            match h
                .rx
                .recv_timeout(Duration::from_secs(5))
                .expect("operation never finished")
            {
                Msg::OpProgress { text, fraction, .. } => progress.push((text, fraction)),
                Msg::OpDone { id, text, refresh } => {
                    LAST_REFRESH.with(|r| *r.borrow_mut() = refresh);
                    LAST_ID.with(|i| i.set(id));
                    return (progress, text);
                }
                _ => {}
            }
        }
    }

    #[test]
    fn copying_shows_progress_and_the_file_name_in_the_status_bar() {
        let h = harness();
        put(&h.l, "big/one.txt", &"1".repeat(40_000));
        put(&h.l, "big/two.txt", &"2".repeat(40_000));
        recompare(&h);
        select(&h, "big", 0);
        h.w.invoke_ctx_action("copy".into());
        // Right away: the bar is up.
        assert!(h.w.get_op_running());
        assert!(op_text(&h).starts_with("Copying"));
        let (progress, done) = collect_until_done(&h);
        assert!(!progress.is_empty(), "no progress was reported");
        assert!(
            progress.iter().all(|(t, _)| t.starts_with("Copying ")),
            "{progress:?}"
        );
        let names: String = progress.iter().map(|(t, _)| t.as_str()).collect();
        assert!(
            names.contains("one.txt") || names.contains("two.txt"),
            "{names}"
        );
        assert!(
            !names.contains("big/") && !names.contains("big\\"),
            "only the file name belongs in the status: {names}"
        );
        // The bar fills, and the last report is complete.
        assert!(progress.iter().all(|(_, f)| (0.0..=1.0).contains(f)));
        assert_eq!(progress.last().unwrap().1, 1.0);
        // Finish like the pump would, and the bar goes away.
        finish(&h, done);
        assert!(!h.w.get_op_running());
        settle(&h);
        assert_eq!(
            fs::read_to_string(h.r.join("big/one.txt")).unwrap().len(),
            40_000
        );
    }

    #[test]
    fn moving_says_moving() {
        let h = harness();
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("move".into());
        assert!(op_text(&h).starts_with("Moving"));
        let (progress, done) = collect_until_done(&h);
        assert!(
            progress.iter().all(|(t, _)| t.starts_with("Moving ")),
            "{progress:?}"
        );
        assert!(progress.iter().any(|(t, _)| t.contains("a.txt")));
        finish(&h, done);
        settle(&h);
        assert!(!h.l.join("a.txt").exists() && h.r.join("a.txt").exists());
    }

    #[test]
    fn the_pump_puts_progress_into_the_status_bar() {
        let h = harness();
        let (id, _cancel, tx) = begin_op(&h.ctrl, OpKind::Copy, "right".into(), &[], [true, true]);
        tx.send(Msg::OpProgress {
            id,
            text: "Copying 2 of 9: x/y.txt".into(),
            fraction: 0.4,
        })
        .unwrap();
        drain_messages(&h.ctrl, &h.w, &h.rx);
        assert_eq!(op_text(&h), "Copying 2 of 9: x/y.txt");
        assert_eq!(op_fraction(&h), 0.4);
        // Late progress after the operation ended is ignored.
        on_op_done(&h.ctrl, &h.w, id, "Copied.".into(), None);
        tx.send(Msg::OpProgress {
            id,
            text: "stale".into(),
            fraction: 0.9,
        })
        .unwrap();
        drain_messages(&h.ctrl, &h.w, &h.rx);
        assert!(op_rows(&h).is_empty());
        settle(&h);
    }

    #[test]
    fn the_red_x_asks_before_stopping_a_copy() {
        let h = harness();
        put(&h.l, "big/one.txt", &"1".repeat(40_000));
        recompare(&h);
        select(&h, "big", 0);
        h.w.invoke_ctx_action("copy".into());
        assert!(h.w.get_op_running());
        // The warning explains the partial result; "Keep going" changes nothing.
        stop_first(&h);
        assert!(h.w.get_show_confirm());
        assert_eq!(h.w.get_confirm_title(), "Stop copying?");
        assert!(h.w.get_confirm_message().contains("incomplete"));
        assert_eq!(h.w.get_confirm_cancel(), "Keep going");
        assert_eq!(h.w.get_confirm_ok(), "Stop");
        h.w.invoke_confirm_no();
        assert!(!op_cancelled(&h));
        // Confirming stops it.
        stop_first(&h);
        h.w.invoke_confirm_yes();
        assert!(op_cancelled(&h));
        let (_, done) = collect_until_done(&h);
        assert!(
            done.contains("stopped") || done.starts_with("Copied"),
            "unexpected outcome: {done}"
        );
        finish(&h, done);
        assert!(!h.w.get_op_running());
        assert!(h.ctrl.borrow().ops.is_empty());
        settle(&h);
    }

    #[test]
    fn stopping_a_move_warns_that_originals_are_kept() {
        let h = harness();
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("move".into());
        stop_first(&h);
        assert_eq!(h.w.get_confirm_title(), "Stop moving?");
        assert!(h
            .w
            .get_confirm_message()
            .contains("originals are not removed"));
        h.w.invoke_confirm_no();
        let (_, done) = collect_until_done(&h);
        finish(&h, done);
        settle(&h);
    }

    #[test]
    fn the_stop_question_goes_away_if_the_operation_finishes_first() {
        let h = harness();
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("copy".into());
        stop_first(&h);
        assert!(h.w.get_show_confirm());
        let (_, done) = collect_until_done(&h);
        finish(&h, done);
        assert!(!h.w.get_show_confirm(), "nothing is left to stop");
        assert!(h.ctrl.borrow().pending.is_none());
        settle(&h);
    }

    #[test]
    fn the_red_x_does_nothing_when_nothing_is_running() {
        let h = harness();
        h.w.invoke_op_stop(42);
        assert!(!h.w.get_show_confirm());
    }

    #[test]
    fn the_stop_button_is_in_the_status_bar_only_while_copying() {
        use i_slint_backend_testing::ElementHandle;
        let h = harness();
        h.w.show().unwrap();
        let stop_buttons =
            |h: &Harness| ElementHandle::find_by_accessible_label(&h.w, "Stop").count();
        assert_eq!(stop_buttons(&h), 0);
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("copy".into());
        assert_eq!(stop_buttons(&h), 1, "the red X appears while copying");
        let (_, done) = collect_until_done(&h);
        finish(&h, done);
        assert_eq!(stop_buttons(&h), 0, "and goes away afterwards");
        settle(&h);
    }

    #[test]
    fn copying_onto_a_same_named_folder_copies_only_what_differs_and_says_so() {
        let h = harness();
        // dir/x.txt exists only on the left (from the fixture). Add one file
        // that is identical on both sides and one that differs.
        put(&h.l, "dir/same.txt", "same text");
        put(&h.r, "dir/same.txt", "same text");
        set_mtime(&h.l.join("dir/same.txt"), 50_000);
        set_mtime(&h.r.join("dir/same.txt"), 50_000);
        put(&h.l, "dir/changed.txt", "the new longer version");
        put(&h.r, "dir/changed.txt", "old");
        recompare(&h);
        select(&h, "dir", 0);
        h.w.invoke_ctx_action("copy".into());
        // Only the file that differs would be replaced; the identical one is not.
        assert!(h.w.get_show_confirm());
        assert!(
            h.w.get_confirm_message()
                .starts_with("1 file(s) in the right folder"),
            "{}",
            h.w.get_confirm_message()
        );
        h.w.invoke_confirm_yes();
        let (_, done) = collect_until_done(&h);
        assert!(done.starts_with("Copied 2 files"), "{done}");
        assert!(
            done.contains("1 file was already up to date, not copied."),
            "{done}"
        );
        finish(&h, done.clone());
        assert_eq!(h.w.get_status(), done, "the status bar shows the result");
        settle(&h);
        assert_eq!(h.w.get_status(), done, "and it stays after the refresh");
        assert_eq!(fs::read_to_string(h.r.join("dir/x.txt")).unwrap(), "x");
        assert_eq!(
            fs::read_to_string(h.r.join("dir/changed.txt")).unwrap(),
            "the new longer version"
        );
    }

    #[test]
    fn copy_reports_files_and_folders_created() {
        let h = harness();
        select(&h, "sub", 0);
        h.w.invoke_ctx_action("copy".into());
        let (_, done) = collect_until_done(&h);
        assert!(done.starts_with("Copied 1 file and 1 folder"), "{done}");
        assert!(done.ends_with("to the right side."), "{done}");
        finish(&h, done);
        settle(&h);
    }

    #[test]
    fn delete_shows_progress_and_reports_counts() {
        let h = harness();
        select(&h, "a.txt", 0);
        h.w.invoke_row_clicked(row(&h, "sub"), 0, false, true);
        h.w.invoke_ctx_action("delete".into());
        assert!(h.w.get_show_confirm());
        h.w.invoke_confirm_yes();
        assert!(h.w.get_op_running(), "delete uses the same progress bar");
        assert!(op_text(&h).starts_with("Deleting"));
        let (progress, done) = collect_until_done(&h);
        assert!(!progress.is_empty(), "no progress was reported");
        assert!(
            progress.iter().all(|(t, _)| t.starts_with("Deleting ")),
            "{progress:?}"
        );
        assert_eq!(progress.last().unwrap().1, 1.0);
        // a.txt and sub/s.txt, plus the folder sub.
        assert_eq!(done, "Deleted 2 files and 1 folder.");
        finish(&h, done.clone());
        assert_eq!(h.w.get_status(), done);
        assert!(!h.w.get_op_running());
        settle(&h);
        assert!(!h.l.join("a.txt").exists() && !h.l.join("sub").exists());
    }

    #[test]
    fn delete_can_be_stopped_with_the_red_x() {
        let h = harness();
        for n in 0..40 {
            put(&h.l, &format!("bulk/f{n:02}.txt"), "x");
        }
        recompare(&h);
        select(&h, "bulk", 0);
        h.w.invoke_ctx_action("delete".into());
        h.w.invoke_confirm_yes();
        assert!(h.w.get_op_running());
        stop_first(&h);
        assert_eq!(h.w.get_confirm_title(), "Stop deleting?");
        assert!(h.w.get_confirm_message().contains("cannot be restored"));
        assert_eq!(h.w.get_confirm_cancel(), "Keep going");
        h.w.invoke_confirm_yes();
        assert!(op_cancelled(&h));
        let (_, done) = collect_until_done(&h);
        // Stopped in time, or it had already finished: either way it ends cleanly.
        assert!(
            done.starts_with("Deleting stopped") || done.starts_with("Deleted"),
            "{done}"
        );
        finish(&h, done);
        settle(&h);
        assert!(!h.w.get_op_running());
    }

    #[test]
    fn quitting_is_refused_while_a_copy_is_running() {
        let h = harness();
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("copy".into());
        h.w.invoke_quit();
        assert!(h.w.get_show_confirm());
        assert!(h.w.get_confirm_info(), "a notice with just OK");
        assert_eq!(h.w.get_confirm_title(), "Still working");
        assert!(h
            .w
            .get_confirm_message()
            .contains("A copy, move or delete is still running"));
        // OK just closes the notice; nothing else happens.
        h.w.invoke_confirm_yes();
        assert!(!h.w.get_show_confirm());
        assert!(h.ctrl.borrow().pending.is_none());
        let (_, done) = collect_until_done(&h);
        finish(&h, done);
        settle(&h);
        // Once it is done, quitting is not held back.
        h.w.invoke_quit();
        assert!(!h.w.get_show_confirm(), "no notice when nothing is running");
    }

    #[test]
    fn the_window_will_not_close_while_work_is_running() {
        use slint::platform::WindowEvent;
        let h = harness();
        h.w.show().unwrap();
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("delete".into());
        h.w.invoke_confirm_yes();
        assert!(h.w.get_op_running());
        h.w.window().dispatch_event(WindowEvent::CloseRequested);
        assert!(
            h.w.window().is_visible(),
            "the close button must be refused"
        );
        assert!(h.w.get_show_confirm() && h.w.get_confirm_info());
        h.w.invoke_confirm_yes();
        let (_, done) = collect_until_done(&h);
        finish(&h, done);
        settle(&h);
        h.w.window().dispatch_event(WindowEvent::CloseRequested);
        assert!(
            !h.w.window().is_visible(),
            "closing works once the work is done"
        );
    }

    #[test]
    fn a_running_synchronization_also_blocks_quitting() {
        let h = harness();
        h.w.set_sync_running(true);
        h.w.invoke_quit();
        assert!(h.w.get_show_confirm());
        assert!(h
            .w
            .get_confirm_message()
            .contains("A synchronization is still running"));
    }

    #[test]
    fn a_content_check_does_not_block_quitting() {
        let h = harness();
        h.w.set_deep_running(true);
        h.w.invoke_quit();
        assert!(
            !h.w.get_show_confirm(),
            "reading files is safe to interrupt"
        );
    }

    fn element_geometry(h: &Harness, id: &str) -> (f32, f32, f32, f32) {
        let e = i_slint_backend_testing::ElementHandle::find_by_element_id(&h.w, id)
            .next()
            .unwrap_or_else(|| panic!("no element {id}"));
        let (p, sz) = (e.absolute_position(), e.size());
        (p.x, p.y, sz.width, sz.height)
    }

    #[test]
    fn the_progress_bar_fills_from_the_left_edge() {
        let h = harness();
        h.w.show().unwrap();
        h.w.window()
            .set_size(slint::LogicalSize::new(1180.0, 720.0));
        for fraction in [0.25_f32, 0.5, 1.0] {
            show_op(&h, "Copying", fraction);
            let (tx, ty, tw, th) = element_geometry(&h, "StatusRow::progress-track");
            let (fx, fy, fw, fh) = element_geometry(&h, "StatusRow::progress-fill");
            assert!((fx - tx).abs() < 0.5, "fill starts at {fx}, track at {tx}");
            assert!((fy - ty).abs() < 0.5 && (fh - th).abs() < 0.5);
            assert!(
                (fw - tw * fraction).abs() < 0.5,
                "fill is {fw} wide, expected {} of {tw}",
                fraction
            );
        }
        // The content check uses the same bar.
        hide_ops(&h);
        h.w.set_deep_running(true);
        h.w.set_deep_fraction(0.4);
        let (tx, _, tw, _) = element_geometry(&h, "StatusRow::progress-track");
        let (fx, _, fw, _) = element_geometry(&h, "StatusRow::progress-fill");
        assert!((fx - tx).abs() < 0.5 && (fw - tw * 0.4).abs() < 0.5);
    }

    #[test]
    fn the_status_bar_order_is_stop_button_then_bar_then_file_name() {
        use i_slint_backend_testing::ElementHandle;
        let h = harness();
        h.w.show().unwrap();
        h.w.window()
            .set_size(slint::LogicalSize::new(1180.0, 720.0));
        show_op(&h, "Copying 1 of 2: notes.txt", 0.5);
        let stop = ElementHandle::find_by_accessible_label(&h.w, "Stop")
            .next()
            .expect("stop button");
        let stop_x = stop.absolute_position().x;
        let stop_right = stop_x + stop.size().width;
        let (track_x, _, track_w, _) = element_geometry(&h, "StatusRow::progress-track");
        assert!(
            stop_right <= track_x + 0.5,
            "the bar comes after the stop button"
        );
        // Same row of the window: the bar and the button line up vertically.
        let (_, bar_y, _, _) = element_geometry(&h, "StatusRow::progress-track");
        assert!((bar_y - stop.absolute_position().y).abs() < 20.0);
        assert!(track_w > 100.0);
    }

    #[test]
    fn the_bar_uses_the_highlight_color_from_settings() {
        // The bar's fill is painted with Theme.highlight, which is the color
        // chosen in Settings.
        let h = harness();
        h.ctrl.borrow_mut().colors[1] = HighlightColors {
            button: "#12AB34".to_string(),
            ..HighlightColors::dark()
        };
        h.w.set_theme_dark(true);
        apply_highlight_colors(&h.ctrl, &h.w);
        let brush = h.w.global::<Theme>().get_highlight();
        assert_eq!(
            brush.color(),
            slint::Color::from_rgb_u8(0x12, 0xAB, 0x34),
            "Theme.highlight must follow the setting"
        );
    }

    /// Hold a modifier key while `f` runs.
    fn with_key_held(h: &Harness, key: slint::platform::Key, f: impl FnOnce()) {
        use slint::platform::WindowEvent;
        let win = h.w.window();
        win.dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        f();
        win.dispatch_event(WindowEvent::KeyReleased { text: key.into() });
    }

    fn shown(h: &Harness) {
        h.w.show().unwrap();
        h.w.window()
            .set_size(slint::LogicalSize::new(1180.0, 720.0));
    }

    fn sel_left_of(h: &Harness, name: &str) -> i32 {
        h.w.get_rows()
            .row_data(row(h, name) as usize)
            .unwrap()
            .sel_left
    }

    #[test]
    fn control_click_opens_the_item_menu_when_chosen_in_settings() {
        use slint::platform::{Key, PointerEventButton::Left};
        let h = harness();
        shown(&h);
        h.w.set_context_modifier(1); // Control
        let at = row_area(&h, "a.txt", 0);
        with_key_held(&h, Key::Control, || click(&h, at, Left));
        assert!(
            h.w.get_ctx_items().row_count() > 0,
            "Control-click built no menu"
        );
        assert_eq!(
            sel_left_of(&h, "a.txt"),
            2,
            "the item under the click is selected"
        );
        // The popup is really showing, with its entries.
        let entry =
            i_slint_backend_testing::ElementHandle::find_by_accessible_label(&h.w, "Copy to Right")
                .count();
        assert!(entry >= 1, "the menu is not on screen");
    }

    #[test]
    fn a_plain_left_click_still_only_selects() {
        use slint::platform::PointerEventButton::Left;
        let h = harness();
        shown(&h);
        h.w.set_context_modifier(1);
        click(&h, row_area(&h, "a.txt", 0), Left);
        assert_eq!(
            h.w.get_ctx_items().row_count(),
            0,
            "no menu without the key"
        );
        assert_eq!(sel_left_of(&h, "a.txt"), 2);
    }

    #[test]
    fn with_control_as_the_menu_key_command_adds_to_the_selection() {
        use slint::platform::{Key, PointerEventButton::Left};
        let h = harness();
        shown(&h);
        h.w.set_context_modifier(1); // Control opens the menu
        click(&h, row_area(&h, "a.txt", 0), Left);
        with_key_held(&h, Key::Meta, || click(&h, row_area(&h, "sub", 0), Left));
        assert_eq!(
            h.w.get_ctx_items().row_count(),
            0,
            "Command does not open the menu"
        );
        assert_eq!(sel_left_of(&h, "a.txt"), 2);
        assert_eq!(sel_left_of(&h, "sub"), 2, "Command added to the selection");
    }

    #[test]
    fn with_no_menu_key_control_click_adds_to_the_selection() {
        use slint::platform::{Key, PointerEventButton::Left};
        let h = harness();
        shown(&h);
        h.w.set_context_modifier(0);
        click(&h, row_area(&h, "a.txt", 0), Left);
        with_key_held(&h, Key::Control, || click(&h, row_area(&h, "sub", 0), Left));
        assert_eq!(h.w.get_ctx_items().row_count(), 0);
        assert_eq!(sel_left_of(&h, "a.txt"), 2);
        assert_eq!(sel_left_of(&h, "sub"), 2);
    }

    #[test]
    fn the_menu_key_can_be_alt_or_command() {
        use slint::platform::{Key, PointerEventButton::Left};
        // Alt/Option as the menu key; Control is then free for selecting.
        let h = harness();
        shown(&h);
        h.w.set_context_modifier(2);
        with_key_held(&h, Key::Alt, || click(&h, row_area(&h, "a.txt", 0), Left));
        assert!(
            h.w.get_ctx_items().row_count() > 0,
            "Alt-click should open the menu"
        );
        // Command/Windows as the menu key.
        let h = harness();
        shown(&h);
        h.w.set_context_modifier(3);
        with_key_held(&h, Key::Meta, || click(&h, row_area(&h, "a.txt", 0), Left));
        assert!(
            h.w.get_ctx_items().row_count() > 0,
            "Command-click should open the menu"
        );
        // And with the menu key off, none of them do.
        let h = harness();
        shown(&h);
        h.w.set_context_modifier(0);
        with_key_held(&h, Key::Alt, || click(&h, row_area(&h, "a.txt", 0), Left));
        assert_eq!(h.w.get_ctx_items().row_count(), 0);
    }

    #[test]
    fn right_click_still_works_whatever_the_menu_key_is() {
        use slint::platform::PointerEventButton::Right;
        for key in 0..4 {
            // A fresh window each time: an open popup swallows the next click.
            let h = harness();
            shown(&h);
            h.w.set_context_modifier(key);
            click(&h, row_area(&h, "a.txt", 0), Right);
            assert!(
                h.w.get_ctx_items().row_count() > 0,
                "right click with setting {key}"
            );
        }
    }

    #[test]
    fn releasing_the_menu_key_before_the_mouse_does_not_change_the_selection() {
        use slint::platform::{Key, PointerEventButton::Left, WindowEvent};
        let h = harness();
        shown(&h);
        h.w.set_context_modifier(1);
        select(&h, "both.txt", 0);
        h.w.invoke_row_clicked(row(&h, "sub"), 0, false, true); // both.txt and sub
        let at = row_area(&h, "sub", 0);
        let win = h.w.window();
        win.dispatch_event(WindowEvent::KeyPressed {
            text: Key::Control.into(),
        });
        win.dispatch_event(WindowEvent::PointerMoved { position: at });
        win.dispatch_event(WindowEvent::PointerPressed {
            position: at,
            button: Left,
        });
        win.dispatch_event(WindowEvent::KeyReleased {
            text: Key::Control.into(),
        });
        win.dispatch_event(WindowEvent::PointerReleased {
            position: at,
            button: Left,
        });
        assert_eq!(
            sel_left_of(&h, "both.txt"),
            2,
            "the multi-selection is kept"
        );
        assert_eq!(sel_left_of(&h, "sub"), 2);
    }

    #[test]
    fn the_compare_button_becomes_a_cancel_button_while_comparing() {
        use i_slint_backend_testing::ElementHandle;
        let h = harness();
        h.w.show().unwrap();
        let label_count =
            |label: &str| ElementHandle::find_by_accessible_label(&h.w, label).count();
        assert!(label_count("Compare") >= 1);
        assert_eq!(label_count("Cancel the comparison"), 0);
        // While the folders are being scanned…
        h.w.set_busy(true);
        assert_eq!(
            label_count("Compare"),
            0,
            "the Compare button is now Cancel"
        );
        assert!(label_count("Cancel the comparison") >= 1);
        // …and again while the contents are being checked.
        h.w.set_busy(false);
        h.w.set_deep_running(true);
        assert!(label_count("Cancel the comparison") >= 1);
        // Pressing it asks the running work to stop.
        h.ctrl.borrow_mut().deep_cancel = Some(CancelToken::new());
        let token = h.ctrl.borrow().deep_cancel.clone().unwrap();
        ElementHandle::find_by_accessible_label(&h.w, "Cancel the comparison")
            .next()
            .unwrap()
            .invoke_accessible_default_action();
        assert!(
            token.is_cancelled(),
            "the cancel button must stop the check"
        );
        h.w.set_deep_running(false);
        assert!(label_count("Compare") >= 1);
    }

    #[test]
    fn the_summary_does_not_claim_identical_while_contents_are_unchecked() {
        let h = harness();
        content_fixture(&h);
        // Two same-size files make the quick pass look identical.
        let _ = fs::remove_file(h.l.join("a.txt"));
        let _ = fs::remove_file(h.r.join("r_only.txt"));
        h.ctrl.borrow_mut().deep_mode = Some(CompareMode::Hash);
        recompare(&h);
        assert!(h.w.get_deep_running());
        let summary = h.w.get_summary();
        assert!(summary.contains("checking contents"), "{summary}");
        assert!(!summary.contains("identical."), "{summary}");
        settle(&h);
        assert!(!h.w.get_summary().contains("checking contents"));
    }

    #[test]
    fn an_empty_view_after_a_comparison_says_so() {
        let h = harness();
        assert!(h.w.get_has_result());
        h.w.set_filter_index(4); // only identical files, but make nothing match
        let _ = fs::remove_file(h.l.join("both.txt"));
        recompare(&h);
        assert!(
            h.w.get_has_result(),
            "a result exists even if the view is empty"
        );
        let fresh = {
            let h2 = harness();
            h2.ctrl.borrow_mut().result = None;
            rebuild_rows(&h2.ctrl, &h2.w);
            h2
        };
        assert!(!fresh.w.get_has_result());
    }

    // ---- incremental refresh and the hash cache ----

    fn has_entry(h: &Harness, rel: &str) -> bool {
        h.ctrl
            .borrow()
            .result
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .any(|e| e.rel == Path::new(rel))
    }

    fn entry_status(h: &Harness, rel: &str) -> Option<Status> {
        h.ctrl
            .borrow()
            .result
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .find(|e| e.rel == Path::new(rel))
            .map(|e| e.status)
    }

    /// Add a file the app has not been told about, inside a folder no
    /// operation will touch. Only a rescan would ever list it.
    fn plant_unseen_file(h: &Harness) {
        put(&h.l, "sub/unseen.txt", "unseen");
    }

    #[test]
    fn a_copy_refreshes_only_what_it_touched() {
        let h = harness();
        plant_unseen_file(&h);
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("copy".into());
        settle(&h);
        assert!(h.r.join("a.txt").exists());
        assert_eq!(entry_status(&h, "a.txt"), Some(Status::Identical));
        assert!(
            !has_entry(&h, "sub/unseen.txt"),
            "untouched folder was rescanned"
        );
        // A full compare does see it.
        recompare(&h);
        assert!(has_entry(&h, "sub/unseen.txt"));
    }

    #[test]
    fn a_move_refreshes_only_what_it_touched() {
        let h = harness();
        plant_unseen_file(&h);
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("move".into());
        settle(&h);
        assert_eq!(entry_status(&h, "a.txt"), Some(Status::RightOnly));
        assert!(!has_entry(&h, "sub/unseen.txt"));
    }

    #[test]
    fn moving_a_folder_brings_in_everything_inside_it() {
        let h = harness();
        put(&h.l, "sub/deep/z.txt", "z");
        recompare(&h);
        plant_unseen_file(&h);
        select(&h, "sub", 0);
        h.w.invoke_ctx_action("move".into());
        settle(&h);
        assert_eq!(entry_status(&h, "sub"), Some(Status::RightOnly));
        assert_eq!(entry_status(&h, "sub/deep/z.txt"), Some(Status::RightOnly));
        assert_eq!(entry_status(&h, "sub/s.txt"), Some(Status::RightOnly));
        // The folder's contents were read from disk, so the late file is there
        // too, but only because it was inside the folder that moved.
        assert!(has_entry(&h, "sub/unseen.txt"));
    }

    #[test]
    fn a_delete_refreshes_only_what_it_touched() {
        let h = harness();
        put(&h.l, "dir/x2.txt", "x2");
        put(&h.l, "other/o.txt", "o");
        recompare(&h);
        put(&h.l, "other/unseen.txt", "unseen");
        select(&h, "dir", 0);
        h.w.invoke_ctx_action("delete".into());
        h.w.invoke_confirm_yes();
        settle(&h);
        assert!(!h.l.join("dir").exists());
        // "dir" still exists on the right, so only the left side went.
        assert_eq!(entry_status(&h, "dir/y.txt"), Some(Status::RightOnly));
        assert!(!has_entry(&h, "dir/x.txt") && !has_entry(&h, "dir/x2.txt"));
        assert!(!has_entry(&h, "other/unseen.txt"));
    }

    #[test]
    fn a_rename_refreshes_only_what_it_touched() {
        let h = harness();
        plant_unseen_file(&h);
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("rename".into());
        h.w.set_rename_text("b.txt".into());
        h.w.invoke_rename_ok();
        settle(&h);
        assert!(!has_entry(&h, "a.txt"));
        assert_eq!(entry_status(&h, "b.txt"), Some(Status::LeftOnly));
        assert!(!has_entry(&h, "sub/unseen.txt"));
        assert!(h.w.get_rows().iter().any(|r| r.name == "b.txt"));
    }

    /// An entry's metadata without a folder's modification time: it never
    /// affects a folder's status, and NTFS updates it a moment after files
    /// inside change, so two scans milliseconds apart can differ.
    fn no_dir_time(m: &Option<Meta>) -> Option<Meta> {
        m.clone().map(|mut m| {
            if m.kind == EntryKind::Dir {
                m.mtime = None;
            }
            m
        })
    }

    #[test]
    fn an_incremental_refresh_matches_a_full_compare() {
        let h = harness();
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("copy".into());
        settle(&h);
        let incremental: Vec<_> = h
            .ctrl
            .borrow()
            .result
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .map(|e| {
                (
                    e.rel.clone(),
                    e.status,
                    no_dir_time(&e.left),
                    no_dir_time(&e.right),
                )
            })
            .collect();
        recompare(&h);
        settle(&h);
        let full: Vec<_> = h
            .ctrl
            .borrow()
            .result
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .map(|e| {
                (
                    e.rel.clone(),
                    e.status,
                    no_dir_time(&e.left),
                    no_dir_time(&e.right),
                )
            })
            .collect();
        assert_eq!(incremental, full);
    }

    #[test]
    fn a_stale_refresh_is_redone_on_the_newer_comparison() {
        let h = harness();
        plant_unseen_file(&h);
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("copy".into());
        let (_, done) = collect_until_done(&h);
        // The comparison was replaced while the copy ran.
        recompare(&h);
        assert!(has_entry(&h, "sub/unseen.txt"));
        put(&h.l, "sub/later.txt", "later");
        finish(&h, done);
        settle(&h);
        // The copy is reflected, and nothing else was rescanned.
        assert_eq!(entry_status(&h, "a.txt"), Some(Status::Identical));
        assert!(has_entry(&h, "sub/unseen.txt"), "the newer result was kept");
        assert!(!has_entry(&h, "sub/later.txt"), "no full rescan");
        assert!(
            h.w.get_status().starts_with("Copied"),
            "{}",
            h.w.get_status()
        );
    }

    #[test]
    fn a_refresh_for_other_folders_falls_back_to_a_full_rescan() {
        let h = harness();
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("copy".into());
        let (_, done) = collect_until_done(&h);
        // The window now shows other folders, so the refresh cannot apply.
        let other = tempfile::tempdir().unwrap();
        let (l2, r2) = (other.path().join("l"), other.path().join("r"));
        put(&l2, "n.txt", "n");
        put(&r2, "n.txt", "n");
        h.w.set_left_path(l2.to_string_lossy().into_owned().into());
        h.w.set_right_path(r2.to_string_lossy().into_owned().into());
        recompare(&h);
        finish(&h, done);
        settle(&h);
        assert!(has_entry(&h, "n.txt"));
        assert!(!has_entry(&h, "a.txt"));
    }

    #[test]
    fn the_open_folders_and_status_survive_an_incremental_refresh() {
        let h = harness();
        expand(&h, "dir");
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("copy".into());
        settle(&h);
        assert!(row_is_open(&h, "dir"));
        assert!(
            h.w.get_status().starts_with("Copied"),
            "{}",
            h.w.get_status()
        );
        assert_eq!(h.w.get_selected_row(), -1);
    }

    fn use_hash_mode(h: &Harness) {
        let mut c = h.ctrl.borrow_mut();
        c.deep_mode = Some(CompareMode::Hash);
        c.result_mode = CompareMode::Hash;
    }

    fn cache_lookups(h: &Harness) -> u64 {
        let c = h.ctrl.borrow();
        let cache = c.hash_cache.as_ref().expect("cache is on by default");
        cache.hits() + cache.misses()
    }

    #[test]
    fn hash_mode_reuses_remembered_hashes_on_the_next_compare() {
        let h = harness();
        content_fixture(&h);
        use_hash_mode(&h);
        recompare(&h);
        settle(&h);
        assert_eq!(status_of(&h, "sneaky.txt"), "Different");
        assert_eq!(status_of(&h, "moved.txt"), "Same");
        let first = cache_lookups(&h);
        assert!(first >= 4, "both sides of each pair are looked up");
        assert_eq!(h.ctrl.borrow().hash_cache.as_ref().unwrap().hits(), 0);
        use_hash_mode(&h);
        recompare(&h);
        settle(&h);
        let c = h.ctrl.borrow();
        let cache = c.hash_cache.as_ref().unwrap();
        assert_eq!(cache.hits(), first, "every file came from the cache");
        assert_eq!(cache.misses(), first);
        drop(c);
        assert!(
            h.w.get_status().contains("reused from the hash cache"),
            "{}",
            h.w.get_status()
        );
        assert_eq!(status_of(&h, "sneaky.txt"), "Different");
        assert_eq!(status_of(&h, "moved.txt"), "Same");
    }

    #[test]
    fn a_changed_file_is_hashed_again() {
        let h = harness();
        content_fixture(&h);
        use_hash_mode(&h);
        recompare(&h);
        settle(&h);
        // Same size, now genuinely the same bytes, new time.
        fs::write(h.r.join("sneaky.txt"), "abcd").unwrap();
        set_mtime(&h.r.join("sneaky.txt"), 5000);
        use_hash_mode(&h);
        recompare(&h);
        settle(&h);
        assert_eq!(status_of(&h, "sneaky.txt"), "Same");
    }

    #[test]
    fn after_a_copy_untouched_files_are_neither_hashed_nor_looked_up() {
        let h = harness();
        content_fixture(&h);
        use_hash_mode(&h);
        recompare(&h);
        settle(&h);
        let before = cache_lookups(&h);
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("copy".into());
        settle(&h);
        assert_eq!(cache_lookups(&h), before, "nothing was hashed again");
        assert_eq!(status_of(&h, "sneaky.txt"), "Different");
        assert_eq!(status_of(&h, "moved.txt"), "Same");
        assert_eq!(status_of(&h, "a.txt"), "Same");
    }

    #[test]
    fn a_changed_pair_is_rechecked_after_an_operation_but_others_are_not() {
        let h = harness();
        content_fixture(&h);
        use_hash_mode(&h);
        recompare(&h);
        settle(&h);
        // Copy over a different same-size file on the right: it must be
        // re-evaluated; sneaky.txt (untouched) must not.
        put(&h.l, "pair.txt", "1111");
        put(&h.r, "pair.txt", "2222");
        set_mtime(&h.l.join("pair.txt"), 1000);
        set_mtime(&h.r.join("pair.txt"), 1000);
        use_hash_mode(&h);
        recompare(&h);
        settle(&h);
        assert_eq!(status_of(&h, "pair.txt"), "Different");
        let before = cache_lookups(&h);
        // Rename on the left makes pair2.txt left-only and pair.txt right-only:
        // no content check is needed at all.
        select(&h, "pair.txt", 0);
        h.w.invoke_ctx_action("rename".into());
        h.w.set_rename_text("pair2.txt".into());
        h.w.invoke_rename_ok();
        settle(&h);
        assert_eq!(cache_lookups(&h), before);
        assert_eq!(status_of(&h, "sneaky.txt"), "Different");
    }

    #[test]
    fn switching_the_cache_off_stops_reading_and_writing_it() {
        let h = harness();
        content_fixture(&h);
        open_settings_dialog(&h.ctrl, &h.w);
        h.w.set_settings_use_hash_cache(false);
        settings_save(&h.ctrl, &h.w);
        assert!(h.ctrl.borrow().hash_cache.is_none());
        assert!(!h.ctrl.borrow().settings.use_hash_cache);
        use_hash_mode(&h);
        recompare(&h);
        settle(&h);
        assert_eq!(status_of(&h, "sneaky.txt"), "Different");
        assert!(
            !h.w.get_status().contains("hash cache"),
            "{}",
            h.w.get_status()
        );
        // And back on.
        open_settings_dialog(&h.ctrl, &h.w);
        h.w.set_settings_use_hash_cache(true);
        settings_save(&h.ctrl, &h.w);
        assert!(h.ctrl.borrow().hash_cache.is_some());
    }

    #[test]
    fn the_settings_dialog_shows_and_clears_the_cache() {
        let h = harness();
        content_fixture(&h);
        use_hash_mode(&h);
        recompare(&h);
        settle(&h);
        open_settings_dialog(&h.ctrl, &h.w);
        let info = h.w.get_settings_cache_info().to_string();
        assert!(info.contains("file hashes remembered"), "{info}");
        assert!(!info.starts_with("0 "), "{info}");
        h.w.invoke_clear_hash_cache();
        assert!(h.w.get_settings_cache_info().starts_with("0 "));
        assert_eq!(h.ctrl.borrow().hash_cache.as_ref().unwrap().len(), 0);
    }

    #[test]
    fn the_content_check_names_only_the_base_file() {
        assert_eq!(base_name(Path::new("docs/deep/readme.txt")), "readme.txt");
    }

    // ---- parallel operations ----

    /// Wait for `n` operations to finish and hand each to the controller.
    fn finish_all(h: &Harness, n: usize) -> Vec<String> {
        let mut texts = Vec::new();
        while texts.len() < n {
            match h
                .rx
                .recv_timeout(Duration::from_secs(5))
                .expect("operation never finished")
            {
                Msg::OpDone { id, text, refresh } => {
                    on_op_done(&h.ctrl, &h.w, id, text.clone(), refresh);
                    texts.push(text);
                }
                Msg::Refreshed { refresh, attempt } => {
                    on_refreshed(&h.ctrl, &h.w, refresh, attempt)
                }
                _ => {}
            }
        }
        texts
    }

    #[test]
    fn copy_and_delete_run_at_the_same_time_each_with_its_own_bar() {
        let h = harness();
        put(&h.l, "big/one.txt", &"1".repeat(40_000));
        recompare(&h);
        select(&h, "big", 0);
        h.w.invoke_ctx_action("copy".into());
        select(&h, "both.txt", 1);
        h.w.invoke_ctx_action("delete".into());
        h.w.invoke_confirm_yes();
        let rows = op_rows(&h);
        assert_eq!(rows.len(), 2, "both operations are running");
        assert!(rows[0].text.starts_with("Copying"));
        assert!(rows[1].text.starts_with("Deleting"));
        assert_ne!(rows[0].id, rows[1].id);
        assert_eq!(h.w.get_status_rows(), 2);
        let texts = finish_all(&h, 2);
        settle(&h);
        assert!(texts.iter().any(|t| t.starts_with("Copied")), "{texts:?}");
        assert!(texts.iter().any(|t| t.starts_with("Deleted")), "{texts:?}");
        assert!(op_rows(&h).is_empty());
        assert_eq!(h.w.get_status_rows(), 1);
        // Both changes show up in the comparison.
        assert_eq!(entry_status(&h, "big/one.txt"), Some(Status::Identical));
        assert_eq!(entry_status(&h, "both.txt"), Some(Status::LeftOnly));
        assert!(h.r.join("big/one.txt").exists() && !h.r.join("both.txt").exists());
    }

    #[test]
    fn the_status_bar_grows_by_a_row_for_each_extra_process() {
        let h = harness();
        h.w.show().unwrap();
        h.w.window()
            .set_size(slint::LogicalSize::new(1180.0, 720.0));
        let height = |h: &Harness| element_geometry(h, "MainWindow::status-bar").3;
        let one = height(&h);
        assert!((one - 26.0).abs() < 0.5, "idle: {one}");
        show_op(&h, "Copying 1 of 2: a.txt", 0.5);
        assert!(
            (height(&h) - one).abs() < 0.5,
            "one process still fits one row"
        );
        let model = h.ctrl.borrow().ops_model.clone();
        model.push(OpRow {
            id: 2,
            text: "Deleting 1 of 3: b.txt".into(),
            fraction: 0.2,
        });
        assert!(
            (height(&h) - 2.0 * one).abs() < 0.5,
            "two processes, two rows"
        );
        h.w.set_deep_running(true);
        assert!(
            (height(&h) - 3.0 * one).abs() < 0.5,
            "a content check adds a row"
        );
        let stops =
            i_slint_backend_testing::ElementHandle::find_by_accessible_label(&h.w, "Stop").count();
        assert_eq!(stops, 2, "each operation has its own red X");
        h.w.set_deep_running(false);
        hide_ops(&h);
        assert!((height(&h) - one).abs() < 0.5, "back to one row");
    }

    #[test]
    fn stopping_one_operation_leaves_the_other_running() {
        let h = harness();
        put(&h.l, "big/one.txt", &"1".repeat(40_000));
        recompare(&h);
        select(&h, "big", 0);
        h.w.invoke_ctx_action("copy".into());
        select(&h, "r_only.txt", 1);
        h.w.invoke_ctx_action("delete".into());
        h.w.invoke_confirm_yes();
        let second = op_rows(&h)[1].id;
        h.w.invoke_op_stop(second);
        assert_eq!(h.w.get_confirm_title(), "Stop deleting?");
        h.w.invoke_confirm_yes();
        {
            let c = h.ctrl.borrow();
            assert!(!c.ops[0].cancel.is_cancelled(), "the copy keeps going");
            assert!(c.ops[1].cancel.is_cancelled());
        }
        assert_eq!(op_rows(&h)[1].text, "Stopping…");
        finish_all(&h, 2);
        settle(&h);
        assert!(h.r.join("big/one.txt").exists());
    }

    #[test]
    fn no_copy_move_delete_or_rename_while_a_comparison_is_scanning() {
        let h = harness();
        select(&h, "a.txt", 0);
        h.w.set_busy(true);
        let menu = open_menu(&h, "a.txt", 0);
        for item in ["Copy to Right", "Move to Right", "Delete…", "Rename…"] {
            assert!(
                !menu_enabled(&menu, item),
                "{item} must be off while scanning"
            );
        }
        select(&h, "a.txt", 0);
        for action in ["copy", "move", "delete", "rename"] {
            h.w.invoke_ctx_action(action.into());
            assert!(op_rows(&h).is_empty(), "{action} started during a scan");
            assert!(
                !h.w.get_show_confirm() && !h.w.get_show_rename(),
                "{action}"
            );
            assert!(
                h.w.get_status().contains("Wait for the comparison"),
                "{}",
                h.w.get_status()
            );
        }
        // A confirmation answered after a scan began is refused too.
        h.w.set_busy(false);
        h.w.invoke_ctx_action("delete".into());
        assert!(h.w.get_show_confirm());
        h.w.set_busy(true);
        h.w.invoke_confirm_yes();
        assert!(op_rows(&h).is_empty());
        assert!(h.l.join("a.txt").exists());
        h.w.set_busy(false);
        // Once the scan is over, they work again.
        let menu = open_menu(&h, "a.txt", 0);
        assert!(menu_enabled(&menu, "Copy to Right"));
    }

    #[test]
    fn only_one_comparison_runs_at_a_time() {
        let h = harness();
        start_compare_run(&h.ctrl, &h.w, false);
        assert!(h.w.get_busy());
        let first = h.ctrl.borrow().cancel.clone().unwrap();
        // A second start while scanning does not start another scan: the
        // controller still holds the first scan's stop token.
        start_compare_run(&h.ctrl, &h.w, false);
        // A refresh stops the running scan and starts once it has stopped.
        refresh_compare(&h.ctrl, &h.w, false);
        assert!(first.is_cancelled());
        assert!(
            h.ctrl.borrow().cancel.as_ref().unwrap().is_cancelled(),
            "a second scan was started alongside the first"
        );
        assert!(h.ctrl.borrow().refresh_queued);
        settle(&h);
        assert!(!h.w.get_busy());
    }

    #[test]
    fn an_operation_on_items_already_being_worked_on_is_refused() {
        let h = harness();
        put(&h.l, "big/one.txt", &"1".repeat(40_000));
        recompare(&h);
        expand(&h, "big");
        select(&h, "big", 0);
        h.w.invoke_ctx_action("copy".into());
        // Deleting a file inside the folder being copied.
        select(&h, "one.txt", 0);
        h.w.invoke_ctx_action("delete".into());
        assert!(!h.w.get_show_confirm());
        assert!(
            h.w.get_status().contains("copy that is still running"),
            "{}",
            h.w.get_status()
        );
        assert_eq!(op_rows(&h).len(), 1);
        // A different item is fine.
        select(&h, "both.txt", 0);
        h.w.invoke_ctx_action("copy".into());
        assert_eq!(op_rows(&h).len(), 2);
        finish_all(&h, 2);
        settle(&h);
        assert!(h.l.join("big/one.txt").exists());
    }

    #[test]
    fn synchronizing_waits_for_running_operations() {
        let h = harness();
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("copy".into());
        open_sync_dialog(&h.ctrl, &h.w);
        assert!(!h.w.get_show_sync());
        assert!(h.w.get_status().contains("before synchronizing"));
        finish_all(&h, 1);
        settle(&h);
        open_sync_dialog(&h.ctrl, &h.w);
        assert!(h.w.get_show_sync());
    }

    #[test]
    fn the_selection_survives_an_operation_finishing() {
        let h = harness();
        select(&h, "a.txt", 0);
        h.w.invoke_ctx_action("copy".into());
        // While it runs, the user picks the next items.
        select(&h, "both.txt", 0);
        finish_all(&h, 1);
        settle(&h);
        assert!(h.ctrl.borrow().selection.sets[0].contains(Path::new("both.txt")));
    }

    // ---- hash cache size setting ----

    #[test]
    fn the_hash_cache_size_is_a_setting_with_a_default() {
        let h = harness();
        assert_eq!(h.ctrl.borrow().settings.hash_cache_max, DEFAULT_MAX_ENTRIES);
        open_settings_dialog(&h.ctrl, &h.w);
        assert_eq!(h.w.get_settings_cache_max(), "500,000");
        h.w.set_settings_cache_max("2,000,000".into());
        settings_save(&h.ctrl, &h.w);
        assert!(!h.w.get_show_settings());
        assert_eq!(h.ctrl.borrow().settings.hash_cache_max, 2_000_000);
        // It is saved with the other settings.
        assert_eq!(Settings::load().hash_cache_max, 2_000_000);
        open_settings_dialog(&h.ctrl, &h.w);
        assert_eq!(h.w.get_settings_cache_max(), "2,000,000");
    }

    #[test]
    fn a_bad_hash_cache_size_keeps_the_dialog_open_and_says_why() {
        let h = harness();
        for bad in ["", "lots", "-5", "999", "100000001"] {
            open_settings_dialog(&h.ctrl, &h.w);
            h.w.set_settings_cache_max(bad.into());
            settings_save(&h.ctrl, &h.w);
            assert!(
                h.w.get_show_settings(),
                "{bad:?} should not close the dialog"
            );
            assert!(
                h.w.get_settings_error()
                    .contains("whole number from 1,000 to 100,000,000"),
                "{bad:?}: {}",
                h.w.get_settings_error()
            );
            assert_eq!(h.ctrl.borrow().settings.hash_cache_max, DEFAULT_MAX_ENTRIES);
        }
        // Fixing it clears the message and saves.
        h.w.set_settings_cache_max("1 000".into());
        settings_save(&h.ctrl, &h.w);
        assert!(!h.w.get_show_settings());
        assert_eq!(h.w.get_settings_error(), "");
        assert_eq!(h.ctrl.borrow().settings.hash_cache_max, 1_000);
    }

    #[test]
    fn lowering_the_hash_cache_size_drops_the_oldest_hashes() {
        use comparecaracal_core::hashcache::FileStamp;
        let h = harness();
        let cache = h.ctrl.borrow().hash_cache.clone().unwrap();
        let stamp = FileStamp {
            size: 1,
            mtime_ns: 1,
            inode: 1,
            ctime_ns: 1,
        };
        for i in 0..3_000 {
            cache.put(Path::new(&format!("/fake/f{i}")), &stamp, [0u8; 32]);
        }
        cache.flush();
        assert_eq!(cache.len(), 3_000);
        open_settings_dialog(&h.ctrl, &h.w);
        h.w.set_settings_cache_max("2000".into());
        settings_save(&h.ctrl, &h.w);
        // Pruning runs in the background and keeps 90% of the new size.
        let mut left = cache.len();
        for _ in 0..100 {
            if left <= 2_000 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
            left = cache.len();
        }
        assert_eq!(left, 1_800);
        // Raising it again removes nothing.
        open_settings_dialog(&h.ctrl, &h.w);
        h.w.set_settings_cache_max("5000".into());
        settings_save(&h.ctrl, &h.w);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(cache.len(), 1_800);
    }

    #[test]
    fn the_cache_opens_with_the_configured_size() {
        use comparecaracal_core::hashcache::FileStamp;
        let h = harness();
        let cache = h.ctrl.borrow().hash_cache.clone().unwrap();
        let stamp = FileStamp {
            size: 1,
            mtime_ns: 1,
            inode: 1,
            ctime_ns: 1,
        };
        for i in 0..1_500 {
            cache.put(Path::new(&format!("/fake/g{i}")), &stamp, [0u8; 32]);
        }
        cache.flush();
        drop(cache);
        let mut settings = h.ctrl.borrow().settings.clone();
        settings.hash_cache_max = 1_000;
        h.ctrl.borrow_mut().hash_cache = None;
        let reopened = open_hash_cache(&settings).unwrap();
        assert_eq!(reopened.len(), 900);
    }

    #[test]
    fn hash_cache_sizes_are_read_with_or_without_grouping() {
        use crate::license_mgr::{group_digits, parse_hash_cache_max};
        assert_eq!(parse_hash_cache_max("500000"), Ok(500_000));
        assert_eq!(parse_hash_cache_max("1,250,000"), Ok(1_250_000));
        assert_eq!(parse_hash_cache_max(" 2 000 000 "), Ok(2_000_000));
        assert_eq!(parse_hash_cache_max("3_000"), Ok(3_000));
        assert!(parse_hash_cache_max("1.5e6").is_err());
        assert_eq!(group_digits(500_000), "500,000");
        assert_eq!(group_digits(1_000), "1,000");
        assert_eq!(group_digits(100_000_000), "100,000,000");
        assert_eq!(group_digits(999), "999");
    }

    #[test]
    fn the_gear_button_at_the_left_of_the_toolbar_opens_settings() {
        use i_slint_backend_testing::ElementHandle;
        let h = harness();
        h.w.show().unwrap();
        h.w.window()
            .set_size(slint::LogicalSize::new(1180.0, 720.0));
        let gear: Vec<_> = ElementHandle::find_by_accessible_label(&h.w, "Settings").collect();
        assert_eq!(gear.len(), 1, "one Settings button");
        // Leftmost of the toolbar buttons.
        let unified = ElementHandle::find_by_accessible_label(&h.w, "Unified view")
            .next()
            .unwrap();
        assert!(gear[0].absolute_position().x < unified.absolute_position().x);
        assert!(gear[0].absolute_position().x < 20.0, "at the far left");
        assert!(!h.w.get_show_settings());
        gear[0].invoke_accessible_default_action();
        assert!(h.w.get_show_settings(), "the gear opens Settings");
    }

    #[test]
    fn folder_arrows_can_be_opened_by_name_for_screen_readers() {
        use i_slint_backend_testing::ElementHandle;
        let h = harness();
        h.w.show().unwrap();
        h.w.window()
            .set_size(slint::LogicalSize::new(1180.0, 720.0));
        assert!(!row_is_open(&h, "dir"));
        let arrow = ElementHandle::find_by_accessible_label(&h.w, "Expand dir")
            .next()
            .expect("the folder arrow has a name");
        arrow.invoke_accessible_default_action();
        assert!(row_is_open(&h, "dir"));
        assert!(
            ElementHandle::find_by_accessible_label(&h.w, "Collapse dir")
                .next()
                .is_some()
        );
    }
}
