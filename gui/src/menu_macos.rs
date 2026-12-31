//! Native macOS menu bar (built with [`muda`]). The App, Edit and Help menus
//! come from GlowingCatRustKit; this file adds CompareCaracal's File menu and
//! routes the clicks.
//!
//! On macOS the menu bar lives in the system bar at the top of the screen, not
//! inside the window. Slint's declarative `MenuBar` *does* render natively via
//! muda, but in Slint 1.18 it always synthesises a fixed Application menu
//! (About / Services / Hide / Quit) and gives no way to inject our own
//! *About…* or *Settings…* items into it ("menu roles" are not implemented
//! yet). So on macOS we bypass the Slint `MenuBar` and build the whole menu
//! ourselves with muda, which lets us put *About CompareCaracal…* and
//! *Settings…* in the Application menu exactly where macOS users expect them.
//!
//! The muda version is pinned in `Cargo.toml` to the same one Slint's winit
//! backend uses, so there is a single `muda` in the dependency tree and its
//! process-global `MenuEvent` channel is shared. Because our UI contains no
//! Slint `MenuBar`/`ContextMenuArea` on macOS, Slint never installs its own
//! muda event handler, leaving `MenuEvent::receiver()` free for us to poll.

use glowingcat_rust_kit::menu_macos::{self, Quit, StandardItem};
use muda::{
    accelerator::{Accelerator, Code, Modifiers},
    Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu,
};
use slint::ComponentHandle;

use crate::app::MainWindow;
use std::cell::RefCell;

// Stable ids for our custom items so we can route activation back to the UI.
const ID_NEW: &str = "file.new";
const ID_COMPARE: &str = "file.compare";
const ID_SYNC: &str = "file.sync";
const ID_MERGE3: &str = "file.merge3";
const ID_QA_INSTALL: &str = "file.quickaction.install";
const ID_QA_REMOVE: &str = "file.quickaction.remove";
// Recents items are "recent.<index>"; "recent.clear" empties the list.
const ID_RECENT_PREFIX: &str = "recent.";

thread_local! {
    /// The File > Recents submenu, rebuilt whenever the list changes.
    static RECENTS: RefCell<Option<Submenu>> = const { RefCell::new(None) };
}

/// Replace the items in File > Recents with `labels` (newest first).
pub fn set_recents(labels: &[String]) {
    RECENTS.with(|r| {
        let r = r.borrow();
        let Some(sub) = r.as_ref() else { return };
        while sub.remove_at(0).is_some() {}
        if labels.is_empty() {
            let _ = sub.append(&MenuItem::new("No Recent Comparisons", false, None));
            return;
        }
        for (i, label) in labels.iter().enumerate() {
            let _ = sub.append(&MenuItem::with_id(
                format!("{ID_RECENT_PREFIX}{i}"),
                label,
                true,
                None,
            ));
        }
        let _ = sub.append(&PredefinedMenuItem::separator());
        let _ = sub.append(&MenuItem::with_id(
            format!("{ID_RECENT_PREFIX}clear"),
            "Clear Recents",
            true,
            None,
        ));
    });
}
/// Build the native macOS menu, install it as the application menu, and start
/// polling for menu events (routing them to the window's callbacks).
///
/// The returned [`Menu`] must be kept alive for the lifetime of the app, so the
/// caller should hold on to it (dropping it would tear the menu down).
pub fn install(window: &MainWindow) -> Menu {
    // The App menu (with our own Quit, so the app can refuse while a copy,
    // move or delete is running), Edit and Help.
    let menu = menu_macos::standard("CompareCaracal", Quit::App);

    // ---- File -----------------------------------------------------------
    let file_menu = Submenu::new("File", true);
    let new_item = MenuItem::with_id(
        ID_NEW,
        "New",
        true,
        Some(Accelerator::new(Some(Modifiers::META), Code::KeyN)),
    );
    let compare_item = MenuItem::with_id(
        ID_COMPARE,
        "Compare",
        true,
        Some(Accelerator::new(Some(Modifiers::META), Code::KeyR)),
    );
    let sync_item = MenuItem::with_id(
        ID_SYNC,
        "Synchronize…",
        true,
        Some(Accelerator::new(
            Some(Modifiers::META | Modifiers::SHIFT),
            Code::KeyS,
        )),
    );
    let merge3_item = MenuItem::with_id(ID_MERGE3, "Merge Three Files…", true, None);
    let qa_install_item =
        MenuItem::with_id(ID_QA_INSTALL, "Install Finder Quick Action…", true, None);
    let qa_remove_item = MenuItem::with_id(ID_QA_REMOVE, "Remove Finder Quick Action", true, None);
    let recents_menu = Submenu::new("Recents", true);
    RECENTS.with(|r| *r.borrow_mut() = Some(recents_menu.clone()));
    // After the App menu, before Edit.
    menu.insert(&file_menu, 1).unwrap();
    file_menu
        .append_items(&[
            &new_item,
            &PredefinedMenuItem::separator(),
            &compare_item,
            &sync_item,
            &merge3_item,
            &recents_menu,
            &PredefinedMenuItem::separator(),
            &qa_install_item,
            &qa_remove_item,
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::close_window(None),
        ])
        .unwrap();

    // Install into the shared NSApp. Must run on the main thread (we are).
    menu.init_for_nsapp();

    install_event_handler(window);

    menu
}

