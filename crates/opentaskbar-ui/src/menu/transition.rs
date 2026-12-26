//! Short opacity transition of glass menus (`MicroAnimations`).
//!
//! Only the opacity of the two existing composition trees changes; nothing is painted
//! again. The timer lives for the transition alone. Menus without composition keep
//! opening and closing at once.
#![allow(clippy::borrow_as_ptr, clippy::undocumented_unsafe_blocks)]
use crate::menu::*;
use opentaskbar_design::tokens::cubic_ease_out;
use std::time::Duration;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    HTTRANSPARENT, MA_NOACTIVATEANDEAT, WM_MOUSEACTIVATE, WM_NCHITTEST,
};

const OPEN: Duration = Duration::from_millis(120);
const CLOSE: Duration = Duration::from_millis(90);
const FRAME_MS: u32 = 10;
pub(super) const TIMER_MENU_FADE: usize = 0x4D46;

static TRANSITIONS_ENABLED: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// The one dismissed menu that is still fading out; owns its box.
    static CLOSING_PANE: Cell<*mut MenuPane> = const { Cell::new(std::ptr::null_mut()) };
}

/// Turns the menu transitions on or off; the dock calls it with its own motion gate.
pub fn set_transitions_enabled(enabled: bool) {
    TRANSITIONS_ENABLED.store(enabled, Ordering::Relaxed);
}

