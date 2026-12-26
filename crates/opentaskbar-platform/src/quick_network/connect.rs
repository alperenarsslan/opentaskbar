//! Joining a Wi-Fi network from the picker.
//!
//! Three ways are tried in order: the profile saved on this PC, the WinRT
//! adapter, and the native WLAN service for sessions without a usable WinRT
//! adapter. Each reports a typed outcome, so the picker can name the cause.

use std::cmp::Reverse;
use std::time::{Duration, Instant};

use windows::Devices::WiFi::{
    WiFiAdapter, WiFiAvailableNetwork, WiFiConnectionResult, WiFiConnectionStatus, WiFiNetworkKind,
    WiFiReconnectionKind,
};
use windows::Networking::Connectivity::NetworkAuthenticationType;
use windows::Security::Credentials::PasswordCredential;
use windows::core::HSTRING;
use windows_future::{AsyncStatus, IAsyncOperation};
use windows_sys::Win32::Foundation::{E_ACCESSDENIED, ERROR_ACCESS_DENIED};
use windows_sys::Win32::NetworkManagement::WiFi::{DOT11_SSID, WLAN_AVAILABLE_NETWORK_HAS_PROFILE};
use windows_sys::core::GUID;

use super::pending::{Limits, PendingJoin, Wait, finish, poll_until};
use super::profile::{ProfileSecurity, ProfileXml};
use super::wlan::{
    Attempt, JoinProfile, ProfileSnapshot, VisibleNetwork, WlanClient, ssid_bytes, ssid_from_name,
};
use super::{
    BLUETOOTH_TIMEOUT, POLL, WIFI_TIMEOUT, WifiAccess, WifiSignIn, collect_available_networks,
    com_apartment, wait_operation, wifi_adapters, wifi_sign_in_from_auth, wifi_sign_in_from_dot11,
};

/// How long fresh scan results may take to appear in the network list.
const LIST_TIMEOUT: Duration = Duration::from_secs(4);
const LIST_POLL: Duration = Duration::from_millis(250);
/// Cached list first, then two fresh scans for a target missing from it.
const LIST_PASSES: usize = 3;
/// Hidden access points share an empty name, so only the nearest are asked.
const MAX_HIDDEN_CANDIDATES: usize = 3;

/// Wi-Fi password typed by the user. It is wiped when cleared or dropped, never
/// printed, and moved rather than cloned.
#[derive(Default)]
pub struct WifiPassword(String);

impl WifiPassword {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        // SAFETY: zero bytes are valid UTF-8; the length is unchanged.
        for byte in unsafe { self.0.as_bytes_mut() } {
            // SAFETY: a valid, aligned byte; volatile keeps the wipe from being elided.
            unsafe { std::ptr::from_mut(byte).write_volatile(0) };
        }
        self.0.clear();
    }
}

impl From<String> for WifiPassword {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl Drop for WifiPassword {
    fn drop(&mut self) {
        self.clear();
    }
}

impl std::fmt::Debug for WifiPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WifiPassword(..)")
    }
}

/// Why a request to join a network ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WifiConnectOutcome {
    Connected,
    /// A newer request replaced this one.
    Superseded,
    WrongPassword,
    /// The network needs a password and no working one is saved.
    PasswordRequired,
    NotFound,
    TimedOut,
    /// The system hides Wi-Fi from this app until location access is allowed.
    LocationDenied,
    /// Policy or profile permissions refuse this network.
    Blocked,
    /// The sign-in method needs the system dialog (for example an account).
    Unsupported,
    /// No usable adapter, radio or WLAN service.
    Unavailable,
    Failed,
}

