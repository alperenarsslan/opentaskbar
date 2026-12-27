//! Reads and clears the Windows notification center for the dock's own notification panel.
//!
//! Toast texts stay in this process: they are only handed to the open panel, never logged or
//! stored. Every `list`/`remove`/`clear` call is cross-process WinRT work, so callers run them
//! off the UI thread; [`state`] is a cheap kernel query that may run on it.

use windows::UI::Notifications::Management::{
    UserNotificationListener, UserNotificationListenerAccessStatus,
};
use windows::UI::Notifications::NotificationKinds;
use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

use crate::com::ComApartment;
use crate::notification_listener::read_toast;
use crate::win32_helpers::wide;

/// Newest toasts the panel lists.
pub const MAX_LISTED: usize = 12;

/// Windows Notification Facility state names, as published by Explorer. They are undocumented:
/// a build without them simply reports no count and no quiet hours.
const WNF_UNREAD_COUNT: u64 = 0x0D83_063E_A3BC_1035;
const WNF_QUIET_HOURS_PROFILE: u64 = 0x0D83_063E_A3BF_1C75;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NotificationCenterState {
    /// `None` when Windows does not publish the count.
    pub unread: Option<u32>,
    /// Focus Assist ("Do not disturb" on Windows 11) is holding toasts back.
    pub do_not_disturb: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CenterNotification {
    pub id: u32,
    /// Application User Model ID, the `shell:AppsFolder` name of the sender.
    pub app_id: String,
    pub app_name: String,
    pub title: String,
    pub body: String,
    pub timestamp_unix: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationList {
    /// Newest first, at most [`MAX_LISTED`].
    pub newest: Vec<CenterNotification>,
    /// Older ones are left to the Windows notification center.
    pub has_more: bool,
}

/// Windows refused to hand the notifications out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotificationsUnavailable;

impl From<windows::core::Error> for NotificationsUnavailable {
    fn from(error: windows::core::Error) -> Self {
        opentaskbar_core::log::warn(format!(
            "Notification center request failed: 0x{:08X}",
            error.code().0
        ));
        Self
    }
}

pub fn state() -> NotificationCenterState {
    NotificationCenterState {
        unread: query_wnf(WNF_UNREAD_COUNT),
        do_not_disturb: query_wnf(WNF_QUIET_HOURS_PROFILE).is_some_and(|profile| profile != 0),
    }
}

fn query_wnf(name: u64) -> Option<u32> {
    type NtQueryWnfStateData = unsafe extern "system" fn(
        *const u64,
        *const core::ffi::c_void,
        *const core::ffi::c_void,
        *mut u32,
        *mut u32,
        *mut u32,
    ) -> i32;
    static QUERY: std::sync::OnceLock<Option<NtQueryWnfStateData>> = std::sync::OnceLock::new();
    let query = (*QUERY.get_or_init(|| {
        let module = wide("ntdll.dll");
        // SAFETY: `module` is NUL-terminated and ntdll stays loaded for the process lifetime.
        // The transmuted signature matches the export's six pointer parameters.
        unsafe {
            let handle = GetModuleHandleW(module.as_ptr());
            if handle.is_null() {
                return None;
            }
            GetProcAddress(handle, c"NtQueryWnfStateData".as_ptr().cast()).map(|address| {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, NtQueryWnfStateData>(
                    address,
                )
            })
        }
    }))?;
    let (mut stamp, mut value) = (0_u32, 0_u32);
    let mut size = size_of::<u32>() as u32;
    // SAFETY: every pointer refers to a live local and `size` is the size of `value`.
    let status = unsafe {
        query(
            &raw const name,
            std::ptr::null(),
            std::ptr::null(),
            &raw mut stamp,
            &raw mut value,
            &raw mut size,
        )
    };
    wnf_value(status, size, value)
}

/// A state nobody published yet succeeds with zero bytes, which is not the same as zero.
fn wnf_value(status: i32, size: u32, value: u32) -> Option<u32> {
    (status >= 0 && size == size_of::<u32>() as u32).then_some(value)
}

fn with_listener<T>(
    action: impl FnOnce(&UserNotificationListener) -> windows::core::Result<T>,
) -> Result<T, NotificationsUnavailable> {
    let _apartment = ComApartment::mta().ok_or(NotificationsUnavailable)?;
    let listener = UserNotificationListener::Current()?;
    let mut access = listener.GetAccessStatus()?;
    if access == UserNotificationListenerAccessStatus::Unspecified {
        access = listener.RequestAccessAsync()?.join()?;
    }
    if access != UserNotificationListenerAccessStatus::Allowed {
        return Err(NotificationsUnavailable);
    }
    Ok(action(&listener)?)
}

/// The newest [`MAX_LISTED`] toasts, newest first. Blocks; call it off the UI thread.
pub fn list() -> Result<NotificationList, NotificationsUnavailable> {
    with_listener(|listener| {
        let toasts = listener
            .GetNotificationsAsync(NotificationKinds::Toast)?
            .join()?;
        let mut entries = Vec::new();
        for item in toasts {
            let Some(toast) = read_toast(&item) else {
                continue;
            };
            entries.push(CenterNotification {
                id: item.Id()?,
                app_id: item
                    .AppInfo()
                    .and_then(|info| info.AppUserModelId())
                    .map(|id| id.to_string_lossy())
                    .unwrap_or_default(),
                app_name: toast.app_name,
                title: toast.title,
                body: toast.body,
                timestamp_unix: toast.timestamp_unix,
            });
        }
        Ok(newest_first(entries))
    })
}

fn newest_first(mut entries: Vec<CenterNotification>) -> NotificationList {
    entries.sort_by_key(|entry| std::cmp::Reverse((entry.timestamp_unix, entry.id)));
    let has_more = entries.len() > MAX_LISTED;
    entries.truncate(MAX_LISTED);
    NotificationList {
        newest: entries,
        has_more,
    }
}

/// Removes one toast from the notification center. Blocks; call it off the UI thread.
pub fn remove(id: u32) -> Result<(), NotificationsUnavailable> {
    with_listener(|listener| listener.RemoveNotification(id))
}

/// Removes every toast from the notification center. Blocks; call it off the UI thread.
///
/// `ClearNotifications` fails with `ERROR_NOT_FOUND` for callers without package identity, so
/// the toasts go one by one.
pub fn clear() -> Result<(), NotificationsUnavailable> {
    with_listener(|listener| {
        let toasts = listener
            .GetNotificationsAsync(NotificationKinds::Toast)?
            .join()?;
        remove_each(toasts, |toast| listener.RemoveNotification(toast.Id()?))
    })
}

/// Tries every item, so one stuck toast does not keep the others; returns the first failure.
fn remove_each<T, E>(
    items: impl IntoIterator<Item = T>,
    mut remove: impl FnMut(T) -> Result<(), E>,
) -> Result<(), E> {
    items.into_iter().map(&mut remove).fold(Ok(()), Result::and)
}

/// Local wall-clock time of a Unix timestamp, or `None` outside the range Windows converts.
pub fn local_time(timestamp_unix: u64) -> Option<SYSTEMTIME> {
    const UNIX_TO_FILETIME_SECS: u64 = 11_644_473_600;
    let ticks = timestamp_unix
        .checked_add(UNIX_TO_FILETIME_SECS)?
        .checked_mul(10_000_000)?;
    let file_time = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: all pointers refer to live locals; a null time zone means the current one.
    let converted = unsafe {
        FileTimeToSystemTime(&raw const file_time, &raw mut utc) != 0
            && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &raw const utc, &raw mut local)
                != 0
    };
    converted.then_some(local)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_published_value_counts_as_a_state() {
        assert_eq!(wnf_value(0, 4, 7), Some(7));
        assert_eq!(wnf_value(0, 4, 0), Some(0));
        // Never published, truncated and refused.
        assert_eq!(wnf_value(0, 0, 0), None);
        assert_eq!(wnf_value(0xC000_0023_u32 as i32, 8, 0), None);
    }

    #[test]
    fn the_list_is_newest_first_and_bounded() {
        let entry = |id: u32, timestamp_unix: u64| CenterNotification {
            id,
            app_id: String::new(),
            app_name: String::new(),
            title: String::new(),
            body: String::new(),
            timestamp_unix,
        };
        let sorted = newest_first(vec![entry(1, 10), entry(2, 30), entry(3, 10)]);
        assert_eq!(
            sorted
                .newest
                .iter()
                .map(|entry| entry.id)
                .collect::<Vec<_>>(),
            [2, 3, 1]
        );
        assert!(!sorted.has_more);
        let many = (0..100).map(|id| entry(id, u64::from(id))).collect();
        let bounded = newest_first(many);
        assert_eq!(bounded.newest.len(), MAX_LISTED);
        assert_eq!(bounded.newest[0].id, 99);
        assert!(bounded.has_more);
    }

    #[test]
    fn one_stuck_toast_does_not_keep_the_others() {
        let mut tried = Vec::new();
        let result = remove_each([1, 2, 3, 4], |id| {
            tried.push(id);
            if id % 2 == 0 { Err(id) } else { Ok(()) }
        });
        assert_eq!(tried, [1, 2, 3, 4]);
        assert_eq!(result, Err(2));
        assert_eq!(remove_each([1, 3], |_| Ok::<(), u32>(())), Ok(()));
    }

    #[test]
    fn local_time_rejects_what_windows_cannot_convert() {
        assert!(local_time(1_734_652_800).is_some_and(|time| time.wYear == 2024));
        assert!(local_time(u64::MAX).is_none());
    }
}
