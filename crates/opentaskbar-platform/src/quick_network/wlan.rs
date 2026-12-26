//! Narrow owner of the `wlanapi.dll` calls behind the Wi-Fi picker.
//!
//! WinRT exposes neither saved profiles nor a working adapter in every session,
//! so listing falls back to this API and joining a saved network goes through it.

use std::cell::Cell;
use std::mem::offset_of;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_BAD_PROFILE, ERROR_INVALID_DATA, ERROR_INVALID_STATE,
    ERROR_NDIS_DOT11_POWER_STATE_INVALID, ERROR_NOT_FOUND, ERROR_SERVICE_NOT_ACTIVE, ERROR_SUCCESS,
    HANDLE,
};
use windows_sys::Win32::NetworkManagement::WiFi::*;
use windows_sys::core::{GUID, PWSTR};

use super::connect::WifiConnectOutcome;
use super::pending::{Limits, PendingJoin, finish};
use super::profile::{ProfileXml, Stored, Undo, profile_name, save_mode, undo};

/// How often a pending join checks for its result and for cancellation.
const JOIN_POLL: Duration = Duration::from_millis(50);
/// Interface-state query cadence when no notification could be registered.
const STATE_POLL: Duration = Duration::from_secs(1);

/// One network as listed by one interface.
pub(super) type VisibleNetwork = (GUID, WLAN_AVAILABLE_NETWORK);

/// Open session with the WLAN service.
pub(super) struct WlanClient(HANDLE);

impl Drop for WlanClient {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a live handle opened by `WlanOpenHandle`.
        unsafe { WlanCloseHandle(self.0, std::ptr::null()) };
    }
}

/// Buffer allocated by the WLAN service and freed once.
struct WlanMemory<T>(NonNull<T>);

impl<T> WlanMemory<T> {
    /// Takes ownership of what a `Wlan*` call returned; `None` when it is null.
    fn new(raw: *mut T) -> Option<Self> {
        NonNull::new(raw).map(Self)
    }

    const fn as_ptr(&self) -> *mut T {
        self.0.as_ptr()
    }
}

impl<T> Drop for WlanMemory<T> {
    fn drop(&mut self) {
        // SAFETY: `self.0` was allocated by a `Wlan*` API and is freed once.
        unsafe { WlanFreeMemory(self.as_ptr().cast()) };
    }
}

/// Profile a join uses.
pub(super) enum JoinProfile<'a> {
    /// Name of a profile already saved on this PC, NUL-terminated.
    Saved(&'a [u16; 256]),
    /// Profile document that is used once and not saved.
    Temporary(&'a ProfileXml),
    /// Network without credentials; the service saves its profile on success.
    Open { hidden: bool },
}

/// Result of one join together with the raw code that explains it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Attempt {
    pub outcome: WifiConnectOutcome,
    pub code: u32,
}

impl Attempt {
    pub(super) const fn new(outcome: WifiConnectOutcome) -> Self {
        Self { outcome, code: 0 }
    }
}

impl WlanClient {
    pub(super) fn open() -> Result<Self, u32> {
        let mut negotiated_version = 0;
        let mut handle: HANDLE = std::ptr::null_mut();
        // SAFETY: out pointers are valid and properly aligned.
        let status = unsafe {
            WlanOpenHandle(
                WLAN_API_VERSION_2_0,
                std::ptr::null(),
                &raw mut negotiated_version,
                &raw mut handle,
            )
        };
        if handle.is_null() {
            return Err(if status == ERROR_SUCCESS {
                ERROR_INVALID_DATA
            } else {
                status
            });
        }
        // `WlanOpenHandle` documents a null handle on failure, but owning a
        // non-null one here closes it even if the callee breaks that contract.
        let client = Self(handle);
        if status != ERROR_SUCCESS {
            return Err(status);
        }
        Ok(client)
    }

