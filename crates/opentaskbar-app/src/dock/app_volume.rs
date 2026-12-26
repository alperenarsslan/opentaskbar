//! Volume of the app under a dock icon (`AppVolumeControl`).
//!
//! Ctrl + wheel changes it and Ctrl + middle click mutes it; with the keyboard focus on an
//! icon, Ctrl + Up / Down and Ctrl + M do the same. The plain gestures are untouched. Audio
//! calls run on a worker that exists only while requests are pending, and the answer shows
//! in the icon's tooltip.

use crate::dock::worker_queue::IdleExitQueue;
use crate::dock::*;
use opentaskbar_platform::core_audio::{
    AppVolume, AppVolumeChange, OtherWindow, change_app_volume,
};
use std::sync::{Mutex, PoisonError};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};

/// Volume change of one wheel notch or key press (percent points).
const STEP_PERCENT: i32 = 5;
const WHEEL_NOTCH: i32 = 120;
const VK_M: u16 = 0x4D;
/// How long the level stays in the tooltip after the last change.
const TIP_MS: u32 = 1500;
/// An answer older than this no longer belongs to what the user is doing.
const ANSWER_TTL: Duration = Duration::from_millis(1500);

#[derive(Debug)]
struct Request {
    hwnd: usize,
    key: String,
    windows: Vec<(usize, u32)>,
    others: Vec<OtherWindow>,
    change: AppVolumeChange,
    asked: Instant,
}

impl Request {
    /// Folds a later step for the same icon into this pending one.
    fn absorb(&mut self, later: &Self) -> bool {
        let (AppVolumeChange::Step(step), AppVolumeChange::Step(more)) =
            (&mut self.change, later.change)
        else {
            return false;
        };
        if self.hwnd != later.hwnd || self.key != later.key || self.windows != later.windows {
            return false;
        }
        *step = step.saturating_add(more);
        self.others.clone_from(&later.others);
        self.asked = later.asked;
        true
    }
}

struct Answer {
    hwnd: usize,
    key: String,
    level: Option<AppVolume>,
    asked: Instant,
}

static REQUESTS: IdleExitQueue<Request> = IdleExitQueue::new();
static ANSWERS: Mutex<Vec<Answer>> = Mutex::new(Vec::new());

fn worker_main() {
    while let Some(request) = REQUESTS.next_or_retire() {
        // A panic must not strand the queue, which would keep waiting for this worker.
        let level = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            change_app_volume(&request.windows, &request.others, request.change)
        }))
        .ok()
        .flatten();
        let hwnd = request.hwnd;
        let mut answers = ANSWERS.lock().unwrap_or_else(PoisonError::into_inner);
        // A dock that closed meanwhile never collects its answers.
        answers.retain(|answer| answer.asked.elapsed() < ANSWER_TTL);
        answers.push(Answer {
            hwnd,
            key: request.key,
            level,
            asked: request.asked,
        });
        drop(answers);
        // SAFETY: posting a wake-up message carries no pointers.
        unsafe {
            PostMessageW(hwnd as HWND, WM_APP_APP_VOLUME, 0, 0);
        }
    }
}

/// Newest answer for one dock. Every other answer of that dock is dropped.
fn take_answer(answers: &mut Vec<Answer>, hwnd: usize) -> Option<Answer> {
    let mut newest = None;
    let mut index = 0;
    while index < answers.len() {
        if answers[index].hwnd == hwnd {
            newest = Some(answers.remove(index));
        } else {
            index += 1;
        }
    }
    newest
}

/// Whole percent points of a wheel movement. Fine wheels report parts of a notch; the rest
/// is carried to the next event and dropped when the direction or the icon changes.
fn wheel_percent(carry: &mut i32, delta: i32) -> i32 {
    if carry.signum() != delta.signum() {
        *carry = 0;
    }
    let units = *carry + delta * STEP_PERCENT;
    *carry = units % WHEEL_NOTCH;
    units / WHEEL_NOTCH
}

