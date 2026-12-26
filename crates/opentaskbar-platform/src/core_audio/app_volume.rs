//! Volume of one dock app, addressed by its windows instead of by name.
//!
//! A session is only touched when its process is proven to belong to the app: it owns one of
//! the windows, or it descends from an owner through processes of the same image (or the
//! embedded web runtime). Anything else, including system sounds and this process, is left
//! alone. When nothing matches, or one process shows windows of several apps and its sound
//! cannot be told apart, nothing changes.

use super::{ComGuard, clamp_unit, for_each_render_session};
use std::collections::HashMap;
use std::mem::size_of;
use windows::Win32::Foundation::S_OK;
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, AudioSessionStateInactive, IAudioSessionControl,
    IAudioSessionControl2, ISimpleAudioVolume,
};
use windows::core::Interface;
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HWND, INVALID_HANDLE_VALUE, LPARAM};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetClassNameW, GetWindowThreadProcessId,
};

/// Longest walk from an audio process to the window owner.
const MAX_HOPS: usize = 8;
/// Image of the embedded web runtime that plays sound for the app hosting it.
const WEB_RUNTIME_IMAGE: &str = "msedgewebview2.exe";
/// Shared frame around packaged apps. Its owner process hosts many apps.
const APP_FRAME_CLASS: &str = "ApplicationFrameWindow";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppVolumeChange {
    /// Signed change in percent points. Raising the volume also unmutes.
    Step(i32),
    ToggleMute,
}

/// A window outside the app whose volume changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OtherWindow {
    pub hwnd: usize,
    pub pid: u32,
    /// Belongs to the same app, only not to the dock icon that was used.
    pub same_app: bool,
}

/// Level of the app after a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppVolume {
    pub percent: u8,
    pub muted: bool,
}

#[derive(Clone, Debug)]
struct Process {
    parent: u32,
    image: String,
    /// Creation time; `None` when the process cannot be queried.
    started: Option<u64>,
}

/// Whether a process behind the app also shows a window of a different app. Its sessions
/// carry the sound of both, so none of them is certainly the app's own.
fn shares_a_process(roots: &[u32], others: &[(u32, bool)]) -> bool {
    others
        .iter()
        .any(|&(pid, same_app)| !same_app && roots.contains(&pid))
}

/// Whether `session` plays for the app that owns `roots`. `foreign` are the owners of other
/// windows: an app started by this one is still its own app.
fn plays_for_app(
    session: u32,
    roots: &[u32],
    foreign: &[u32],
    lookup: impl Fn(u32) -> Option<Process>,
) -> bool {
    if session == 0 {
        return false;
    }
    if roots.contains(&session) {
        return true;
    }
    let mut pid = session;
    let mut images = Vec::new();
    let Some(mut process) = lookup(pid) else {
        return false;
    };
    for _ in 0..MAX_HOPS {
        if foreign.contains(&pid) {
            return false;
        }
        images.push(std::mem::take(&mut process.image));
        pid = process.parent;
        let Some(parent) = (pid != 0).then(|| lookup(pid)).flatten() else {
            return false;
        };
        // A recycled parent id belongs to a process that started later.
        if !matches!((parent.started, process.started), (Some(p), Some(c)) if p <= c) {
            return false;
        }
        if roots.contains(&pid) {
            return images.iter().all(|image| {
                image.eq_ignore_ascii_case(&parent.image)
                    || image.eq_ignore_ascii_case(WEB_RUNTIME_IMAGE)
            });
        }
        process = parent;
    }
    false
}

/// Applies `change` to the sessions of one app, given as `(percent, muted)`.
fn next_level(levels: &[(u8, bool)], change: AppVolumeChange) -> Option<AppVolume> {
    let loudest = levels.iter().map(|&(percent, _)| percent).max()?;
    let muted = levels.iter().all(|&(_, muted)| muted);
    Some(match change {
        AppVolumeChange::Step(step) => AppVolume {
            percent: i32::from(loudest).saturating_add(step).clamp(0, 100) as u8,
            muted: muted && step <= 0,
        },
        AppVolumeChange::ToggleMute => AppVolume {
            percent: loudest,
            muted: !muted,
        },
    })
}

fn window_owner(hwnd: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: the out pointer is a live local; a stale handle returns zero.
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    pid
}

unsafe extern "system" fn collect_owner(hwnd: HWND, state: LPARAM) -> i32 {
    // SAFETY: `window_roots` passes a pointer to its live vector for the synchronous call.
    let owners = unsafe { &mut *(state as *mut Vec<u32>) };
    owners.push(window_owner(hwnd));
    1
}