    pub(super) fn interfaces(&self) -> Result<Vec<GUID>, u32> {
        let mut raw: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        // SAFETY: the handle is live; the returned buffer is freed by `WlanMemory`.
        let status = unsafe { WlanEnumInterfaces(self.0, std::ptr::null(), &raw mut raw) };
        let list = WlanMemory::new(raw);
        if status != ERROR_SUCCESS {
            return Err(status);
        }
        let Some(list) = list else {
            return Ok(Vec::new());
        };
        // SAFETY: the list is non-null and initialized; `InterfaceInfo` is a
        // flexible array of `dwNumberOfItems` elements.
        let interfaces = unsafe {
            let count = (*list.as_ptr()).dwNumberOfItems as usize;
            if count == 0 || count > isize::MAX as usize / size_of::<WLAN_INTERFACE_INFO>() {
                return Ok(Vec::new());
            }
            let first = (&raw const (*list.as_ptr()).InterfaceInfo).cast::<WLAN_INTERFACE_INFO>();
            std::slice::from_raw_parts(first, count)
        };
        Ok(interfaces.iter().map(|info| info.InterfaceGuid).collect())
    }

    fn networks(&self, interface: &GUID) -> Result<Vec<WLAN_AVAILABLE_NETWORK>, u32> {
        let mut raw: *mut WLAN_AVAILABLE_NETWORK_LIST = std::ptr::null_mut();
        // SAFETY: the handle and GUID are valid; the buffer is freed by `WlanMemory`.
        let status = unsafe {
            WlanGetAvailableNetworkList(
                self.0,
                interface,
                WLAN_AVAILABLE_NETWORK_INCLUDE_ALL_MANUAL_HIDDEN_PROFILES,
                std::ptr::null(),
                &raw mut raw,
            )
        };
        let list = WlanMemory::new(raw);
        if status != ERROR_SUCCESS {
            return Err(status);
        }
        let Some(list) = list else {
            return Ok(Vec::new());
        };
        // SAFETY: the list is non-null and initialized; `Network` is a flexible
        // array of `dwNumberOfItems` elements.
        let networks = unsafe {
            let count = (*list.as_ptr()).dwNumberOfItems as usize;
            if count == 0 || count > isize::MAX as usize / size_of::<WLAN_AVAILABLE_NETWORK>() {
                return Ok(Vec::new());
            }
            let first = (&raw const (*list.as_ptr()).Network).cast::<WLAN_AVAILABLE_NETWORK>();
            std::slice::from_raw_parts(first, count)
        };
        Ok(networks.to_vec())
    }

    /// Networks listed by every interface. One failing interface does not hide
    /// the others; the first error is returned only when none could be read.
    pub(super) fn visible_networks(&self) -> Result<Vec<VisibleNetwork>, u32> {
        let mut rows = Vec::new();
        let mut first_error = None;
        let mut any_listed = false;
        for interface in self.interfaces()? {
            match self.networks(&interface) {
                Ok(networks) => {
                    any_listed = true;
                    rows.extend(networks.into_iter().map(|network| (interface, network)));
                }
                Err(code) => first_error = first_error.or(Some(code)),
            }
        }
        match first_error {
            Some(code) if !any_listed => Err(code),
            _ => Ok(rows),
        }
    }

    /// Asks every interface for a fresh scan; results arrive asynchronously.
    pub(super) fn request_scan(&self) {
        for interface in self.interfaces().unwrap_or_default() {
            // SAFETY: the handle and GUID are valid; the optional inputs are null.
            unsafe {
                WlanScan(
                    self.0,
                    &raw const interface,
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                )
            };
        }
    }

    /// Disconnects every interface; `true` when at least one accepted.
    pub(super) fn disconnect_all(&self) -> bool {
        let mut disconnected = false;
        for interface in self.interfaces().unwrap_or_default() {
            // SAFETY: the handle and GUID are valid.
            let status = unsafe { WlanDisconnect(self.0, &raw const interface, std::ptr::null()) };
            disconnected |= status == ERROR_SUCCESS;
        }
        disconnected
    }