impl WifiConnectOutcome {
    /// Stable name for the log.
    const fn code(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Superseded => "superseded",
            Self::WrongPassword => "wrong_password",
            Self::PasswordRequired => "password_required",
            Self::NotFound => "not_found",
            Self::TimedOut => "timed_out",
            Self::LocationDenied => "location_denied",
            Self::Blocked => "blocked",
            Self::Unsupported => "unsupported",
            Self::Unavailable => "unavailable",
            Self::Failed => "failed",
        }
    }

    /// Whether another access point or adapter could still succeed.
    const fn tries_next(self) -> bool {
        matches!(
            self,
            Self::NotFound | Self::TimedOut | Self::Unsupported | Self::Unavailable | Self::Failed
        )
    }

    /// Whether WinRT never got as far as a join, so the WLAN service may do better.
    /// It also answers in some sessions where WinRT access is denied.
    const fn falls_back_to_native(self) -> bool {
        matches!(
            self,
            Self::NotFound | Self::Unsupported | Self::Unavailable | Self::LocationDenied
        )
    }
}

/// One request to join a network by name.
#[derive(Clone, Copy, Debug)]
pub struct WifiConnectRequest<'a> {
    pub ssid: &'a str,
    /// Empty for an open network or one saved on this PC.
    pub password: &'a WifiPassword,
    /// The user typed the name of a network that does not broadcast it.
    pub hidden: bool,
}

/// Joins one network and blocks until the result is known, for about a minute at
/// most. `cancelled` is polled throughout, so a newer request can take over early.
#[must_use]
pub fn connect_wifi(
    request: &WifiConnectRequest<'_>,
    cancelled: &dyn Fn() -> bool,
) -> WifiConnectOutcome {
    let started = Instant::now();
    let (stage, attempt) = join(request, &Limits::new(cancelled));
    // The network name and the password stay out of the log.
    opentaskbar_core::log::event(
        "WiFiConnect",
        &[
            ("stage", stage.to_owned()),
            ("outcome", attempt.outcome.code().to_owned()),
            ("code", format!("{:#x}", attempt.code)),
            ("with_password", (!request.password.is_empty()).to_string()),
            ("hidden", request.hidden.to_string()),
            ("ms", opentaskbar_core::log::elapsed_ms(started).to_string()),
        ],
    );
    attempt.outcome
}

/// Returns the attempt that decided the request and the stage it came from.
fn join(request: &WifiConnectRequest<'_>, limits: &Limits<'_>) -> (&'static str, Attempt) {
    let native = ssid_from_name(request.ssid).zip(WlanClient::open().ok());
    if request.password.is_empty()
        && let Some((ssid, client)) = &native
        && let Some(attempt) = join_saved(client, ssid, limits)
    {
        return ("saved", attempt);
    }
    let first = join_adapter(request, native.as_ref(), limits);
    if !first.outcome.falls_back_to_native() {
        return ("adapter", first);
    }
    let Some((ssid, client)) = &native else {
        return ("adapter", first);
    };
    let second = join_service(client, ssid, request, limits);
    let decisive = more_informative(first, second);
    (
        if decisive == second {
            "service"
        } else {
            "adapter"
        },
        decisive,
    )
}

/// Keeps the attempt that says most about why two tries in a row failed.
fn more_informative(first: Attempt, second: Attempt) -> Attempt {
    use WifiConnectOutcome::{NotFound, Unavailable};
    match (first.outcome, second.outcome) {
        (_, Unavailable) => first,
        (Unavailable, _) => second,
        (_, NotFound) => first,
        _ => second,
    }
}

// Saved profile -------------------------------------------------------------

