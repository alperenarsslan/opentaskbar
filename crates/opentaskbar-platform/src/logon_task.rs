//! Removal of the per-user logon task older versions registered, plus the
//! Task Scheduler helpers the network monitor setup shares.
//!
//! A logon-triggered launch started the dock before Explorer had finished its
//! own startup. Taking over the taskbar at that point stopped Explorer from
//! starting the user's `Run` and Startup folder apps, so the Run key is now the
//! only startup registration and any leftover task is deleted.

use opentaskbar_core::log;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::TaskScheduler::{
    ITaskFolder, ITaskService, TASK_CREATE_OR_UPDATE, TASK_LOGON_INTERACTIVE_TOKEN, TaskScheduler,
};
use windows::core::{BSTR, HRESULT, Interface};

use super::com::ComApartment;

/// Command-line flag of the leftover logon task; such a launch only deletes
/// the task and exits, because the Run key starts the dock.
pub const LOGON_ARG: &str = "--logon";

/// Stable task identifier in the Task Scheduler root folder (not display text).
const TASK_NAME: &str = "OpenTaskbar";

/// Per-user task name: the Task Scheduler root folder is machine-wide, so a
/// fixed name would let one account overwrite or delete another account's task.
fn task_name() -> String {
    user_task_name(TASK_NAME)
}