    /// Whether `interface` is connected to exactly this SSID right now.
    fn is_connected_to(&self, interface: &GUID, ssid: &[u8]) -> bool {
        let mut size = 0;
        let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: the handle and GUID are valid; the buffer is freed by `WlanMemory`.
        let status = unsafe {
            WlanQueryInterface(
                self.0,
                interface,
                wlan_intf_opcode_current_connection,
                std::ptr::null(),
                &raw mut size,
                &raw mut raw,
                std::ptr::null_mut(),
            )
        };
        let data = WlanMemory::new(raw.cast::<WLAN_CONNECTION_ATTRIBUTES>());
        let Some(data) = data else {
            return false;
        };
        if status != ERROR_SUCCESS || (size as usize) < size_of::<WLAN_CONNECTION_ATTRIBUTES>() {
            return false;
        }
        // SAFETY: the buffer is non-null and holds a full attributes struct.
        let attributes = unsafe { &*data.as_ptr() };
        attributes.isState == wlan_interface_state_connected
            && ssid_bytes(&attributes.wlanAssociationAttributes.dot11Ssid) == ssid
    }

    /// Joins `ssid` on one interface and waits for the service to report the result.
    pub(super) fn join(
        &self,
        interface: &GUID,
        ssid: &DOT11_SSID,
        profile: &JoinProfile<'_>,
        limits: &Limits<'_>,
    ) -> Attempt {
        if let Some(refusal) = limits.refusal() {
            return refusal;
        }
        let (mode, document, flags) = match profile {
            JoinProfile::Saved(name) => (wlan_connection_mode_profile, name.as_ptr(), 0),
            JoinProfile::Temporary(xml) => (
                wlan_connection_mode_temporary_profile,
                xml.units().as_ptr(),
                0,
            ),
            JoinProfile::Open { hidden } => (
                wlan_connection_mode_discovery_unsecure,
                std::ptr::null(),
                WLAN_CONNECTION_PERSIST_DISCOVERY_PROFILE
                    | WLAN_CONNECTION_PERSIST_DISCOVERY_PROFILE_CONNECTION_MODE_AUTO
                    | if *hidden {
                        WLAN_CONNECTION_HIDDEN_NETWORK
                    } else {
                        0
                    },
            ),
        };
        let mut target = *ssid;
        let parameters = WLAN_CONNECTION_PARAMETERS {
            wlanConnectionMode: mode,
            strProfile: document,
            pDot11Ssid: &raw mut target,
            pDesiredBssidList: std::ptr::null_mut(),
            dot11BssType: dot11_BSS_type_infrastructure,
            dwFlags: flags,
        };
        // Registered first, so a result that arrives at once is not missed.
        let listener = JoinListener::register(self, *interface, *ssid);
        // SAFETY: the handle, GUID and every pointer in `parameters` outlive the call.
        let status =
            unsafe { WlanConnect(self.0, interface, &raw const parameters, std::ptr::null()) };
        if status != ERROR_SUCCESS {
            return Attempt {
                outcome: outcome_from_connect_status(status),
                code: status,
            };
        }
        let join = ServiceJoin {
            client: self,
            interface,
            ssid,
            listener,
            last_query: Cell::new(Instant::now()),
        };
        finish(&join, JOIN_POLL, limits)
    }

    /// Saves a profile that has just proven to work, so the system reconnects
    /// later. A profile of the same name for another network is left alone.
    pub(super) fn save_profile(
        &self,
        interface: &GUID,
        ssid: &DOT11_SSID,
        xml: &ProfileXml,
    ) -> Result<(), u32> {
        let ssid = ssid_bytes(ssid);
        let stored = self.stored_profile(interface, &profile_name(ssid));
        let (flags, overwrite) = save_mode(&stored, ssid);
        self.set_profile(interface, xml.units(), flags, overwrite)
    }