/// Joins with a profile saved on this PC. `None` means there is none to use and
/// nothing speaks against trying the network as a new one.
fn join_saved(client: &WlanClient, ssid: &DOT11_SSID, limits: &Limits<'_>) -> Option<Attempt> {
    let listed = networks_named(client, ssid).ok()?;
    let mut last = None;
    for (interface, network) in &listed {
        if network.dwFlags & WLAN_AVAILABLE_NETWORK_HAS_PROFILE == 0 {
            continue;
        }
        let profile = JoinProfile::Saved(&network.strProfileName);
        let mut attempt = client.join(interface, ssid, &profile, limits);
        attempt.outcome = without_password(attempt.outcome);
        if !attempt.outcome.tries_next() {
            return Some(attempt);
        }
        last = Some(last.map_or(attempt, |last| more_informative(last, attempt)));
    }
    if last.is_some() {
        return last;
    }
    let (_, strongest) = listed.first()?;
    match wifi_sign_in_from_dot11(
        strongest.dot11DefaultAuthAlgorithm,
        strongest.bSecurityEnabled != 0,
    ) {
        WifiSignIn::Password => Some(Attempt::new(WifiConnectOutcome::PasswordRequired)),
        WifiSignIn::Enterprise => Some(Attempt::new(WifiConnectOutcome::Unsupported)),
        WifiSignIn::Open | WifiSignIn::Saved => None,
    }
}

/// A rejected key that the user did not type is an outdated saved one.
const fn without_password(outcome: WifiConnectOutcome) -> WifiConnectOutcome {
    match outcome {
        WifiConnectOutcome::WrongPassword => WifiConnectOutcome::PasswordRequired,
        other => other,
    }
}

/// Every listed entry for this name, strongest first.
fn networks_named(client: &WlanClient, ssid: &DOT11_SSID) -> Result<Vec<VisibleNetwork>, u32> {
    let mut rows = client.visible_networks()?;
    rows.retain(|(_, network)| ssid_bytes(&network.dot11Ssid) == ssid_bytes(ssid));
    rows.sort_by_key(|(_, network)| Reverse(network.wlanSignalQuality));
    Ok(rows)
}

// WinRT adapter ---------------------------------------------------------------

/// What decides whether and in which order a listed access point is tried.
#[derive(Clone, Copy, Debug)]
struct Candidate {
    adapter: usize,
    auth: NetworkAuthenticationType,
    /// Received signal strength in dBm.
    signal: i32,
}

/// Picks the access points to try, best first, or names why none can be tried.
fn rank_candidates(
    candidates: &[Candidate],
    has_password: bool,
    hidden: bool,
) -> Result<Vec<usize>, WifiConnectOutcome> {
    let wanted = if has_password {
        WifiSignIn::Password
    } else {
        WifiSignIn::Open
    };
    let mut order: Vec<usize> = (0..candidates.len())
        .filter(|&index| wifi_sign_in_from_auth(candidates[index].auth) == wanted)
        .collect();
    order.sort_by_key(|&index| Reverse(candidates[index].signal));
    if hidden {
        order.truncate(MAX_HIDDEN_CANDIDATES);
    } else {
        // The system picks among access points with the same security itself,
        // so one try per adapter and security type covers them all.
        let mut seen = Vec::new();
        order.retain(|&index| {
            let key = (candidates[index].adapter, candidates[index].auth);
            let new = !seen.contains(&key);
            if new {
                seen.push(key);
            }
            new
        });
    }
    if !order.is_empty() {
        return Ok(order);
    }
    let offers = |sign_in| {
        candidates
            .iter()
            .any(|candidate| wifi_sign_in_from_auth(candidate.auth) == sign_in)
    };
    Err(if hidden || candidates.is_empty() {
        WifiConnectOutcome::NotFound
    } else if offers(WifiSignIn::Password) {
        WifiConnectOutcome::PasswordRequired
    } else if offers(WifiSignIn::Enterprise) {
        WifiConnectOutcome::Unsupported
    } else {
        // A password was typed, but the network no longer asks for one.
        WifiConnectOutcome::Failed
    })
}

fn password_credential(password: &WifiPassword) -> windows::core::Result<PasswordCredential> {
    // `CreatePasswordCredential` rejects the empty user name a Wi-Fi key has,
    // so the password is set on an empty credential instead.
    let credential = PasswordCredential::new()?;
    credential.SetPassword(&HSTRING::from(password.as_str()))?;
    Ok(credential)
}