/// Change asked by a key pressed together with Ctrl.
const fn key_change(vk: u16) -> Option<AppVolumeChange> {
    match vk {
        VK_UP => Some(AppVolumeChange::Step(STEP_PERCENT)),
        VK_DOWN => Some(AppVolumeChange::Step(-STEP_PERCENT)),
        VK_M => Some(AppVolumeChange::ToggleMute),
        _ => None,
    }
}

/// A held key keeps stepping the volume but mutes only once: the key repeat would flip the
/// sound on and off and queue a session scan for every flip.
const fn acts_on_press(change: AppVolumeChange, repeated: bool) -> bool {
    !repeated || matches!(change, AppVolumeChange::Step(_))
}

fn tip_text(label: &str, level: Option<AppVolume>) -> String {
    let state = match level {
        None => loc::t(loc::Key::AppVolumeUnavailable).to_owned(),
        Some(AppVolume { muted: true, .. }) => loc::t(loc::Key::AudioMuted).to_owned(),
        Some(AppVolume { percent, .. }) => loc::t(loc::Key::Percent.arg(&percent.to_string())),
    };
    format!("{label}: {state}")
}

/// Tooltip that shows the level, and the pending part of a wheel notch.
#[derive(Debug, Default)]
pub(crate) struct AppVolumeState {
    tip: Option<(String, String)>,
    carry: i32,
    carry_key: String,
}

impl AppVolumeState {
    /// Text of the level tooltip while it belongs to the slot `key`.
    pub(crate) fn tip_for(&self, key: &str) -> Option<&str> {
        let (tip_key, text) = self.tip.as_ref()?;
        (tip_key == key).then_some(text.as_str())
    }

    /// Slot index and text of the level tooltip.
    pub(crate) fn tip_in(&self, slots: &[DockSlot]) -> Option<(usize, &str)> {
        let (key, text) = self.tip.as_ref()?;
        let idx = slots.iter().position(|slot| slot.key == *key)?;
        Some((idx, text))
    }
}

impl DockState {
    /// Whether a pointer gesture made now means the app volume. The wheel arrives through a
    /// hook while another app has the keyboard, so the physical key state is read.
    pub(crate) fn app_volume_modifier(&self) -> bool {
        // SAFETY: `GetAsyncKeyState` has no pointer arguments.
        self.settings.app_volume_control && unsafe { GetAsyncKeyState(i32::from(VK_CONTROL)) } < 0
    }

    /// Ctrl + wheel over an app icon. `false` leaves the event to the normal handling.
    pub(crate) fn handle_app_volume_wheel(&mut self, mx: f32, my: f32, delta: i16) -> bool {
        if !self.app_volume_modifier() {
            return false;
        }
        let Some(idx) = self.app_slot_at(mx, my) else {
            return false;
        };
        let key = &self.slots[idx].key;
        if self.app_volume.carry_key != *key {
            self.app_volume.carry_key.clone_from(key);
            self.app_volume.carry = 0;
        }
        let step = wheel_percent(&mut self.app_volume.carry, i32::from(delta));
        if step != 0 {
            self.request_app_volume(idx, AppVolumeChange::Step(step));
        }
        true
    }

    /// Ctrl + key on the focused app icon. `false` leaves the key to the navigation.
    pub(crate) fn handle_app_volume_key(&mut self, vk: u16, repeated: bool) -> bool {
        let Some(change) = key_change(vk) else {
            return false;
        };
        if !self.settings.app_volume_control || !win32::is_ctrl_down() {
            return false;
        }
        let Some(layout::ContentItem::App(idx)) =
            self.current_keyboard_focus_cell().map(|cell| cell.item)
        else {
            return false;
        };
        if acts_on_press(change, repeated) {
            self.request_app_volume(idx, change);
        }
        true
    }

