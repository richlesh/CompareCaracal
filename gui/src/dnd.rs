//! Drag-and-drop of files and folders from the operating system.
//!
//! Slint's winit backend does not deliver external file drops to `DropArea`,
//! so this module listens to winit's `HoveredFile` / `DroppedFile` events
//! directly. Those events carry no pointer position, so the position is read
//! from the operating system when needed (see [`global_cursor`]). The side of
//! the window a drop lands on decides whether it sets the left or the right
//! compare path.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use slint::winit_030::{winit, EventResult, WinitWindowAccessor};
use slint::ComponentHandle;
use winit::event::WindowEvent;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// Which half of a window of `width` a horizontal position falls in.
pub fn side_for(x: f64, width: f64) -> Side {
    if x < width / 2.0 {
        Side::Left
    } else {
        Side::Right
    }
}

/// Decide which paths go where. One path goes to `side`; two or more (dropped
/// together) fill left then right in order, ignoring the pointer position.
pub fn assign(paths: &[PathBuf], side: Side) -> (Option<PathBuf>, Option<PathBuf>) {
    match paths {
        [] => (None, None),
        [p] => match side {
            Side::Left => (Some(p.clone()), None),
            Side::Right => (None, Some(p.clone())),
        },
        [a, b, ..] => (Some(a.clone()), Some(b.clone())),
    }
}

/// Pointer position in screen pixels (physical), if the platform can tell us.
#[cfg(target_os = "macos")]
fn global_cursor(scale: f64) -> Option<(f64, f64)> {
    use core_graphics::event::CGEvent;
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState).ok()?;
    let p = CGEvent::new(source).ok()?.location();
    // Quartz reports points with a top-left origin; winit positions are
    // physical pixels.
    Some((p.x * scale, p.y * scale))
}

#[cfg(target_os = "windows")]
fn global_cursor(_scale: f64) -> Option<(f64, f64)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut p = POINT::default();
    // SAFETY: `p` is a valid, writable POINT.
    unsafe { GetCursorPos(&mut p).ok()? };
    Some((p.x as f64, p.y as f64))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn global_cursor(_scale: f64) -> Option<(f64, f64)> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::ConnectionExt;
    // winit only delivers file drops on X11, so asking the X server is enough.
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots.get(screen)?.root;
    let r = conn.query_pointer(root).ok()?.reply().ok()?;
    Some((r.root_x as f64, r.root_y as f64))
}

#[cfg(not(any(unix, target_os = "windows")))]
fn global_cursor(_scale: f64) -> Option<(f64, f64)> {
    None
}

/// Pointer x position in logical window coordinates.
fn cursor_x(window: &slint::Window) -> Option<f64> {
    window
        .with_winit_window(|w| {
            let scale = w.scale_factor();
            let inner = w.inner_position().ok()?;
            let (gx, _) = global_cursor(scale)?;
            Some((gx - inner.x as f64) / scale)
        })
        .flatten()
}

struct State {
    pending: Vec<PathBuf>,
    side: Option<Side>,
    /// Last pointer x seen by winit before the drag started (logical).
    last_x: Option<f64>,
}

pub struct Callbacks {
    /// Called while a drag hovers (`Some(side)`) and when it ends (`None`).
    pub hover: Box<dyn Fn(Option<Side>)>,
    /// Called once per drop with the dropped paths and the side under the
    /// pointer (`None` when the position could not be determined).
    pub dropped: Box<dyn Fn(Option<Side>, Vec<PathBuf>)>,
}

fn current_side(window: &slint::Window, state: &RefCell<State>) -> Option<Side> {
    let x = cursor_x(window).or(state.borrow().last_x)?;
    let width = window.size().to_logical(window.scale_factor()).width as f64;
    Some(side_for(x, width))
}

/// Start listening for file drops on `component`'s window.
pub fn install<C: ComponentHandle + 'static>(component: &C, cb: Callbacks) {
    let cb = Rc::new(cb);
    let state = Rc::new(RefCell::new(State {
        pending: Vec::new(),
        side: None,
        last_x: None,
    }));
    let poll = Rc::new(slint::Timer::default());
    let flush = Rc::new(slint::Timer::default());
    let weak = component.as_weak();

    component
        .window()
        .on_winit_window_event(move |window, event| {
            match event {
                WindowEvent::CursorMoved { position, .. } => {
                    state.borrow_mut().last_x = Some(position.x / window.scale_factor() as f64);
                }
                WindowEvent::HoveredFile(_) => {
                    if !poll.running() {
                        let (weak, state, cb) = (weak.clone(), state.clone(), cb.clone());
                        poll.start(
                            slint::TimerMode::Repeated,
                            Duration::from_millis(50),
                            move || {
                                if let Some(c) = weak.upgrade() {
                                    (cb.hover)(current_side(c.window(), &state));
                                }
                            },
                        );
                    }
                }
                WindowEvent::HoveredFileCancelled => {
                    poll.stop();
                    (cb.hover)(None);
                }
                WindowEvent::DroppedFile(path) => {
                    poll.stop();
                    (cb.hover)(None);
                    if state.borrow().pending.is_empty() {
                        let side = current_side(window, &state);
                        state.borrow_mut().side = side;
                    }
                    state.borrow_mut().pending.push(path.clone());
                    // Several files of one drop arrive as consecutive events;
                    // wait briefly so they are handled together.
                    let (state, cb) = (state.clone(), cb.clone());
                    flush.start(
                        slint::TimerMode::SingleShot,
                        Duration::from_millis(40),
                        move || {
                            let (paths, side) = {
                                let mut st = state.borrow_mut();
                                (std::mem::take(&mut st.pending), st.side.take())
                            };
                            if !paths.is_empty() {
                                (cb.dropped)(side, paths);
                            }
                        },
                    );
                }
                _ => {}
            }
            EventResult::Propagate
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves() {
        assert_eq!(side_for(0.0, 1000.0), Side::Left);
        assert_eq!(side_for(499.9, 1000.0), Side::Left);
        assert_eq!(side_for(500.0, 1000.0), Side::Right);
        assert_eq!(side_for(999.0, 1000.0), Side::Right);
    }

    #[test]
    fn one_path_goes_to_its_side() {
        let p = vec![PathBuf::from("/a")];
        assert_eq!(assign(&p, Side::Left), (Some("/a".into()), None));
        assert_eq!(assign(&p, Side::Right), (None, Some("/a".into())));
    }

    #[test]
    fn two_paths_fill_left_then_right() {
        let p = vec![
            PathBuf::from("/a"),
            PathBuf::from("/b"),
            PathBuf::from("/c"),
        ];
        assert_eq!(
            assign(&p, Side::Right),
            (Some("/a".into()), Some("/b".into()))
        );
        assert_eq!(assign(&[], Side::Left), (None, None));
    }
}