fn join_adapter(
    request: &WifiConnectRequest<'_>,
    native: Option<&(DOT11_SSID, WlanClient)>,
    limits: &Limits<'_>,
) -> Attempt {
    // Without a key, WinRT cannot be told the name of a hidden network.
    if request.hidden && request.password.is_empty() {
        return Attempt::new(WifiConnectOutcome::NotFound);
    }
    let Some(_com) = com_apartment() else {
        return Attempt::new(WifiConnectOutcome::Unavailable);
    };
    let adapters = match wifi_adapters() {
        Ok(adapters) => adapters,
        Err(WifiAccess::Denied) => return Attempt::new(WifiConnectOutcome::LocationDenied),
        Err(_) => return Attempt::new(WifiConnectOutcome::Unavailable),
    };
    let credential = if request.password.is_empty() {
        None
    } else {
        match password_credential(request.password) {
            Ok(credential) => Some(credential),
            Err(error) => return attempt_from_error(&error),
        }
    };
    let ssid = HSTRING::from(request.ssid);
    let mut last = Attempt::new(WifiConnectOutcome::NotFound);
    for pass in 0..LIST_PASSES {
        if pass > 0 {
            for adapter in &adapters {
                if let Some(refusal) = limits.refusal() {
                    return more_informative(last, refusal);
                }
                scan(adapter, limits);
            }
        }
        let mut found = list_candidates(&adapters, request);
        if pass > 0 && found.is_empty() {
            // Results can lag behind the end of the scan.
            let _ = poll_until(
                || {
                    found = list_candidates(&adapters, request);
                    found.is_empty()
                },
                LIST_TIMEOUT,
                LIST_POLL,
                limits,
            );
        }
        let candidates: Vec<Candidate> = found.iter().map(|(candidate, _)| *candidate).collect();
        let order = match rank_candidates(&candidates, credential.is_some(), request.hidden) {
            Ok(order) => order,
            Err(WifiConnectOutcome::NotFound) => continue,
            Err(outcome) => return Attempt::new(outcome),
        };
        for index in order {
            if let Some(refusal) = limits.refusal() {
                return more_informative(last, refusal);
            }
            let (candidate, network) = &found[index];
            let adapter = &adapters[candidate.adapter];
            let saved = native.and_then(|(ssid, client)| snapshot_profile(client, adapter, ssid));
            let attempt = join_candidate(
                adapter,
                network,
                credential.as_ref(),
                &ssid,
                request.hidden,
                limits,
            );
            if attempt.outcome != WifiConnectOutcome::Connected
                && let Some(saved) = saved
            {
                saved.restore();
            }
            if !attempt.outcome.tries_next() {
                return attempt;
            }
            last = more_informative(last, attempt);
        }
        // Only a stale entry justifies another scan.
        if last.outcome != WifiConnectOutcome::NotFound {
            break;
        }
    }
    last
}

/// Asks for fresh results. They are read from the network list, so a scan that
/// fails or takes too long is no error.
fn scan(adapter: &WiFiAdapter, limits: &Limits<'_>) {
    let Ok(scan) = adapter.ScanAsync() else {
        return;
    };
    let wait = poll_until(
        || scan.Status() == Ok(AsyncStatus::Started),
        WIFI_TIMEOUT,
        POLL,
        limits,
    );
    if wait != Wait::Settled {
        let _ = scan.Cancel();
    }
}

/// WinRT does not say what it saves for a join that fails, so the profile is
/// compared through the WLAN service.
fn snapshot_profile<'a>(
    client: &'a WlanClient,
    adapter: &WiFiAdapter,
    ssid: &DOT11_SSID,
) -> Option<ProfileSnapshot<'a>> {
    let id = adapter.NetworkAdapter().ok()?.NetworkAdapterId().ok()?;
    let interface = GUID {
        data1: id.data1,
        data2: id.data2,
        data3: id.data3,
        data4: id.data4,
    };
    Some(client.snapshot_profile(interface, ssid))
}