    /// Remembers what is saved for `ssid`, so a failed join can be undone.
    pub(super) fn snapshot_profile(
        &self,
        interface: GUID,
        ssid: &DOT11_SSID,
    ) -> ProfileSnapshot<'_> {
        let name = profile_name(ssid_bytes(ssid));
        ProfileSnapshot {
            client: self,
            interface,
            before: self.stored_profile(&interface, &name),
            name,
        }
    }

    fn stored_profile(&self, interface: &GUID, name: &[u16]) -> Stored {
        debug_assert_eq!(name.last(), Some(&0));
        let mut raw: PWSTR = std::ptr::null_mut();
        // Zero on input: a saved key is only ever returned encrypted.
        let mut flags = 0;
        // SAFETY: the handle, GUID and NUL-terminated name are valid; the
        // returned text is freed by `WlanMemory`.
        let status = unsafe {
            WlanGetProfile(
                self.0,
                interface,
                name.as_ptr(),
                std::ptr::null(),
                &raw mut raw,
                &raw mut flags,
                std::ptr::null_mut(),
            )
        };
        let text = WlanMemory::new(raw);
        match (status, &text) {
            (ERROR_SUCCESS, Some(text)) => {
                let text = PCWSTR(text.as_ptr());
                // SAFETY: a successful call returns NUL-terminated text.
                let units = unsafe { text.as_wide() };
                Stored::Profile {
                    xml: units.iter().copied().chain(Some(0)).collect(),
                    flags,
                }
            }
            (ERROR_NOT_FOUND, _) => Stored::Nothing,
            _ => Stored::Unknown,
        }
    }

    /// `xml` ends with NUL.
    fn set_profile(
        &self,
        interface: &GUID,
        xml: &[u16],
        flags: u32,
        overwrite: bool,
    ) -> Result<(), u32> {
        debug_assert_eq!(xml.last(), Some(&0));
        let mut reason = 0;
        // SAFETY: the handle, GUID and NUL-terminated document are valid.
        let status = unsafe {
            WlanSetProfile(
                self.0,
                interface,
                flags,
                xml.as_ptr(),
                std::ptr::null(),
                i32::from(overwrite),
                std::ptr::null(),
                &raw mut reason,
            )
        };
        success(status)
    }

    /// `name` ends with NUL.
    fn delete_profile(&self, interface: &GUID, name: &[u16]) -> Result<(), u32> {
        debug_assert_eq!(name.last(), Some(&0));
        // SAFETY: the handle, GUID and NUL-terminated name are valid.
        success(unsafe { WlanDeleteProfile(self.0, interface, name.as_ptr(), std::ptr::null()) })
    }
}

const fn success(status: u32) -> Result<(), u32> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(status)
    }
}

/// What was saved for a network before another API tried to join it.
pub(super) struct ProfileSnapshot<'a> {
    client: &'a WlanClient,
    interface: GUID,
    name: Vec<u16>,
    before: Stored,
}

impl ProfileSnapshot<'_> {
    /// Takes back what a failed join left behind, such as a mistyped password.
    pub(super) fn restore(&self) {
        let after = self.client.stored_profile(&self.interface, &self.name);
        let result = match undo(&self.before, &after) {
            Undo::Nothing => return,
            Undo::Delete => self.client.delete_profile(&self.interface, &self.name),
            Undo::PutBack { xml, flags } => {
                self.client.set_profile(&self.interface, xml, flags, true)
            }
        };
        opentaskbar_core::log::event(
            "WiFiProfileRestore",
            &[("code", format!("{:#x}", result.err().unwrap_or_default()))],
        );
    }
}

/// A join started through `WlanConnect`.
struct ServiceJoin<'a> {
    client: &'a WlanClient,
    interface: &'a GUID,
    ssid: &'a DOT11_SSID,
    /// `None` when the service refused the registration.
    listener: Option<JoinListener<'a>>,
    last_query: Cell<Instant>,
}