    pub(crate) fn request_app_volume(&mut self, idx: usize, change: AppVolumeChange) {
        self.hide_preview_now();
        let Some(slot) = self.slots.get(idx) else {
            return;
        };
        if !slot_has_one_app(slot) {
            let key = slot.key.clone();
            self.show_app_volume_tip(&key, None);
            return;
        }
        let windows: Vec<(usize, u32)> = slot
            .windows
            .iter()
            .map(|window| (window.hwnd, window.pid))
            .collect();
        // The unfiltered inventory: a window on another monitor or desktop may share the process.
        let others = other_windows(
            &self.window_inventory,
            &windows,
            layout::aggregate_by_executable_path(&self.settings),
        );
        let request = Request {
            hwnd: self.hwnd,
            key: slot.key.clone(),
            windows,
            others,
            change,
            asked: Instant::now(),
        };
        if !REQUESTS.push_or_merge(request, Request::absorb) {
            return;
        }
        let started = std::thread::Builder::new()
            .name("dock-app-volume".into())
            .spawn(worker_main);
        if let Err(error) = started {
            drop(REQUESTS.abort_start());
            opentaskbar_core::log::warn(format!("App volume worker could not start: {error}"));
        }
    }

    /// `WM_APP_APP_VOLUME`: shows the newest answer unless it came too late.
    pub(crate) fn handle_app_volume_answer(&mut self) {
        let answer = take_answer(
            &mut ANSWERS.lock().unwrap_or_else(PoisonError::into_inner),
            self.hwnd,
        );
        if let Some(answer) = answer.filter(|answer| answer.asked.elapsed() < ANSWER_TTL) {
            self.show_app_volume_tip(&answer.key, answer.level);
        }
    }

    fn show_app_volume_tip(&mut self, key: &str, level: Option<AppVolume>) {
        let Some(slot) = self.slots.iter().find(|slot| slot.key == key) else {
            return;
        };
        let text = tip_text(&slot.label, level);
        // SAFETY: arms this dock's own one-shot timer on its UI thread.
        if unsafe { SetTimer(self.hwnd as HWND, TIMER_APP_VOLUME_TIP, TIP_MS, None) } == 0 {
            return;
        }
        self.app_volume.tip = Some((key.to_owned(), text));
        self.wake_visuals();
    }

    /// `TIMER_APP_VOLUME_TIP`: the normal tooltip takes over again.
    pub(crate) fn clear_app_volume_tip(&mut self) {
        // SAFETY: stops this dock's own timer.
        unsafe {
            let _ = KillTimer(self.hwnd as HWND, TIMER_APP_VOLUME_TIP);
        }
        if self.app_volume.tip.take().is_some() {
            self.wake_visuals();
        }
    }
}

/// Every window outside `windows`, marked by whether it is grouped as the same app.
fn other_windows(
    inventory: &[RunningWindow],
    windows: &[(usize, u32)],
    aggregate_by_exe: bool,
) -> Vec<OtherWindow> {
    let (own, others): (Vec<_>, Vec<_>) = inventory
        .iter()
        .partition(|window| windows.iter().any(|&(hwnd, _)| hwnd == window.hwnd));
    let own_keys: Vec<String> = own
        .into_iter()
        .map(|window| running_group_key(window, aggregate_by_exe))
        .collect();
    others
        .into_iter()
        .map(|window| OtherWindow {
            hwnd: window.hwnd,
            pid: window.pid,
            same_app: own_keys.contains(&running_group_key(window, aggregate_by_exe)),
        })
        .collect()
}

