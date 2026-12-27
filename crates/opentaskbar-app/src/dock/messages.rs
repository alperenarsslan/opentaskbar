#![allow(clippy::undocumented_unsafe_blocks)]
// Best-effort filesystem/registration cleanup; failures are intentionally ignored.
#![allow(clippy::let_underscore_untyped)]
use crate::dock::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_RBUTTON;

// Never retain WM_DPICHANGED's borrowed RECT across a nested message loop.
pub(crate) const WM_REFRESH_DISPLAY: u32 = WM_APP + 0x39;
/// Measure the native taskbar again and move the dock if it changed.
pub(crate) const WM_APP_NATIVE_BAR: u32 = WM_APP + 0x3F;
thread_local! {
    static DEFERRED_MESSAGES: std::cell::RefCell<Vec<(usize, u32, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn defer_dock_message(hwnd: usize, message: u32, value: usize) {
    DEFERRED_MESSAGES.with_borrow_mut(|pending| {
        if let Some(entry) = pending.iter_mut().find(|e| e.0 == hwnd && e.1 == message) {
            entry.2 = value;
        } else {
            pending.push((hwnd, message, value));
        }
    });
}

/// A mouse press on a dock whose open flyout keeps `DockState` borrowed.
#[derive(Clone, Copy)]
struct HeldClick {
    hwnd: usize,
    down: u32,
    up: u32,
    pressed_at: LPARAM,
    released_at: Option<LPARAM>,
}

thread_local! {
    static HELD_CLICK: std::cell::Cell<Option<HeldClick>> = const { std::cell::Cell::new(None) };
}

/// Takes a click that hits the dock behind its open flyout: closes the flyout and replays the
/// click once the dock can handle it. `false` for any other message.
pub(crate) fn hold_click_for_flyout(hwnd: usize, msg: u32, point: LPARAM) -> bool {
    let (down, up) = match msg {
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => (WM_LBUTTONDOWN, WM_LBUTTONUP),
        WM_RBUTTONDOWN => (WM_RBUTTONDOWN, WM_RBUTTONUP),
        _ => {
            let Some(mut held) = HELD_CLICK
                .get()
                .filter(|held| held.hwnd == hwnd && held.up == msg)
            else {
                return false;
            };
            held.released_at = Some(point);
            HELD_CLICK.set(Some(held));
            return true;
        }
    };
    if !crate::ui::flyout::is_active_flyout_open() {
        return false;
    }
    crate::ui::flyout::dismiss_active_flyout();
    HELD_CLICK.set(Some(HeldClick {
        hwnd,
        down,
        up,
        pressed_at: point,
        released_at: None,
    }));
    true
}

/// The messages that replay `held`. A press still held gets its release from Windows; one
/// released somewhere else is no click on the dock.
fn held_click_messages(held: HeldClick, button_down: bool) -> Vec<(u32, LPARAM)> {
    let press = (held.down, held.pressed_at);
    match held.released_at {
        Some(point) => vec![press, (held.up, point)],
        None if button_down => vec![press],
        None => Vec::new(),
    }
}

fn replay_held_click(hwnd: usize) {
    let Some(held) = HELD_CLICK.get().filter(|held| held.hwnd == hwnd) else {
        return;
    };
    HELD_CLICK.set(None);
    let button_down = [VK_LBUTTON, VK_RBUTTON]
        .into_iter()
        // SAFETY: reads the state of a valid virtual key.
        .any(|button| unsafe { GetAsyncKeyState(i32::from(button)) } < 0);
    for (message, point) in held_click_messages(held, button_down) {
        // SAFETY: a mouse message carries only scalar values.
        if unsafe { PostMessageW(hwnd as HWND, message, 0, point) } == 0 {
            opentaskbar_core::log::warn("Could not replay a click on the dock.");
        }
    }
}

pub struct DockWndProcGuard(usize);

impl DockWndProcGuard {
    pub(crate) fn try_enter(hwnd: usize) -> Option<Self> {
        DOCK_WNDPROC_ACTIVE.with(|active| {
            let mut active = active.borrow_mut();
            if active.contains(&hwnd) {
                None
            } else {
                active.push(hwnd);
                Some(Self(hwnd))
            }
        })
    }

    /// True while a `wnd_proc` frame for `hwnd` is running on this thread.
    pub(crate) fn is_entered(hwnd: usize) -> bool {
        DOCK_WNDPROC_ACTIVE.with(|active| active.borrow().contains(&hwnd))
    }
}
impl Drop for DockWndProcGuard {
    fn drop(&mut self) {
        let hwnd = self.0;
        DOCK_WNDPROC_ACTIVE.with(|active| {
            active.borrow_mut().retain(|&h| h != hwnd);
        });
        if take_vsync_dropped(hwnd) {
            VSYNC_REPOST_PENDING.with(|pending| pending.set(false));
            unsafe {
                let _ = PostMessageW(hwnd as HWND, WM_APP_VSYNC, 0, 0);
            }
        }
        if take_genie_action_dropped(hwnd) {
            unsafe {
                let _ = PostMessageW(hwnd as HWND, WM_APP_GENIE_WINDOW_ACTION, 0, 0);
            }
        }
        replay_held_click(hwnd);
        DEFERRED_MESSAGES.with_borrow_mut(|pending| {
            pending.retain(|&(owner, message, value)| {
                if owner != hwnd {
                    return true;
                }
                // SAFETY: private messages carry only scalar values and are posted asynchronously.
                if unsafe { PostMessageW(hwnd as HWND, message, value, 0) } == 0 {
                    opentaskbar_core::log::warn("Could not queue deferred Dock message.");
                }
                false
            });
        });
    }
}

/// Runs `body` on the state of dock `hwnd`. `None` when the dock is gone or a frame of its
/// window procedure already holds the state.
pub(crate) fn with_dock_state<R>(hwnd: usize, body: impl FnOnce(&mut DockState) -> R) -> Option<R> {
    let _guard = DockWndProcGuard::try_enter(hwnd)?;
    // SAFETY: reads the window's own user data; a destroyed window yields null.
    let state = unsafe { GetWindowLongPtrW(hwnd as HWND, GWLP_USERDATA) as *mut DockState };
    // SAFETY: the pointer is the live `DockState` owned by this window on this thread, and the
    // guard above keeps every other frame from borrowing it.
    unsafe { state.as_mut() }.map(body)
}

mod helpers;
pub(in crate::dock) mod hooks;
mod input;
mod session;
mod wndproc;

pub use self::helpers::*;
pub use self::hooks::*;
pub use self::input::*;
pub use self::session::*;
pub use self::wndproc::*;

#[cfg(test)]
mod dock_state_tests {
    use super::*;

    #[test]
    fn the_state_is_only_reached_while_no_frame_holds_it() {
        // Not a window, so there is no state behind it either.
        const DOCK: usize = 0x7FFF_FFF0;
        assert_eq!(with_dock_state(DOCK, |_| ()), None);
        assert!(!DockWndProcGuard::is_entered(DOCK), "released again");

        let frame = DockWndProcGuard::try_enter(DOCK).expect("free");
        assert_eq!(with_dock_state(DOCK, |_| ()), None);
        assert!(
            DockWndProcGuard::is_entered(DOCK),
            "the frame that holds the state keeps it"
        );
        drop(frame);
        assert!(!DockWndProcGuard::is_entered(DOCK));
    }
}

#[cfg(test)]
mod held_click_tests {
    use super::*;

    const PRESSED_AT: LPARAM = 11;
    const RELEASED_AT: LPARAM = 12;

    fn held(released_at: Option<LPARAM>) -> HeldClick {
        HeldClick {
            hwnd: 1,
            down: WM_LBUTTONDOWN,
            up: WM_LBUTTONUP,
            pressed_at: PRESSED_AT,
            released_at,
        }
    }

    #[test]
    fn a_click_behind_a_flyout_is_replayed_exactly_once() {
        let press = (WM_LBUTTONDOWN, PRESSED_AT);
        assert_eq!(
            held_click_messages(held(Some(RELEASED_AT)), false),
            [press, (WM_LBUTTONUP, RELEASED_AT)]
        );
        // Windows still delivers the release of a held button.
        assert_eq!(held_click_messages(held(None), true), [press]);
        // Released outside the dock.
        assert_eq!(held_click_messages(held(None), false), []);
    }

    #[test]
    fn only_a_press_with_an_open_flyout_is_held() {
        assert!(!hold_click_for_flyout(1, WM_LBUTTONDOWN, PRESSED_AT));
        assert!(!hold_click_for_flyout(1, WM_LBUTTONUP, RELEASED_AT));
        HELD_CLICK.set(Some(held(None)));
        assert!(!hold_click_for_flyout(2, WM_LBUTTONUP, RELEASED_AT));
        assert!(!hold_click_for_flyout(1, WM_RBUTTONUP, RELEASED_AT));
        assert!(hold_click_for_flyout(1, WM_LBUTTONUP, RELEASED_AT));
        assert_eq!(
            HELD_CLICK.take().and_then(|held| held.released_at),
            Some(RELEASED_AT)
        );
    }
}
