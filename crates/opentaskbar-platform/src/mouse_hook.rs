//! Low-level mouse hooks on a thread of their own.
//!
//! The system runs a low-level mouse hook on the thread that installed it and
//! holds every mouse event of the desktop until that thread answers. On a UI
//! thread one slow paint, file or COM call freezes the pointer in all apps.
use std::io;
use std::ptr::{null, null_mut};
use std::sync::mpsc;
use std::thread;

use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, HHOOK, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW,
    SetWindowsHookExW, UnhookWindowsHookEx, WH_MOUSE_LL, WM_QUIT, WM_USER,
};

/// Hook callback. It must only read the event and post messages.
pub type MouseHookProc = unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT;

/// An installed low-level mouse hook. Dropping it removes the hook without
/// waiting for the hook thread.
#[derive(Debug)]
pub struct MouseHook {
    thread_id: u32,
}

impl MouseHook {
    /// Installs `callback` on a new thread called `name`.
    ///
    /// # Errors
    /// Returns the system error if the thread or the hook cannot be created.
    pub fn start(name: &str, callback: MouseHookProc) -> io::Result<Self> {
        Self::run(name, move || Installed::new(callback))
    }

    /// Runs `install` on the new thread and keeps its guard alive there, next
    /// to the message loop that a low-level hook needs.
    fn run<G>(
        name: &str,
        install: impl FnOnce() -> io::Result<G> + Send + 'static,
    ) -> io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                // SAFETY: an all-zero MSG is a valid output buffer.
                let mut msg: MSG = unsafe { std::mem::zeroed() };
                // SAFETY: creates this thread's queue before its id is published,
                // so the WM_QUIT of `drop` can never be lost.
                unsafe {
                    PeekMessageW(&raw mut msg, null_mut(), WM_USER, WM_USER, PM_NOREMOVE);
                }
                let _guard = match install() {
                    Ok(guard) => guard,
                    Err(error) => {
                        let _ = sender.send(Err(error));
                        return;
                    }
                };
                // SAFETY: reads the id of the current thread.
                let _ = sender.send(Ok(unsafe { GetCurrentThreadId() }));
                // SAFETY: the message loop of this thread; `msg` outlives it.
                unsafe {
                    while GetMessageW(&raw mut msg, null_mut(), 0, 0) > 0 {
                        DispatchMessageW(&raw const msg);
                    }
                }
            })?;
        let thread_id = receiver.recv().map_err(io::Error::other)??;
        Ok(Self { thread_id })
    }
}

impl Drop for MouseHook {
    fn drop(&mut self) {
        // SAFETY: the thread owns a message queue and only ends on this message.
        if unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) } == 0 {
            opentaskbar_core::log::warn(format!(
                "Could not stop a mouse hook thread: {}",
                io::Error::last_os_error()
            ));
        }
    }
}

struct Installed(HHOOK);

impl Installed {
    fn new(callback: MouseHookProc) -> io::Result<Self> {
        // SAFETY: the callback is a static function of this module, and the
        // calling thread runs a message loop until the hook is removed.
        let hook =
            unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(callback), GetModuleHandleW(null()), 0) };
        if hook.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(hook))
    }
}

impl Drop for Installed {
    fn drop(&mut self) {
        // SAFETY: this guard is the only owner of the hook.
        if unsafe { UnhookWindowsHookEx(self.0) } == 0 {
            opentaskbar_core::log::warn(format!(
                "Could not remove a mouse hook: {}",
                io::Error::last_os_error()
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread::ThreadId;
    use std::time::Duration;

    struct Guard(mpsc::Sender<ThreadId>);

    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = self.0.send(thread::current().id());
        }
    }

    #[test]
    fn the_hook_lives_on_its_own_thread_until_the_owner_drops_it() {
        let (installed, installs) = mpsc::channel();
        let (removed, removals) = mpsc::channel();
        let hook = MouseHook::run("mouse-hook-test", move || {
            let _ = installed.send(thread::current().id());
            Ok(Guard(removed))
        })
        .unwrap();
        let hook_thread = installs.recv().unwrap();
        assert_ne!(hook_thread, thread::current().id());
        // This thread pumps no messages at all, like a stalled UI thread, and
        // the hook must stay installed meanwhile.
        assert!(removals.recv_timeout(Duration::from_millis(50)).is_err());
        drop(hook);
        assert_eq!(
            removals.recv_timeout(Duration::from_secs(10)).unwrap(),
            hook_thread
        );
    }

    #[test]
    fn a_refused_hook_reports_its_error() {
        let error = MouseHook::run("mouse-hook-test", || {
            Err::<Guard, _>(io::Error::from_raw_os_error(5))
        })
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(5));
    }
}