fn list_candidates(
    adapters: &[WiFiAdapter],
    request: &WifiConnectRequest<'_>,
) -> Vec<(Candidate, WiFiAvailableNetwork)> {
    let mut found = Vec::new();
    for (adapter, source) in adapters.iter().enumerate() {
        for network in collect_available_networks(source) {
            let named = network.Ssid().is_ok_and(|ssid| {
                if request.hidden {
                    ssid.to_string().trim().is_empty()
                } else {
                    ssid == request.ssid
                }
            });
            if !named
                || network.IsWiFiDirect().unwrap_or(false)
                || network.NetworkKind() == Ok(WiFiNetworkKind::Adhoc)
            {
                continue;
            }
            let auth = network
                .SecuritySettings()
                .and_then(|settings| settings.NetworkAuthenticationType())
                .unwrap_or(NetworkAuthenticationType::Unknown);
            let signal = network
                .NetworkRssiInDecibelMilliwatts()
                .map_or(i32::MIN, |dbm| dbm as i32);
            found.push((
                Candidate {
                    adapter,
                    auth,
                    signal,
                },
                network,
            ));
        }
    }
    found
}

/// A join started through a WinRT adapter.
struct AdapterJoin<'a> {
    adapter: &'a WiFiAdapter,
    operation: IAsyncOperation<WiFiConnectionResult>,
    ssid: &'a HSTRING,
}

impl PendingJoin for AdapterJoin<'_> {
    fn result(&self) -> Option<Attempt> {
        if self.operation.Status() == Ok(AsyncStatus::Started) {
            return None;
        }
        let status = self
            .operation
            .GetResults()
            .and_then(|result| result.ConnectionStatus());
        Some(match status {
            Ok(status) => Attempt {
                outcome: outcome_from_status(status),
                code: status.0 as u32,
            },
            Err(error) => attempt_from_error(&error),
        })
    }

    fn is_linked(&self) -> bool {
        adapter_ssid(self.adapter).is_some_and(|current| current == *self.ssid)
    }

    fn abandon(&self) {
        // Cancelling may only end the wait, so the adapter is told as well.
        let _ = self.operation.Cancel();
        let _ = self.adapter.Disconnect();
    }
}

fn join_candidate(
    adapter: &WiFiAdapter,
    network: &WiFiAvailableNetwork,
    credential: Option<&PasswordCredential>,
    ssid: &HSTRING,
    hidden: bool,
    limits: &Limits<'_>,
) -> Attempt {
    let reconnect = WiFiReconnectionKind::Automatic;
    let operation = match credential {
        Some(credential) if hidden => {
            adapter.ConnectWithPasswordCredentialAndSsidAsync(network, reconnect, credential, ssid)
        }
        Some(credential) => {
            adapter.ConnectWithPasswordCredentialAsync(network, reconnect, credential)
        }
        None => adapter.ConnectAsync(network, reconnect),
    };
    let operation = match operation {
        Ok(operation) => operation,
        Err(error) => return attempt_from_error(&error),
    };
    let join = AdapterJoin {
        adapter,
        operation,
        ssid,
    };
    let attempt = finish(&join, POLL, limits);
    if attempt.outcome == WifiConnectOutcome::TimedOut {
        let _ = join.operation.Cancel();
    }
    attempt
}

/// Network this adapter is connected to, whatever carries the internet traffic.
fn adapter_ssid(adapter: &WiFiAdapter) -> Option<HSTRING> {
    let operation = adapter
        .NetworkAdapter()
        .ok()?
        .GetConnectedProfileAsync()
        .ok()?;
    wait_operation(operation, BLUETOOTH_TIMEOUT)?
        .WlanConnectionProfileDetails()
        .ok()?
        .GetConnectedSsid()
        .ok()
}

fn attempt_from_error(error: &windows::core::Error) -> Attempt {
    let code = error.code().0;
    Attempt {
        outcome: if code == E_ACCESSDENIED {
            WifiConnectOutcome::LocationDenied
        } else {
            WifiConnectOutcome::Failed
        },
        code: code as u32,
    }
}

