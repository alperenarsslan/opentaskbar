//! Keeps OpenTaskbar behind the other startup apps at sign-in.
//!
//! Explorer starts the Run entries and the Startup folder one after another, and
//! OpenTaskbar is one of those entries. Taking over the taskbar while Explorer is
//! still working through that list can keep the remaining apps from starting.

use std::collections::HashSet;
use std::mem::size_of;
use std::time::{Duration, Instant};

use opentaskbar_core::log;
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};

/// An Explorer older than this has finished signing in; its launches are clicks.
const SIGN_IN_WINDOW: Duration = Duration::from_secs(300);
/// Explorer's startup list counts as finished once it started nothing for this long.
const QUIET_PERIOD: Duration = Duration::from_secs(10);
/// Upper bound, so an Explorer that keeps starting apps cannot hold the dock back.
const MAX_WAIT: Duration = Duration::from_secs(60);
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Tracks when Explorer last started an app.
#[derive(Default)]
struct StartupQueue {
    seen: HashSet<u32>,
    last_start: Duration,
}

impl StartupQueue {
    /// Records Explorer's current child processes; `true` once the dock may start.
    fn is_finished(&mut self, elapsed: Duration, children: &[u32]) -> bool {
        for &pid in children {
            if self.seen.insert(pid) {
                self.last_start = elapsed;
            }
        }
        elapsed >= MAX_WAIT || elapsed.saturating_sub(self.last_start) >= QUIET_PERIOD
    }
}

/// Whether Explorer started this process while the user was signing in.
fn is_sign_in_launch(own_pid: u32, children: &[u32], explorer_age: Option<Duration>) -> bool {
    children.contains(&own_pid) && explorer_age.is_some_and(|age| age < SIGN_IN_WINDOW)
}

/// Waits until Explorer finished starting the user's other startup apps. Returns at
/// once unless Explorer started this process at sign-in.
pub fn wait_for_startup_apps() {
    let Some(explorer) = shell_process_id() else {
        return;
    };
    let children = child_processes(explorer);
    if !is_sign_in_launch(std::process::id(), &children, process_age(explorer)) {
        return;
    }
    let start = Instant::now();
    let mut queue = StartupQueue::default();
    queue.is_finished(Duration::ZERO, &children);
    loop {
        std::thread::sleep(POLL_INTERVAL);
        if queue.is_finished(start.elapsed(), &child_processes(explorer)) {
            break;
        }
    }
    log::info(format!(
        "Sign-in: waited {} ms for Explorer's startup apps ({} started).",
        start.elapsed().as_millis(),
        // Without this process.
        queue.seen.len().saturating_sub(1)
    ));
}

/// The Explorer process that owns the desktop.
fn shell_process_id() -> Option<u32> {
    let mut pid = 0;
    // SAFETY: a null shell window leaves pid at zero; pid is a writable output.
    unsafe { GetWindowThreadProcessId(GetShellWindow(), &raw mut pid) };
    (pid != 0).then_some(pid)
}

/// Running processes started by `parent`; empty when no snapshot could be taken.
fn child_processes(parent: u32) -> Vec<u32> {
    let mut children = Vec::new();
    // SAFETY: the snapshot handle is closed below and `entry` has `dwSize` set before
    // each call that fills it.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return children;
        }
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snapshot, &raw mut entry) != 0;
        while more {
            if entry.th32ParentProcessID == parent {
                children.push(entry.th32ProcessID);
            }
            more = Process32NextW(snapshot, &raw mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    children
}

fn process_age(pid: u32) -> Option<Duration> {
    let ticks =
        |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    let [mut created, mut exited, mut kernel, mut user, mut now] = [FILETIME::default(); 5];
    // SAFETY: the process handle is closed before returning and every time is a
    // writable output.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let ok = GetProcessTimes(
            process,
            &raw mut created,
            &raw mut exited,
            &raw mut kernel,
            &raw mut user,
        ) != 0;
        CloseHandle(process);
        if !ok {
            return None;
        }
        GetSystemTimeAsFileTime(&raw mut now);
    }
    // FILETIME counts 100 ns ticks.
    Some(Duration::from_micros(
        ticks(now).saturating_sub(ticks(created)) / 10,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

    const fn secs(value: u64) -> Duration {
        Duration::from_secs(value)
    }

    #[test]
    fn dock_starts_only_after_explorer_stopped_starting_apps() {
        let mut queue = StartupQueue::default();
        assert!(!queue.is_finished(secs(0), &[1, 2]));
        assert!(!queue.is_finished(secs(9), &[1, 2]));
        // Another startup app begins the quiet period again.
        assert!(!queue.is_finished(secs(9), &[1, 2, 3]));
        assert!(!queue.is_finished(secs(18), &[1, 2, 3]));
        // An app that exits, or a failed snapshot, is not a new start.
        assert!(queue.is_finished(secs(19), &[]));
    }

    #[test]
    fn endless_starts_cannot_hold_the_dock_back() {
        let mut queue = StartupQueue::default();
        for second in 0..60 {
            assert!(!queue.is_finished(secs(u64::from(second)), &[second]));
        }
        assert!(queue.is_finished(MAX_WAIT, &[60]));
    }

    #[test]
    fn only_a_launch_by_a_new_explorer_waits() {
        assert!(is_sign_in_launch(7, &[5, 7], Some(secs(30))));
        // Started by hand long after sign-in, or by another program.
        assert!(!is_sign_in_launch(7, &[5, 7], Some(SIGN_IN_WINDOW)));
        assert!(!is_sign_in_launch(7, &[5], Some(secs(30))));
        assert!(!is_sign_in_launch(7, &[5, 7], None));
    }

    #[test]
    fn process_queries_see_the_live_system() {
        assert!(process_age(std::process::id()).is_some_and(|age| age < secs(3600)));
        // Suspended, so it cannot exit before the snapshot.
        let mut child = std::process::Command::new(std::env::current_exe().expect("test path"))
            .creation_flags(CREATE_SUSPENDED)
            .spawn()
            .expect("the test program starts");
        let listed = child_processes(std::process::id()).contains(&child.id());
        child.kill().expect("the child is running");
        child.wait().expect("the child exits");
        assert!(listed);
    }
}
