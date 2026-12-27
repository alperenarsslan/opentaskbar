//! What a toast in the notification center opens when it is clicked.
//!
//! The listener API hands out only the texts of a toast. The link Windows itself follows on a
//! click is kept in the user's notification database, which is read here with the SQLite
//! library Windows ships. Both are undocumented: whatever is missing or unreadable means
//! "unknown", and callers then just open the app.

use std::ffi::{CString, c_char, c_int, c_void};

use windows::Data::Xml::Dom::XmlDocument;
use windows::core::HSTRING;
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

use crate::com::ComApartment;
use crate::win32_helpers::wide;

const DATABASE: &str = r"Microsoft\Windows\Notifications\wpndatabase.db";
const QUERY: &std::ffi::CStr = c"SELECT Payload FROM Notification WHERE Id = ?1 AND Type = 'toast'";
/// Windows limits a toast to 5 KB.
const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_OPEN_READONLY: c_int = 1;

type Open =
    unsafe extern "system" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int;
type Close = unsafe extern "system" fn(*mut c_void) -> c_int;
type Prepare = unsafe extern "system" fn(
    *mut c_void,
    *const c_char,
    c_int,
    *mut *mut c_void,
    *mut *const c_char,
) -> c_int;
type BindInt64 = unsafe extern "system" fn(*mut c_void, c_int, i64) -> c_int;
type Step = unsafe extern "system" fn(*mut c_void) -> c_int;
type ColumnBlob = unsafe extern "system" fn(*mut c_void, c_int) -> *const c_void;
type ColumnBytes = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;
type Finalize = unsafe extern "system" fn(*mut c_void) -> c_int;

/// Loaded only for the moment a toast is clicked.
struct Sqlite(HMODULE);

impl Sqlite {
    fn load() -> Option<Self> {
        let name = wide("winsqlite3.dll");
        // SAFETY: `name` is NUL-terminated; only System32 is searched.
        let module = unsafe {
            LoadLibraryExW(
                name.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        (!module.is_null()).then_some(Self(module))
    }

    /// # Safety
    /// `F` must be the function pointer type of the export `name`.
    unsafe fn function<F: Copy>(&self, name: &std::ffi::CStr) -> Option<F> {
        const { assert!(size_of::<F>() == size_of::<usize>()) };
        // SAFETY: the module is loaded; the caller vouches for `F`, which is pointer-sized.
        unsafe {
            GetProcAddress(self.0, name.as_ptr().cast())
                .map(|address| std::mem::transmute_copy::<_, F>(&address))
        }
    }

    fn toast_payload(&self, database: &str, id: u32) -> Option<Vec<u8>> {
        let database = CString::new(database).ok()?;
        // SAFETY: the types match the documented SQLite C API. The connection and statement are
        // used on this thread only and released on every path; the blob is copied before the
        // statement that owns it is finalized.
        unsafe {
            let open: Open = self.function(c"sqlite3_open_v2")?;
            let close: Close = self.function(c"sqlite3_close")?;
            let prepare: Prepare = self.function(c"sqlite3_prepare_v2")?;
            let bind: BindInt64 = self.function(c"sqlite3_bind_int64")?;
            let step: Step = self.function(c"sqlite3_step")?;
            let blob: ColumnBlob = self.function(c"sqlite3_column_blob")?;
            let bytes: ColumnBytes = self.function(c"sqlite3_column_bytes")?;
            let finalize: Finalize = self.function(c"sqlite3_finalize")?;

            let mut connection = std::ptr::null_mut();
            let mut statement = std::ptr::null_mut();
            let mut payload = None;
            if open(
                database.as_ptr(),
                &raw mut connection,
                SQLITE_OPEN_READONLY,
                std::ptr::null(),
            ) == SQLITE_OK
                && prepare(
                    connection,
                    QUERY.as_ptr(),
                    -1,
                    &raw mut statement,
                    std::ptr::null_mut(),
                ) == SQLITE_OK
                && bind(statement, 1, i64::from(id)) == SQLITE_OK
                && step(statement) == SQLITE_ROW
            {
                let data = blob(statement, 0).cast::<u8>();
                let length = usize::try_from(bytes(statement, 0)).unwrap_or(0);
                if !data.is_null() && length <= MAX_PAYLOAD_BYTES {
                    payload = Some(std::slice::from_raw_parts(data, length).to_vec());
                }
            }
            // Both accept null, and a failed open still needs its close.
            finalize(statement);
            close(connection);
            payload
        }
    }
}

impl Drop for Sqlite {
    fn drop(&mut self) {
        // SAFETY: balances the successful load; no function pointer outlives `self`.
        unsafe { FreeLibrary(self.0) };
    }
}

/// The link toast `id` opens, if it opens one. Blocks; call it off the UI thread and before
/// removing the toast.
pub fn link(id: u32) -> Option<String> {
    let database = std::path::Path::new(&std::env::var_os("LOCALAPPDATA")?).join(DATABASE);
    let payload = Sqlite::load()?.toast_payload(database.to_str()?, id)?;
    let _apartment = ComApartment::mta()?;
    protocol_link(&String::from_utf8(payload).ok()?)
}

/// Only `activationType="protocol"` toasts carry a link; for the others `launch` is an
/// argument that nobody but the app understands.
fn protocol_link(payload: &str) -> Option<String> {
    let document = XmlDocument::new().ok()?;
    document.LoadXml(&HSTRING::from(payload)).ok()?;
    let toast = document.DocumentElement().ok()?;
    let attribute = |name: &str| {
        toast
            .GetAttribute(&HSTRING::from(name))
            .map(|value| value.to_string_lossy())
    };
    if !attribute("activationType")
        .ok()?
        .eq_ignore_ascii_case("protocol")
    {
        return None;
    }
    attribute("launch").ok().filter(|link| is_app_link(link))
}

/// Like Windows, never follows a toast to a local file or program.
fn is_app_link(link: &str) -> bool {
    link.split_once(':').is_some_and(|(scheme, _)| {
        scheme.len() > 1
            && scheme.starts_with(|ch: char| ch.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || "+-.".contains(ch))
            && !["file", "shell"]
                .iter()
                .any(|local| scheme.eq_ignore_ascii_case(local))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_protocol_toast_opens_its_link() {
        let _apartment = ComApartment::mta();
        let snip = r#"<toast launch="ms-screensketch:edit?&amp;source=Toast&amp;sharedAccessToken=43CAF38F" activationType="protocol"><visual/></toast>"#;
        assert_eq!(
            protocol_link(snip).as_deref(),
            Some("ms-screensketch:edit?&source=Toast&sharedAccessToken=43CAF38F")
        );
        assert_eq!(protocol_link(r#"<toast launch="action=open"/>"#), None);
        assert_eq!(protocol_link(r#"<toast activationType="protocol"/>"#), None);
        assert_eq!(protocol_link("not xml"), None);
    }

    #[test]
    fn a_toast_never_opens_a_local_program() {
        assert!(is_app_link("https://example.com/a:b"));
        assert!(is_app_link("ms-settings:display"));
        for link in [
            r"C:\Windows\notepad.exe",
            "file:///C:/a.exe",
            r"Shell:AppsFolder\App",
            r"\\server\share\a.exe",
            "notepad.exe",
            "",
        ] {
            assert!(!is_app_link(link), "{link}");
        }
    }

    #[test]
    fn a_payload_is_read_by_toast_id() {
        let sqlite = Sqlite::load().expect("winsqlite3 ships with Windows");
        assert_eq!(sqlite.toast_payload(r"C:\missing\wpndatabase.db", 1), None);
    }
}