/// Receive muda menu events and dispatch them to the window on the UI thread.
///
/// We register our own handler via [`MenuEvent::set_event_handler`] (the
/// pattern muda recommends for event-loop integrations). The handler runs on
/// the main thread; we hop onto the Slint event loop with
/// [`slint::invoke_from_event_loop`] before touching the window. Because we
/// disable Slint's default menu bar (see `app::run`), Slint never installs its
/// own handler, so ours is the one muda uses.
fn install_event_handler(window: &MainWindow) {
    let weak = window.as_weak();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(window) = weak.upgrade() {
                dispatch(&window, &event.id);
            }
        });
    }));
}

/// Route a menu id to the corresponding window callback. Unknown ids (e.g. the
/// predefined Quit/Edit items, which macOS handles itself) are ignored.
fn dispatch(window: &MainWindow, id: &MenuId) {
    let id_str = id.as_ref();
    if let Some(rest) = id_str.strip_prefix(ID_RECENT_PREFIX) {
        if rest == "clear" {
            window.invoke_clear_recents();
        } else if let Ok(i) = rest.parse::<i32>() {
            window.invoke_open_recent(i);
        }
        return;
    }
    if let Some(item) = menu_macos::standard_item(id_str) {
        match item {
            StandardItem::About => window.invoke_open_about(),
            StandardItem::Settings => window.invoke_open_settings(),
            StandardItem::License => window.invoke_open_license(),
            StandardItem::Quit => window.invoke_quit(),
            StandardItem::Cut => window.invoke_edit_cut(),
            StandardItem::Copy => window.invoke_edit_copy(),
            StandardItem::Paste => window.invoke_edit_paste(),
            StandardItem::SelectAll => window.invoke_edit_select_all(),
        }
        return;
    }
    match id_str {
        ID_NEW => window.invoke_new_window(),
        ID_COMPARE => window.invoke_compare(),
        ID_SYNC => window.invoke_open_sync(),
        ID_MERGE3 => window.invoke_open_merge3(),
        ID_QA_INSTALL => quick_action_dialog(true),
        ID_QA_REMOVE => quick_action_dialog(false),
        _ => {}
    }
}

/// File > Install / Remove Finder Quick Action: copy the workflow into
/// `~/Library/Services` (or delete it) and tell the user what happened.
fn quick_action_dialog(install: bool) {
    use comparecaracal_core::quickaction;
    let result = match quickaction::services_dir() {
        None => Err("no home folder".to_string()),
        Some(dir) if install => quickaction::install(&dir)
            .map(|_| {
                "Installed. In Finder, select two files or two folders, right-click and choose \
                 Quick Actions > Compare with CompareCaracal. If it is not listed, enable it in \
                 System Settings > Privacy & Security > Extensions > Finder."
                    .to_string()
            })
            .map_err(|e| e.to_string()),
        Some(dir) => quickaction::uninstall(&dir)
            .map(|was| {
                if was {
                    "The Quick Action was removed."
                } else {
                    "The Quick Action was not installed."
                }
                .to_string()
            })
            .map_err(|e| e.to_string()),
    };
    let (level, text) = match result {
        Ok(t) => (rfd::MessageLevel::Info, t),
        Err(e) => (rfd::MessageLevel::Error, format!("Failed: {e}")),
    };
    rfd::MessageDialog::new()
        .set_level(level)
        .set_title("Finder Quick Action")
        .set_description(text)
        .show();
}