const fn outcome_from_status(status: WiFiConnectionStatus) -> WifiConnectOutcome {
    match status {
        WiFiConnectionStatus::Success => WifiConnectOutcome::Connected,
        WiFiConnectionStatus::AccessRevoked => WifiConnectOutcome::LocationDenied,
        WiFiConnectionStatus::InvalidCredential => WifiConnectOutcome::WrongPassword,
        WiFiConnectionStatus::NetworkNotAvailable => WifiConnectOutcome::NotFound,
        WiFiConnectionStatus::Timeout => WifiConnectOutcome::TimedOut,
        WiFiConnectionStatus::UnsupportedAuthenticationProtocol => WifiConnectOutcome::Unsupported,
        _ => WifiConnectOutcome::Failed,
    }
}

// Native WLAN service ---------------------------------------------------------

/// Joins a network without a saved profile through the WLAN service.
fn join_service(
    client: &WlanClient,
    ssid: &DOT11_SSID,
    request: &WifiConnectRequest<'_>,
    limits: &Limits<'_>,
) -> Attempt {
    if request.hidden {
        return join_service_hidden(client, ssid, request, limits);
    }
    let mut listed = networks_named(client, ssid);
    if listed.as_ref().is_ok_and(Vec::is_empty) {
        client.request_scan();
        let wait = poll_until(
            || {
                listed = networks_named(client, ssid);
                listed.as_ref().is_ok_and(Vec::is_empty)
            },
            LIST_TIMEOUT,
            LIST_POLL,
            limits,
        );
        if wait == Wait::Cancelled {
            return Attempt::new(WifiConnectOutcome::Superseded);
        }
    }
    let listed = match listed {
        Ok(listed) => listed,
        Err(code) => {
            return Attempt {
                outcome: if code == ERROR_ACCESS_DENIED {
                    WifiConnectOutcome::LocationDenied
                } else {
                    WifiConnectOutcome::Unavailable
                },
                code,
            };
        }
    };
    let mut last = Attempt::new(WifiConnectOutcome::NotFound);
    for (interface, network) in &listed {
        let auth = network.dot11DefaultAuthAlgorithm;
        let attempt = if let Some(security) =
            ProfileSecurity::from_dot11(auth, network.dot11DefaultCipherAlgorithm)
        {
            join_new_profile(client, interface, ssid, security, request, limits)
        } else if wifi_sign_in_from_dot11(auth, network.bSecurityEnabled != 0) == WifiSignIn::Open
            && request.password.is_empty()
        {
            let profile = JoinProfile::Open { hidden: false };
            client.join(interface, ssid, &profile, limits)
        } else {
            Attempt::new(WifiConnectOutcome::Unsupported)
        };
        if !attempt.outcome.tries_next() {
            return attempt;
        }
        last = more_informative(last, attempt);
    }
    last
}

/// A hidden network lists no security, so the personal types are tried in turn.
fn join_service_hidden(
    client: &WlanClient,
    ssid: &DOT11_SSID,
    request: &WifiConnectRequest<'_>,
    limits: &Limits<'_>,
) -> Attempt {
    let interfaces = match client.interfaces() {
        Ok(interfaces) => interfaces,
        Err(code) => {
            return Attempt {
                outcome: WifiConnectOutcome::Unavailable,
                code,
            };
        }
    };
    let mut last = Attempt::new(WifiConnectOutcome::Unavailable);
    for interface in &interfaces {
        if request.password.is_empty() {
            let profile = JoinProfile::Open { hidden: true };
            let attempt = client.join(interface, ssid, &profile, limits);
            if !attempt.outcome.tries_next() {
                return attempt;
            }
            last = more_informative(last, attempt);
            continue;
        }
        for security in ProfileSecurity::HIDDEN {
            let attempt = join_new_profile(client, interface, ssid, security, request, limits);
            if !attempt.outcome.tries_next() {
                return attempt;
            }
            last = more_informative(last, attempt);
        }
    }
    last
}