/// Processes behind one window. The handle must still belong to `pid`. A frame window
/// stands for the packaged app inside it, never for the process that draws every frame.
fn window_roots(hwnd: usize, pid: u32) -> Vec<u32> {
    let window = hwnd as HWND;
    if pid == 0 || window_owner(window) != pid {
        return Vec::new();
    }
    let mut class = [0_u16; 64];
    // SAFETY: the buffer length is passed with the buffer.
    let len = unsafe { GetClassNameW(window, class.as_mut_ptr(), class.len() as i32) };
    let class = String::from_utf16_lossy(&class[..usize::try_from(len).unwrap_or(0)]);
    if class != APP_FRAME_CLASS {
        return vec![pid];
    }
    let mut owners: Vec<u32> = Vec::new();
    // SAFETY: the callback only uses the vector during this synchronous call.
    unsafe { EnumChildWindows(window, Some(collect_owner), &raw mut owners as LPARAM) };
    owners.retain(|&owner| owner != 0 && owner != pid);
    owners
}

fn process_started(pid: u32) -> Option<u64> {
    let mut created = FILETIME::default();
    let mut unused = [FILETIME::default(); 3];
    let [exited, kernel, user] = &mut unused;
    // SAFETY: the handle is owned and closed here; every out pointer is a live local.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let ok = GetProcessTimes(process, &mut created, exited, kernel, user) != 0;
        CloseHandle(process);
        ok.then(|| (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }
}

/// Parent and image of every process, read once per change.
fn process_table() -> HashMap<u32, (u32, String)> {
    let mut table = HashMap::new();
    // SAFETY: the snapshot is owned and closed here; `dwSize` is set as required.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return table;
        }
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..std::mem::zeroed()
        };
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            let len = entry
                .szExeFile
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(entry.szExeFile.len());
            table.insert(
                entry.th32ProcessID,
                (
                    entry.th32ParentProcessID,
                    String::from_utf16_lossy(&entry.szExeFile[..len]),
                ),
            );
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    table
}

/// Volume interface of a live session that plays for the app.
fn app_session_volume(
    control: &IAudioSessionControl,
    matches: &impl Fn(u32) -> bool,
) -> Option<ISimpleAudioVolume> {
    // SAFETY: `control` is a live COM interface; every call only reads from it.
    unsafe {
        let state = control.GetState().ok()?;
        if state != AudioSessionStateActive && state != AudioSessionStateInactive {
            return None;
        }
        let details = control.cast::<IAudioSessionControl2>().ok()?;
        // `S_FALSE` means an ordinary session, so this must compare with `S_OK`.
        if details.IsSystemSoundsSession() == S_OK || !matches(details.GetProcessId().ok()?) {
            return None;
        }
        control.cast::<ISimpleAudioVolume>().ok()
    }
}