impl PendingJoin for ServiceJoin<'_> {
    fn result(&self) -> Option<Attempt> {
        if let Some(listener) = &self.listener {
            return listener.reason().map(|reason| Attempt {
                outcome: outcome_from_reason(reason),
                code: reason,
            });
        }
        // Without notifications, the link is the only sign of success.
        if self.last_query.get().elapsed() < STATE_POLL {
            return None;
        }
        self.last_query.set(Instant::now());
        self.is_linked()
            .then_some(Attempt::new(WifiConnectOutcome::Connected))
    }

    fn is_linked(&self) -> bool {
        self.client
            .is_connected_to(self.interface, ssid_bytes(self.ssid))
    }

    fn abandon(&self) {
        // SAFETY: the handle and GUID are valid.
        unsafe { WlanDisconnect(self.client.0, self.interface, std::ptr::null()) };
    }
}

/// Collects the service's verdict for one interface and SSID.
struct JoinListener<'a> {
    client: &'a WlanClient,
    state: Arc<JoinState>,
}

struct JoinState {
    interface: GUID,
    ssid: DOT11_SSID,
    /// Reason of the last failed attempt; more specific than the final one.
    attempt_reason: AtomicU32,
    /// `REASON_READY | reason` once the join has completed.
    result: AtomicU64,
}

const REASON_READY: u64 = 1 << 32;

impl<'a> JoinListener<'a> {
    fn register(client: &'a WlanClient, interface: GUID, ssid: DOT11_SSID) -> Option<Self> {
        let state = Arc::new(JoinState {
            interface,
            ssid,
            attempt_reason: AtomicU32::new(0),
            result: AtomicU64::new(0),
        });
        // SAFETY: the context stays alive until `Drop` has unregistered the callback.
        let status = unsafe {
            WlanRegisterNotification(
                client.0,
                WLAN_NOTIFICATION_SOURCE_ACM,
                0,
                Some(on_wlan_notification),
                Arc::as_ptr(&state).cast(),
                std::ptr::null(),
                std::ptr::null_mut(),
            )
        };
        (status == ERROR_SUCCESS).then_some(Self { client, state })
    }

    fn reason(&self) -> Option<u32> {
        let result = self.state.result.load(Ordering::Acquire);
        (result & REASON_READY != 0).then_some(result as u32)
    }
}

impl Drop for JoinListener<'_> {
    fn drop(&mut self) {
        // SAFETY: the handle is live. Unregistering waits for a running callback,
        // so none can use the context afterwards.
        let status = unsafe {
            WlanRegisterNotification(
                self.client.0,
                WLAN_NOTIFICATION_SOURCE_NONE,
                0,
                None,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            // The callback may still be registered; keep its context alive.
            std::mem::forget(Arc::clone(&self.state));
        }
    }
}

/// Runs on a WLAN service thread; it only reads the payload and stores atomics.
unsafe extern "system" fn on_wlan_notification(
    data: *mut L2_NOTIFICATION_DATA,
    context: *mut core::ffi::c_void,
) {
    if data.is_null() || context.is_null() {
        return;
    }
    // SAFETY: the service passes a valid notification for the call's duration, and
    // `context` is the `JoinState` kept alive by the listener.
    let (data, state) = unsafe { (&*data, &*context.cast::<JoinState>()) };
    if data.NotificationSource != WLAN_NOTIFICATION_SOURCE_ACM
        || data.pData.is_null()
        || (data.dwDataSize as usize) < offset_of!(WLAN_CONNECTION_NOTIFICATION_DATA, dwFlags)
        || !same_guid(&data.InterfaceGuid, &state.interface)
    {
        return;
    }
    let completed = data.NotificationCode == wlan_notification_acm_connection_complete as u32;
    if !completed && data.NotificationCode != wlan_notification_acm_connection_attempt_fail as u32 {
        return;
    }
    let payload = data.pData.cast::<WLAN_CONNECTION_NOTIFICATION_DATA>();
    // SAFETY: the size check above covers both fields.
    let (ssid, reason) = unsafe {
        (
            (&raw const (*payload).dot11Ssid).read_unaligned(),
            (&raw const (*payload).wlanReasonCode).read_unaligned(),
        )
    };
    // Another network finishing or dropping on this adapter is not our result.
    let reported = ssid_bytes(&ssid);
    if !reported.is_empty() && reported != ssid_bytes(&state.ssid) {
        return;
    }
    if completed {
        let reason = final_reason(reason, state.attempt_reason.load(Ordering::Acquire));
        state
            .result
            .store(REASON_READY | u64::from(reason), Ordering::Release);
    } else {
        state.attempt_reason.store(reason, Ordering::Release);
    }
}