/// `base` suffixed with the current user name, for per-user tasks.
pub(crate) fn user_task_name(base: &str) -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    let user: String = user
        .chars()
        .map(|c| {
            if matches!(c, '\\' | '/' | ':' | ',') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let user = user.trim();
    if user.is_empty() {
        base.to_owned()
    } else {
        format!("{base}-{user}")
    }
}
const ROOT_FOLDER: &str = "\\";
const ERROR_FILE_NOT_FOUND: i32 = 0x8007_0002_u32 as i32;

pub(crate) fn escape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

pub(crate) fn current_user_id() -> Option<String> {
    let user = std::env::var("USERNAME").ok().filter(|v| !v.is_empty())?;
    Some(match std::env::var("USERDOMAIN") {
        Ok(domain) if !domain.is_empty() => format!("{domain}\\{user}"),
        _ => user,
    })
}

/// Empty COM `VARIANT` (`VT_EMPTY`) with the `oaidl.h` layout: 16 bytes on
/// x86, 24 on x64, 8-byte aligned. Task Scheduler only takes empty optional
/// arguments here. The typed `Connect`/`RegisterTask` bindings are gated on
/// `Win32_System_Ole`, which the workspace avoids (see
/// `docs/development/windows-features.md`), so both calls go through their
/// vtable slots with this layout instead.
#[repr(C)]
#[derive(Clone, Copy)]
struct EmptyVariant {
    header: u64,
    data: [usize; 2],
}

const _: () = assert!(size_of::<EmptyVariant>() == 8 + 2 * size_of::<usize>());

const EMPTY: EmptyVariant = EmptyVariant {
    header: 0,
    data: [0; 2],
};

/// `ITaskService::Connect` vtable slot (IUnknown 3 + IDispatch 4, then
/// `GetFolder`, `GetRunningTasks`, `NewTask`).
const TASK_SERVICE_CONNECT_SLOT: usize = 10;
/// `ITaskFolder::RegisterTask` vtable slot (IUnknown 3 + IDispatch 4, then
/// nine folder and task methods).
const TASK_FOLDER_REGISTER_TASK_SLOT: usize = 16;

type ConnectFn = unsafe extern "system" fn(
    *mut core::ffi::c_void,
    EmptyVariant,
    EmptyVariant,
    EmptyVariant,
    EmptyVariant,
) -> HRESULT;

type RegisterTaskFn = unsafe extern "system" fn(
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    i32,
    EmptyVariant,
    EmptyVariant,
    i32,
    EmptyVariant,
    *mut *mut core::ffi::c_void,
) -> HRESULT;

/// Reads vtable slot `slot` of the live COM interface `this`.
///
/// # Safety
/// `this` must be a live interface pointer whose vtable has more than `slot`
/// entries.
unsafe fn vtable_slot(this: *mut core::ffi::c_void, slot: usize) -> usize {
    // SAFETY: per the contract, the first word of `this` points at a vtable of
    // more than `slot` function pointers.
    unsafe { *(*(this as *const *const usize)).add(slot) }
}

pub(crate) fn root_folder() -> windows::core::Result<ITaskFolder> {
    // SAFETY: called with a COM apartment held by the caller; the service and
    // folder interfaces are reference-counted and released on drop. `Connect`
    // is slot 10 of `ITaskService` and takes four by-value VARIANTs.
    unsafe {
        let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        let connect: ConnectFn =
            std::mem::transmute(vtable_slot(service.as_raw(), TASK_SERVICE_CONNECT_SLOT));
        connect(service.as_raw(), EMPTY, EMPTY, EMPTY, EMPTY).ok()?;
        service.GetFolder(&BSTR::from(ROOT_FOLDER))
    }
}

/// `ITaskFolder::RegisterTask` with the user and password left empty; the
/// returned registered task is released immediately.
pub(crate) fn register_task_xml(
    folder: &ITaskFolder,
    name: &str,
    xml: &str,
) -> windows::core::Result<()> {
    let name = BSTR::from(name);
    let xml = BSTR::from(xml);
    let mut registered: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: `folder` is a live `ITaskFolder` whose slot 16 is
    // `RegisterTask`; both BSTRs outlive the synchronous call, and a returned
    // `IRegisteredTask` is adopted and released below.
    unsafe {
        let register: RegisterTaskFn =
            std::mem::transmute(vtable_slot(folder.as_raw(), TASK_FOLDER_REGISTER_TASK_SLOT));
        let result = register(
            folder.as_raw(),
            name.as_ptr() as *mut _,
            xml.as_ptr() as *mut _,
            TASK_CREATE_OR_UPDATE.0,
            EMPTY,
            EMPTY,
            TASK_LOGON_INTERACTIVE_TOKEN.0,
            EMPTY,
            &raw mut registered,
        );
        if !registered.is_null() {
            drop(windows::core::IUnknown::from_raw(registered));
        }
        result.ok()
    }
}

/// Removes the logon task; a task that does not exist is not an error.
pub fn delete() {
    let Some(_com) = ComApartment::mta() else {
        log::warn("Logon task not removed: COM initialization failed.");
        return;
    };
    if let Err(error) = delete_task(&task_name()) {
        log::warn(format!("Logon task removal failed: {error}"));
    }
}

/// Deletes task `name` from the root folder; a missing task is not an error.
/// The caller holds a COM apartment.
pub(crate) fn delete_task(name: &str) -> windows::core::Result<()> {
    // SAFETY: the caller holds a COM apartment; the name is owned for the call.
    match root_folder().and_then(|folder| unsafe { folder.DeleteTask(&BSTR::from(name), 0) }) {
        Err(error) if error.code().0 != ERROR_FILE_NOT_FOUND => Err(error),
        _ => Ok(()),
    }
}

/// `IRegisteredTask::Run` vtable slot (IUnknown 3 + IDispatch 4, then `Name`,
/// `Path`, `State`, `get_Enabled`, `put_Enabled`).
const REGISTERED_TASK_RUN_SLOT: usize = 12;

type RunFn = unsafe extern "system" fn(
    *mut core::ffi::c_void,
    EmptyVariant,
    *mut *mut core::ffi::c_void,
) -> HRESULT;

/// Starts task `name` on demand with no parameters. The caller holds a COM
/// apartment.
pub(crate) fn run_task(name: &str) -> windows::core::Result<()> {
    let folder = root_folder()?;
    // SAFETY: the folder is live; `GetTask` returns an owned interface.
    let task = unsafe { folder.GetTask(&BSTR::from(name))? };
    let mut running: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: `task` is a live `IRegisteredTask` whose slot 12 is `Run`, which
    // takes one by-value VARIANT; a returned `IRunningTask` is adopted and released.
    unsafe {
        let run: RunFn = std::mem::transmute(vtable_slot(task.as_raw(), REGISTERED_TASK_RUN_SLOT));
        let result = run(task.as_raw(), EMPTY, &raw mut running);
        if !running.is_null() {
            drop(windows::core::IUnknown::from_raw(running));
        }
        result.ok()
    }
}

/// Whether task `name` exists in the root folder. The caller holds a COM apartment.
pub(crate) fn task_exists(name: &str) -> bool {
    // SAFETY: the folder is live; the returned task is released on drop.
    root_folder().is_ok_and(|folder| unsafe { folder.GetTask(&BSTR::from(name)).is_ok() })
}