/// Changes the volume of the app that owns `windows` (`(hwnd, pid)`) on every active output
/// device. `others` are all other windows, on every monitor and desktop. `None` when the app
/// has no session that is certainly its own; nothing is changed then.
///
/// Blocks on COM and a process snapshot: call it from a worker thread.
pub fn change_app_volume(
    windows: &[(usize, u32)],
    others: &[OtherWindow],
    change: AppVolumeChange,
) -> Option<AppVolume> {
    let roots: Vec<u32> = windows
        .iter()
        .flat_map(|&(hwnd, pid)| window_roots(hwnd, pid))
        .collect();
    if roots.is_empty() {
        return None;
    }
    let others: Vec<(u32, bool)> = others
        .iter()
        .flat_map(|other| {
            window_roots(other.hwnd, other.pid)
                .into_iter()
                .map(|pid| (pid, other.same_app))
        })
        .collect();
    if shares_a_process(&roots, &others) {
        return None;
    }
    let foreign: Vec<u32> = others.into_iter().map(|(pid, _)| pid).collect();
    let table = process_table();
    let lookup = |pid: u32| {
        let (parent, image) = table.get(&pid)?;
        Some(Process {
            parent: *parent,
            image: image.clone(),
            started: process_started(pid),
        })
    };
    let own = std::process::id();
    let matches = |pid: u32| pid != own && plays_for_app(pid, &roots, &foreign, lookup);

    let _com = ComGuard::new();
    let mut sessions = Vec::new();
    for_each_render_session(|control| {
        if let Some(volume) = app_session_volume(control, &matches) {
            // SAFETY: `volume` is a live COM interface.
            let level = unsafe { (volume.GetMasterVolume(), volume.GetMute()) };
            if let (Ok(level), Ok(muted)) = level {
                let percent = (clamp_unit(level) * 100.0).round() as u8;
                sessions.push((volume, (percent, muted.as_bool())));
            }
        }
    });
    let levels: Vec<(u8, bool)> = sessions.iter().map(|&(_, level)| level).collect();
    let next = next_level(&levels, change)?;
    let mut applied = false;
    for (volume, (percent, muted)) in &sessions {
        // SAFETY: `volume` is a live COM interface; the event context may be null.
        unsafe {
            let level_ok = *percent == next.percent
                || matches!(change, AppVolumeChange::ToggleMute)
                || volume
                    .SetMasterVolume(f32::from(next.percent) / 100.0, std::ptr::null())
                    .is_ok();
            let mute_ok =
                *muted == next.muted || volume.SetMute(next.muted, std::ptr::null()).is_ok();
            applied |= level_ok && mute_ok;
        }
    }
    applied.then_some(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: u32 = 10;
    const OTHER_APP: u32 = 20;
    const EXPLORER: u32 = 2;

    fn process(parent: u32, image: &str, started: u64) -> Process {
        Process {
            parent,
            image: image.to_owned(),
            started: Some(started),
        }
    }

    fn matches(session: u32, processes: &[(u32, Process)]) -> bool {
        plays_for_app(session, &[APP], &[OTHER_APP, EXPLORER], |pid| {
            processes
                .iter()
                .find(|(id, _)| *id == pid)
                .map(|(_, process)| process.clone())
        })
    }

    #[test]
    fn a_window_owner_and_its_own_helpers_match() {
        let processes = [
            (EXPLORER, process(1, "shell.exe", 1)),
            (APP, process(EXPLORER, "Player.exe", 5)),
            (11, process(APP, "player.exe", 6)),
            (12, process(11, "player.exe", 7)),
            (13, process(APP, WEB_RUNTIME_IMAGE, 6)),
            (14, process(13, WEB_RUNTIME_IMAGE, 7)),
        ];
        for session in [APP, 11, 12, 13, 14] {
            assert!(matches(session, &processes), "{session}");
        }
    }

    #[test]
    fn other_apps_and_unknown_processes_never_match() {
        let processes = [
            (EXPLORER, process(1, "shell.exe", 1)),
            (APP, process(EXPLORER, "launcher.exe", 5)),
            // Started by the launcher, but a different program.
            (11, process(APP, "game.exe", 6)),
            (12, process(11, "launcher.exe", 7)),
            // Same program with its own window, started by the first instance.
            (OTHER_APP, process(APP, "launcher.exe", 8)),
            (21, process(OTHER_APP, "launcher.exe", 9)),
            // Same name, unrelated instance.
            (30, process(EXPLORER, "launcher.exe", 3)),
        ];
        for session in [0, EXPLORER, 11, 12, OTHER_APP, 21, 30, 999] {
            assert!(!matches(session, &processes), "{session}");
        }
    }

    #[test]
    fn a_process_shared_with_another_app_is_ambiguous() {
        assert!(!shares_a_process(&[APP], &[]));
        assert!(!shares_a_process(&[APP], &[(OTHER_APP, false)]));
        // Another window of the same app, for example on a second monitor.
        assert!(!shares_a_process(&[APP], &[(APP, true)]));
        // A browser process that also shows the window of a web app.
        assert!(shares_a_process(&[APP], &[(APP, true), (APP, false)]));
        assert!(shares_a_process(&[1, APP], &[(APP, false)]));
    }

    #[test]
    fn a_recycled_or_unreadable_parent_is_not_trusted() {
        let mut processes = [
            (APP, process(EXPLORER, "player.exe", 50)),
            (11, process(APP, "player.exe", 6)),
        ];
        assert!(!matches(11, &processes), "the parent id was reused");
        processes[0].1.started = None;
        assert!(!matches(11, &processes));
    }

    #[test]
    fn a_parent_cycle_ends() {
        let processes = [
            (11, process(12, "player.exe", 5)),
            (12, process(11, "player.exe", 5)),
        ];
        assert!(!matches(11, &processes));
    }

    #[test]
    fn steps_follow_the_loudest_session_and_stay_in_range() {
        let level = |levels: &[(u8, bool)], change| next_level(levels, change);
        let step = AppVolumeChange::Step;
        assert_eq!(level(&[], step(5)), None);
        assert_eq!(
            level(&[(40, false), (60, false)], step(5)),
            Some(AppVolume {
                percent: 65,
                muted: false
            })
        );
        assert_eq!(level(&[(98, false)], step(5)).map(|v| v.percent), Some(100));
        assert_eq!(level(&[(3, false)], step(-5)).map(|v| v.percent), Some(0));
        // Only raising the volume brings a muted app back.
        assert_eq!(level(&[(40, true)], step(5)).map(|v| v.muted), Some(false));
        assert_eq!(level(&[(40, true)], step(-5)).map(|v| v.muted), Some(true));
    }

    #[test]
    fn mute_toggles_all_sessions_together() {
        let muted = |levels: &[(u8, bool)]| {
            next_level(levels, AppVolumeChange::ToggleMute).map(|level| level.muted)
        };
        assert_eq!(muted(&[(50, false)]), Some(true));
        assert_eq!(muted(&[(50, true), (50, false)]), Some(true));
        assert_eq!(muted(&[(50, true), (50, true)]), Some(false));
    }

    #[test]
    fn a_stale_window_changes_nothing() {
        assert_eq!(window_roots(0, 1234), [] as [u32; 0]);
        assert_eq!(
            change_app_volume(&[(0, 1234)], &[], AppVolumeChange::ToggleMute),
            None
        );
    }
}