/// The completion of a failed join often says only "not available", while the
/// failed attempt before it names the cause.
const fn final_reason(completed: u32, attempt: u32) -> u32 {
    if completed == WLAN_REASON_CODE_SUCCESS || attempt == WLAN_REASON_CODE_SUCCESS {
        completed
    } else {
        attempt
    }
}

const fn same_guid(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1
        && a.data2 == b.data2
        && a.data3 == b.data3
        && u64::from_ne_bytes(a.data4) == u64::from_ne_bytes(b.data4)
}

const fn outcome_from_connect_status(status: u32) -> WifiConnectOutcome {
    match status {
        // The caller may not use this all-user profile.
        ERROR_ACCESS_DENIED => WifiConnectOutcome::Blocked,
        ERROR_BAD_PROFILE => WifiConnectOutcome::Unsupported,
        ERROR_INVALID_STATE | ERROR_NDIS_DOT11_POWER_STATE_INVALID | ERROR_SERVICE_NOT_ACTIVE => {
            WifiConnectOutcome::Unavailable
        }
        _ => WifiConnectOutcome::Failed,
    }
}

const fn outcome_from_reason(reason: u32) -> WifiConnectOutcome {
    match reason {
        WLAN_REASON_CODE_SUCCESS => WifiConnectOutcome::Connected,
        WLAN_REASON_CODE_KEY_MISMATCH
        | WLAN_REASON_CODE_MSMSEC_PSK_MISMATCH_SUSPECTED
        | WLAN_REASON_CODE_MSMSEC_KEY_FORMAT
        | WLAN_REASON_CODE_MSMSEC_PROFILE_KEY_LENGTH
        | WLAN_REASON_CODE_MSMSEC_PROFILE_PSK_LENGTH
        | WLAN_REASON_CODE_MSMSEC_PROFILE_KEYMATERIAL_CHAR => WifiConnectOutcome::WrongPassword,
        WLAN_REASON_CODE_NETWORK_NOT_AVAILABLE
        | WLAN_REASON_CODE_NOT_VISIBLE
        | WLAN_REASON_CODE_NO_VISIBLE_AP => WifiConnectOutcome::NotFound,
        WLAN_REASON_CODE_ASSOCIATION_TIMEOUT
        | WLAN_REASON_CODE_SECURITY_TIMEOUT
        | WLAN_REASON_CODE_MSMSEC_AUTH_START_TIMEOUT
        | WLAN_REASON_CODE_MSMSEC_AUTH_SUCCESS_TIMEOUT
        | WLAN_REASON_CODE_MSMSEC_KEY_START_TIMEOUT
        | WLAN_REASON_CODE_MSMSEC_KEY_SUCCESS_TIMEOUT => WifiConnectOutcome::TimedOut,
        WLAN_REASON_CODE_GP_DENIED | WLAN_REASON_CODE_USER_DENIED => WifiConnectOutcome::Blocked,
        WLAN_REASON_CODE_NETWORK_NOT_COMPATIBLE
        | WLAN_REASON_CODE_PROFILE_NOT_COMPATIBLE
        | WLAN_REASON_CODE_UNSUPPORTED_SECURITY_SET
        | WLAN_REASON_CODE_UNSUPPORTED_SECURITY_SET_BY_OS
        | WLAN_REASON_CODE_MSMSEC_PROFILE_UNSUPPORTED_AUTH
        | WLAN_REASON_CODE_MSMSEC_PROFILE_UNSUPPORTED_CIPHER
        | WLAN_REASON_CODE_MSMSEC_CAPABILITY_MFP_NW_NIC => WifiConnectOutcome::Unsupported,
        _ => WifiConnectOutcome::Failed,
    }
}