/// Joins with a one-time profile and saves it only after it has worked, so a
/// mistyped password never becomes a saved network.
fn join_new_profile(
    client: &WlanClient,
    interface: &GUID,
    ssid: &DOT11_SSID,
    security: ProfileSecurity,
    request: &WifiConnectRequest<'_>,
    limits: &Limits<'_>,
) -> Attempt {
    if security.needs_key() && request.password.is_empty() {
        return Attempt::new(WifiConnectOutcome::PasswordRequired);
    }
    let Some(xml) = ProfileXml::new(ssid, security, request.password, request.hidden) else {
        return Attempt::new(WifiConnectOutcome::WrongPassword);
    };
    let profile = JoinProfile::Temporary(&xml);
    let attempt = client.join(interface, ssid, &profile, limits);
    if attempt.outcome == WifiConnectOutcome::Connected
        && let Err(code) = client.save_profile(interface, ssid, &xml)
    {
        // The link is up; the system will only not reconnect to it by itself.
        opentaskbar_core::log::event("WiFiProfileSave", &[("code", format!("{code:#x}"))]);
    }
    attempt
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [WifiConnectOutcome; 11] = [
        WifiConnectOutcome::Connected,
        WifiConnectOutcome::Superseded,
        WifiConnectOutcome::WrongPassword,
        WifiConnectOutcome::PasswordRequired,
        WifiConnectOutcome::NotFound,
        WifiConnectOutcome::TimedOut,
        WifiConnectOutcome::LocationDenied,
        WifiConnectOutcome::Blocked,
        WifiConnectOutcome::Unsupported,
        WifiConnectOutcome::Unavailable,
        WifiConnectOutcome::Failed,
    ];

    fn candidate(adapter: usize, auth: NetworkAuthenticationType, signal: i32) -> Candidate {
        Candidate {
            adapter,
            auth,
            signal,
        }
    }

    #[test]
    fn credential_with_only_a_password_is_accepted() {
        // Regression: the three-argument constructor refuses an empty user name,
        // which made every password join fail before a request was sent.
        let _com = com_apartment();
        let credential = password_credential(&WifiPassword::from("example-key".to_owned()))
            .expect("credential without a user name");
        assert_eq!(credential.Password().unwrap(), "example-key");
    }

    #[test]
    fn password_is_wiped_and_never_printed() {
        let mut password = WifiPassword::from("example-key".to_owned());
        assert!(!format!("{password:?}").contains("example"));
        password.clear();
        assert!(password.is_empty());
        assert_eq!(password.as_str(), "");
    }

    #[test]
    fn strongest_access_point_is_tried_once_per_adapter_and_security() {
        let auth = NetworkAuthenticationType::RsnaPsk;
        let sae = NetworkAuthenticationType::Wpa3Sae;
        let candidates = [
            candidate(0, auth, -80),
            candidate(0, auth, -45),
            candidate(1, auth, -60),
            candidate(0, sae, -50),
        ];
        assert_eq!(rank_candidates(&candidates, true, false), Ok(vec![1, 3, 2]));
    }

    #[test]
    fn typed_password_never_goes_to_an_open_or_enterprise_twin() {
        let candidates = [
            candidate(0, NetworkAuthenticationType::Open80211, -30),
            candidate(0, NetworkAuthenticationType::Rsna, -35),
            candidate(0, NetworkAuthenticationType::RsnaPsk, -70),
        ];
        assert_eq!(rank_candidates(&candidates, true, false), Ok(vec![2]));
        assert_eq!(rank_candidates(&candidates, false, false), Ok(vec![0]));
    }

    #[test]
    fn missing_candidates_name_the_reason() {
        let password = [candidate(0, NetworkAuthenticationType::RsnaPsk, -50)];
        let enterprise = [candidate(0, NetworkAuthenticationType::Rsna, -50)];
        assert_eq!(
            rank_candidates(&password, false, false),
            Err(WifiConnectOutcome::PasswordRequired)
        );
        assert_eq!(
            rank_candidates(&enterprise, true, false),
            Err(WifiConnectOutcome::Unsupported)
        );
        assert_eq!(
            rank_candidates(&[], true, false),
            Err(WifiConnectOutcome::NotFound)
        );
    }

    #[test]
    fn hidden_access_points_are_bounded_but_not_merged() {
        let auth = NetworkAuthenticationType::RsnaPsk;
        let candidates = [
            candidate(0, auth, -90),
            candidate(0, auth, -40),
            candidate(0, auth, -60),
            candidate(0, auth, -50),
        ];
        assert_eq!(rank_candidates(&candidates, true, true), Ok(vec![1, 3, 2]));
    }

    #[test]
    fn adapter_status_becomes_a_typed_outcome() {
        for (status, outcome) in [
            (WiFiConnectionStatus::Success, WifiConnectOutcome::Connected),
            (
                WiFiConnectionStatus::InvalidCredential,
                WifiConnectOutcome::WrongPassword,
            ),
            (
                WiFiConnectionStatus::NetworkNotAvailable,
                WifiConnectOutcome::NotFound,
            ),
            (WiFiConnectionStatus::Timeout, WifiConnectOutcome::TimedOut),
            (
                WiFiConnectionStatus::AccessRevoked,
                WifiConnectOutcome::LocationDenied,
            ),
            (
                WiFiConnectionStatus::UnsupportedAuthenticationProtocol,
                WifiConnectOutcome::Unsupported,
            ),
            (
                WiFiConnectionStatus::UnspecifiedFailure,
                WifiConnectOutcome::Failed,
            ),
        ] {
            assert_eq!(outcome_from_status(status), outcome);
        }
    }

    #[test]
    fn definite_answers_end_the_search() {
        for outcome in ALL {
            // Falling back is only useful where another try is. Denied WinRT access
            // rules out every adapter, but not the WLAN service.
            let continues = outcome.tries_next() || outcome == WifiConnectOutcome::LocationDenied;
            assert!(continues || !outcome.falls_back_to_native());
        }
        assert!(!WifiConnectOutcome::WrongPassword.tries_next());
        assert!(!WifiConnectOutcome::Superseded.tries_next());
        assert!(WifiConnectOutcome::LocationDenied.falls_back_to_native());
        assert!(WifiConnectOutcome::Unavailable.falls_back_to_native());
        // The adapter did try; the service would only repeat the wait.
        assert!(!WifiConnectOutcome::TimedOut.falls_back_to_native());
    }

    #[test]
    fn later_attempt_does_not_hide_a_better_reason() {
        let attempt = Attempt::new;
        let merged = |a, b| more_informative(attempt(a), attempt(b)).outcome;
        use WifiConnectOutcome::{
            Connected, LocationDenied, NotFound, TimedOut, Unavailable, Unsupported, WrongPassword,
        };
        assert_eq!(merged(Unsupported, NotFound), Unsupported);
        assert_eq!(merged(TimedOut, Unavailable), TimedOut);
        assert_eq!(merged(Unavailable, NotFound), NotFound);
        assert_eq!(merged(NotFound, WrongPassword), WrongPassword);
        assert_eq!(merged(NotFound, Connected), Connected);
        // A service that finds nothing either does not hide the denied access.
        assert_eq!(merged(LocationDenied, NotFound), LocationDenied);
        assert_eq!(merged(LocationDenied, Connected), Connected);
    }

    #[test]
    fn rejected_saved_key_asks_for_a_password() {
        assert_eq!(
            without_password(WifiConnectOutcome::WrongPassword),
            WifiConnectOutcome::PasswordRequired
        );
        assert_eq!(
            without_password(WifiConnectOutcome::TimedOut),
            WifiConnectOutcome::TimedOut
        );
    }
}