fn transitions_enabled() -> bool {
    TRANSITIONS_ENABLED.load(Ordering::Relaxed)
        && opentaskbar_platform::win32_helpers::client_area_animations_enabled()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct MenuFade {
    started: Instant,
    closing: bool,
    /// Opacity the fade starts from, so a menu dismissed while opening does not flash.
    from: f32,
}

impl MenuFade {
    /// Opacity and whether the transition has ended.
    pub(super) fn sample(self, now: Instant) -> (f32, bool) {
        let duration = if self.closing { CLOSE } else { OPEN };
        let elapsed = now.saturating_duration_since(self.started);
        if elapsed >= duration {
            return (if self.closing { 0.0 } else { 1.0 }, true);
        }
        let eased = cubic_ease_out(elapsed.as_secs_f32() / duration.as_secs_f32());
        let target = if self.closing { 0.0 } else { 1.0 };
        (self.from + (target - self.from) * eased, false)
    }
}

impl MenuPane {
    fn apply_fade(&mut self, opacity: f32) {
        if let Some(glass) = &mut self.spatial_glass {
            glass.set_opacity(self.resting_opacity * opacity);
            glass.commit_if_dirty();
        }
        if let Some(foreground) = &mut self.dcomp_fg {
            foreground.set_opacity(opacity);
        }
    }

    fn start_fade(&mut self, closing: bool, from: f32) -> bool {
        // SAFETY: arms a timer of this pane's own live window on its UI thread.
        if unsafe { SetTimer(self.hwnd, TIMER_MENU_FADE, FRAME_MS, None) } == 0 {
            return false;
        }
        self.fade = Some(MenuFade {
            started: Instant::now(),
            closing,
            from,
        });
        self.apply_fade(from);
        true
    }

    /// Starts invisible and fades in. Called before the window is shown; without a timer
    /// the menu simply appears.
    pub(super) fn fade_in(&mut self) {
        if self.spatial_glass.is_some() && self.dcomp_fg.is_some() && transitions_enabled() {
            self.start_fade(false, 0.0);
        }
    }

    pub(super) fn is_closing(&self) -> bool {
        self.fade.is_some_and(|fade| fade.closing)
    }

    /// Advances the fade; `true` once a closing pane can be destroyed.
    fn step_fade(&mut self) -> bool {
        let Some(fade) = self.fade else {
            // SAFETY: stops a timer of this pane's own live window.
            unsafe { KillTimer(self.hwnd, TIMER_MENU_FADE) };
            return false;
        };
        let (opacity, done) = fade.sample(Instant::now());
        self.apply_fade(opacity);
        if done {
            // SAFETY: as above.
            unsafe { KillTimer(self.hwnd, TIMER_MENU_FADE) };
            if !fade.closing {
                self.fade = None;
            }
        }
        done && fade.closing
    }
}

/// Handles `TIMER_MENU_FADE`. A finished closing pane is destroyed here.
pub(super) fn on_fade_timer(pane_ptr: *mut MenuPane) {
    // SAFETY: the window still owns the pane; the borrow ends with the statement.
    if unsafe { (&mut *pane_ptr).step_fade() } {
        // Only `fade_out_and_destroy` starts a closing fade, so this is `CLOSING_PANE`.
        finish_closing_menu();
    }
}

/// Destroys the menu that is still fading out, if any. The next menu calls it, so fades never
/// pile up, and so does the UI thread before it releases its graphics resources.
pub fn finish_closing_menu() {
    let pane = CLOSING_PANE.replace(std::ptr::null_mut());
    if !pane.is_null() {
        // SAFETY: `fade_out_and_destroy` stored the box here, and `replace` takes it out once.
        let mut pane = unsafe { Box::from_raw(pane) };
        destroy_pane(&mut pane);
    }
}

/// Reply of a pane that is only fading out: it takes no input and starts nothing.
pub(super) fn closing_reply(msg: u32) -> Option<LRESULT> {
    match msg {
        WM_NCHITTEST => Some(HTTRANSPARENT as LRESULT),
        WM_MOUSEACTIVATE => Some(MA_NOACTIVATEANDEAT as LRESULT),
        // Its own timer destroys the window together with the pane.
        WM_CLOSE => Some(0),
        _ => None,
    }
}

/// Destroys a dismissed root menu, after a short fade when nothing waits for it.
///
/// The caller continues at once: the pane leaves its session and its own timer finishes
/// the fade. A menu that chose a row or still holds the keyboard closes immediately, so
/// the action and the next key press are never delayed.
pub(super) fn fade_out_and_destroy(mut pane: Box<MenuPane>, selected: bool) {
    // SAFETY: read-only query.
    let holds_keyboard = unsafe { GetForegroundWindow() } == pane.hwnd;
    if selected
        || holds_keyboard
        || pane.spatial_glass.is_none()
        || pane.dcomp_fg.is_none()
        || !transitions_enabled()
    {
        destroy_pane(&mut pane);
        return;
    }
    let from = pane.fade.map_or(1.0, |fade| fade.sample(Instant::now()).0);
    pane.session = std::ptr::null_mut();
    pane.accessible.clear(pane.hwnd);
    if pane.start_fade(true, from) {
        finish_closing_menu();
        CLOSING_PANE.set(Box::into_raw(pane));
    } else {
        destroy_pane(&mut pane);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_fade_in_and_out_within_their_time() {
        let started = Instant::now();
        for (closing, from, target, duration) in [(false, 0.0, 1.0, OPEN), (true, 1.0, 0.0, CLOSE)]
        {
            let fade = MenuFade {
                started,
                closing,
                from,
            };
            assert_eq!(fade.sample(started), (from, false));
            let (middle, done) = fade.sample(started + duration / 2);
            assert!(!done && middle > 0.0 && middle < 1.0);
            assert_eq!(fade.sample(started + duration), (target, true));
            assert_eq!(fade.sample(started + duration * 10), (target, true));
        }
    }

    #[test]
    fn a_menu_dismissed_while_opening_fades_from_where_it_was() {
        let started = Instant::now();
        let fade = MenuFade {
            started,
            closing: true,
            from: 0.4,
        };
        assert_eq!(fade.sample(started).0, 0.4);
        assert!(fade.sample(started + CLOSE / 3).0 < 0.4);
    }

    #[test]
    fn a_fading_menu_lets_clicks_through() {
        assert_eq!(closing_reply(WM_NCHITTEST), Some(HTTRANSPARENT as LRESULT));
        assert_eq!(
            closing_reply(WM_MOUSEACTIVATE),
            Some(MA_NOACTIVATEANDEAT as LRESULT)
        );
        assert_eq!(
            closing_reply(WM_CLOSE),
            Some(0),
            "the timer owns the window"
        );
        assert_eq!(closing_reply(WM_KEYDOWN), None);
    }

    #[test]
    fn finishing_without_a_closing_menu_does_nothing() {
        finish_closing_menu();
        assert!(CLOSING_PANE.get().is_null());
    }

    #[test]
    fn transitions_are_off_until_the_dock_enables_them() {
        assert!(!TRANSITIONS_ENABLED.load(Ordering::Relaxed));
        assert!(!transitions_enabled());
    }
}