/// A folder of several apps has no single volume, and a closed app has none at all.
fn slot_has_one_app(slot: &DockSlot) -> bool {
    slot.group_index.is_none() && !slot.windows.is_empty() && !slot.is_exiting()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(key: &str, change: AppVolumeChange) -> Request {
        Request {
            hwnd: 1,
            key: key.to_owned(),
            windows: vec![(7, 8)],
            others: Vec::new(),
            change,
            asked: Instant::now(),
        }
    }

    #[test]
    fn wheel_notches_become_steps_and_fine_wheels_add_up() {
        let mut carry = 0;
        assert_eq!(wheel_percent(&mut carry, 120), 5);
        assert_eq!(wheel_percent(&mut carry, -240), -10);
        assert_eq!(carry, 0);
        let total: i32 = (0..8).map(|_| wheel_percent(&mut carry, 15)).sum();
        assert_eq!((total, carry), (5, 0));
        // Turning back never pays for the unfinished part of the other direction.
        assert_eq!(wheel_percent(&mut carry, 23), 0);
        assert_eq!(wheel_percent(&mut carry, -24), -1);
    }

    #[test]
    fn only_three_keys_are_taken() {
        assert_eq!(key_change(VK_UP), Some(AppVolumeChange::Step(5)));
        assert_eq!(key_change(VK_DOWN), Some(AppVolumeChange::Step(-5)));
        assert_eq!(key_change(VK_M), Some(AppVolumeChange::ToggleMute));
        for vk in [VK_LEFT, VK_RIGHT, VK_TAB, VK_RETURN, VK_SPACE, VK_ESCAPE] {
            assert_eq!(key_change(vk), None);
        }
    }

    #[test]
    fn a_held_key_steps_on_but_mutes_once() {
        for change in [AppVolumeChange::Step(5), AppVolumeChange::ToggleMute] {
            assert!(acts_on_press(change, false));
        }
        assert!(acts_on_press(AppVolumeChange::Step(-5), true));
        assert!(!acts_on_press(AppVolumeChange::ToggleMute, true));
    }

    #[test]
    fn pending_steps_of_one_app_merge_but_nothing_else_does() {
        let mut pending = request("a", AppVolumeChange::Step(5));
        assert!(pending.absorb(&request("a", AppVolumeChange::Step(-15))));
        assert_eq!(pending.change, AppVolumeChange::Step(-10));
        assert!(!pending.absorb(&request("b", AppVolumeChange::Step(5))));
        assert!(!pending.absorb(&request("a", AppVolumeChange::ToggleMute)));
        let mut mute = request("a", AppVolumeChange::ToggleMute);
        assert!(!mute.absorb(&request("a", AppVolumeChange::Step(5))));
        assert_eq!(pending.change, AppVolumeChange::Step(-10));
    }

    #[test]
    fn windows_outside_the_icon_know_whether_they_are_the_same_app() {
        let window = |hwnd, aumid: &str| RunningWindow {
            hwnd,
            pid: 8,
            title: "".into(),
            exe_path: r"C:\Apps\browser.exe".into(),
            aumid: aumid.into(),
            is_foreground: false,
        };
        // One browser process: two browser windows and the window of a web app.
        let inventory = [
            window(7, "Browser"),
            window(8, "Browser"),
            window(9, "Browser._crx_player"),
        ];
        let others: Vec<(usize, bool)> = other_windows(&inventory, &[(7, 8)], false)
            .iter()
            .map(|other| (other.hwnd, other.same_app))
            .collect();
        assert_eq!(others, [(8, true), (9, false)]);
    }

    #[test]
    fn a_dock_takes_only_its_own_newest_answer() {
        let answer = |hwnd, key: &str| Answer {
            hwnd,
            key: key.to_owned(),
            level: None,
            asked: Instant::now(),
        };
        let mut answers = vec![answer(1, "old"), answer(2, "other"), answer(1, "new")];
        assert_eq!(
            take_answer(&mut answers, 1).map(|answer| answer.key),
            Some("new".to_owned())
        );
        assert_eq!(answers.len(), 1);
        assert!(take_answer(&mut answers, 1).is_none());
    }

    #[test]
    fn only_the_changed_icon_announces_its_level() {
        let state = AppVolumeState {
            tip: Some(("a".to_owned(), "Player: 45%".to_owned())),
            ..AppVolumeState::default()
        };
        assert_eq!(state.tip_for("a"), Some("Player: 45%"));
        assert_eq!(state.tip_for("b"), None);
        assert_eq!(AppVolumeState::default().tip_for("a"), None);
    }

    #[test]
    fn the_tooltip_names_the_app_and_its_state() {
        let level = |percent, muted| Some(AppVolume { percent, muted });
        let texts = [
            tip_text("Player", level(45, false)),
            tip_text("Player", level(45, true)),
            tip_text("Player", None),
        ];
        assert!(texts.iter().all(|text| text.starts_with("Player")));
        assert!(texts[0].contains("45") && !texts[1].contains("45"));
        assert_ne!(texts[1], texts[2]);
    }
}