pub(super) fn ssid_bytes(ssid: &DOT11_SSID) -> &[u8] {
    &ssid.ucSSID[..(ssid.uSSIDLength as usize).min(ssid.ucSSID.len())]
}

/// `None` when the name is empty or longer than an SSID can be.
pub(super) fn ssid_from_name(name: &str) -> Option<DOT11_SSID> {
    let mut ssid = DOT11_SSID::default();
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > ssid.ucSSID.len() {
        return None;
    }
    ssid.ucSSID[..bytes.len()].copy_from_slice(bytes);
    ssid.uSSIDLength = bytes.len() as u32;
    Some(ssid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_attempt_reason_wins_over_the_generic_completion() {
        let mismatch = WLAN_REASON_CODE_MSMSEC_PSK_MISMATCH_SUSPECTED;
        assert_eq!(
            final_reason(WLAN_REASON_CODE_NETWORK_NOT_AVAILABLE, mismatch),
            mismatch
        );
        // A retry inside the same join that ends well is a success.
        assert_eq!(final_reason(WLAN_REASON_CODE_SUCCESS, mismatch), 0);
        assert_eq!(final_reason(WLAN_REASON_CODE_NOT_VISIBLE, 0), 163_842);
    }

    #[test]
    fn reason_codes_become_typed_outcomes() {
        for (reason, outcome) in [
            (WLAN_REASON_CODE_SUCCESS, WifiConnectOutcome::Connected),
            (
                WLAN_REASON_CODE_KEY_MISMATCH,
                WifiConnectOutcome::WrongPassword,
            ),
            (
                WLAN_REASON_CODE_MSMSEC_PSK_MISMATCH_SUSPECTED,
                WifiConnectOutcome::WrongPassword,
            ),
            (WLAN_REASON_CODE_NO_VISIBLE_AP, WifiConnectOutcome::NotFound),
            (
                WLAN_REASON_CODE_ASSOCIATION_TIMEOUT,
                WifiConnectOutcome::TimedOut,
            ),
            (WLAN_REASON_CODE_GP_DENIED, WifiConnectOutcome::Blocked),
            (
                WLAN_REASON_CODE_UNSUPPORTED_SECURITY_SET,
                WifiConnectOutcome::Unsupported,
            ),
            (WLAN_REASON_CODE_UNKNOWN, WifiConnectOutcome::Failed),
        ] {
            assert_eq!(outcome_from_reason(reason), outcome, "reason {reason}");
        }
    }

    #[test]
    fn connect_status_separates_policy_radio_and_profile_errors() {
        assert_eq!(
            outcome_from_connect_status(ERROR_ACCESS_DENIED),
            WifiConnectOutcome::Blocked
        );
        assert_eq!(
            outcome_from_connect_status(ERROR_NDIS_DOT11_POWER_STATE_INVALID),
            WifiConnectOutcome::Unavailable
        );
        assert_eq!(
            outcome_from_connect_status(ERROR_BAD_PROFILE),
            WifiConnectOutcome::Unsupported
        );
        assert_eq!(outcome_from_connect_status(87), WifiConnectOutcome::Failed);
    }

    #[test]
    fn expired_or_replaced_request_never_reaches_the_service() {
        // The null handle is only closed, which the API rejects without effect.
        let client = WlanClient(std::ptr::null_mut());
        let ssid = ssid_from_name("Home").unwrap();
        let attempt = client.join(
            &GUID::from_u128(0),
            &ssid,
            &JoinProfile::Open { hidden: false },
            &Limits::new(&|| true),
        );
        assert_eq!(attempt, Attempt::new(WifiConnectOutcome::Superseded));
    }

    #[test]
    fn ssid_length_is_bounded() {
        assert!(ssid_from_name("").is_none());
        assert!(ssid_from_name(&"x".repeat(33)).is_none());
        // 32 bytes, not 32 characters.
        assert!(ssid_from_name(&"ş".repeat(17)).is_none());
        let ssid = ssid_from_name("Ağ").unwrap();
        assert_eq!(ssid_bytes(&ssid), "Ağ".as_bytes());
    }
}
