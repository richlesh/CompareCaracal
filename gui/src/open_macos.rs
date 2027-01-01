//! macOS: files and folders dropped on the Dock or Finder icon of a copy of
//! CompareCaracal that is already running.
//!
//! On a cold launch the launcher shim collects the dropped paths and passes
//! them to the GUI as arguments (see `launch/`). A running app instead gets an
//! `application:openURLs:` message on its `NSApplication` delegate. That
//! delegate belongs to winit, which does not implement the message, so the
//! drop would be ignored. This module adds the method to winit's delegate
//! class at run time. The method starts a new CompareCaracal instance with the
//! first two dropped paths, the same as dropping them on the closed app.

use std::cell::RefCell;
use std::os::raw::c_char;
use std::time::{Duration, Instant};

use comparecaracal_core::collect::{PathCollector, DEFAULT_WINDOW};

use objc2::ffi;
use objc2::runtime::{AnyClass, AnyObject, Sel};
use objc2::{class, msg_send, sel};
use objc2_foundation::{NSArray, NSURL};

/// Add `application:openURLs:` to the app delegate. Winit creates the delegate
/// when its event loop is built, which may be after this is called, so retry
/// for a few seconds if it is not there yet.
pub fn install() {
    install_with_retries(40);
}

fn install_with_retries(tries_left: u32) {
    if try_install() || tries_left == 0 {
        return;
    }
    slint::Timer::single_shot(Duration::from_millis(250), move || {
        install_with_retries(tries_left - 1);
    });
}

/// Returns true once the delegate answers `application:openURLs:`.
fn try_install() -> bool {
    // SAFETY: called on the main thread (a Slint timer or the UI thread). The
    // objects are used only for the duration of the call.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        if app.is_null() {
            return false;
        }
        let delegate: *mut AnyObject = msg_send![app, delegate];
        if delegate.is_null() {
            return false;
        }
        let selector = sel!(application:openURLs:);
        let responds: bool = msg_send![delegate, respondsToSelector: selector];
        if responds {
            return true;
        }
        let class: &AnyClass = (*delegate).class();
        let imp: unsafe extern "C" fn(&AnyObject, Sel, &AnyObject, &NSArray<NSURL>) = open_urls;
        // SAFETY: the type encoding "v@:@@" below matches `open_urls`.
        let imp: unsafe extern "C" fn() = std::mem::transmute(imp);
        let types = c"v@:@@".as_ptr() as *const c_char;
        ffi::class_addMethod(
            class as *const AnyClass as *mut ffi::objc_class,
            selector.as_ptr(),
            Some(imp),
            types,
        )
    }
}

/// `- (void)application:(NSApplication *)app openURLs:(NSArray<NSURL *> *)urls`
unsafe extern "C" fn open_urls(
    _this: &AnyObject,
    _cmd: Sel,
    _app: &AnyObject,
    urls: &NSArray<NSURL>,
) {
    for i in 0..urls.count() {
        if let Some(p) = unsafe { urls.objectAtIndex(i) }.path() {
            collect_path(p.to_string());
        }
    }
}

thread_local! {
    /// Paths from open events. Finder may send one event per selected item, so
    /// they are held for a short window and combined.
    static COLLECTOR: RefCell<PathCollector> = RefCell::new(PathCollector::default());
}

/// Add a path from an open event and check for a finished batch a little
/// after the window has passed.
fn collect_path(path: String) {
    COLLECTOR.with(|c| c.borrow_mut().push(path, Instant::now()));
    slint::Timer::single_shot(DEFAULT_WINDOW + Duration::from_millis(50), flush);
}

fn flush() {
    let batch = COLLECTOR.with(|c| c.borrow_mut().take_ready(Instant::now()));
    let Some(mut paths) = batch else { return };
    // Two paths compare; one fills the left side; more than two use the first
    // two, as on the command line.
    paths.truncate(2);
    if paths.is_empty() || crate::app::complete_startup_selection(&paths) {
        return;
    }
    if let Err(e) = crate::app::open_new_window(&paths) {
        tracing::warn!("could not open a new window for the dropped items: {e}");
    }
}
