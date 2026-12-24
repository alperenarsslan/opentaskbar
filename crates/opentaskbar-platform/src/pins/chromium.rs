//! Identity rules for Chromium browsers, whose profiles and installed web apps share one
//! executable and are told apart only by `AppUserModelID`.

use std::path::Path;

fn file_name(exe: &str) -> Option<&str> {
    Path::new(exe.trim()).file_name()?.to_str()
}

/// Chromium-based browsers that share one executable across the main browser, separate
/// profiles, and installed Progressive Web Apps (PWAs).
#[must_use]
pub fn is_chromium_browser_exe(exe: &str) -> bool {
    const BROWSERS: [&str; 8] = [
        "chrome.exe",
        "vivaldi.exe",
        "msedge.exe",
        "brave.exe",
        "opera.exe",
        "chromium.exe",
        "arc.exe",
        "thorium.exe",
    ];
    file_name(exe).is_some_and(|name| BROWSERS.iter().any(|b| name.eq_ignore_ascii_case(b)))
}

/// Whether `exe` starts a Chromium browser or one of its web apps (`chrome_proxy.exe`, ...).
pub(super) fn is_chromium_launcher(exe: &str) -> bool {
    const PROXIES: [&str; 5] = [
        "chrome_proxy.exe",
        "vivaldi_proxy.exe",
        "msedge_proxy.exe",
        "brave_proxy.exe",
        "chromium_proxy.exe",
    ];
    is_chromium_browser_exe(exe)
        || file_name(exe).is_some_and(|name| PROXIES.iter().any(|p| name.eq_ignore_ascii_case(p)))
}

/// Returns `true` when `aumid` identifies a Chromium-installed PWA
/// (e.g. `Vivaldi._crx_<id>`, `Chrome._crx_<id>`, `MSEdge._crx_<id>`).
#[must_use]
pub fn is_chromium_pwa_aumid(aumid: &str) -> bool {
    let bytes = aumid.trim().as_bytes();
    (bytes.len() >= 4 && bytes[..4].eq_ignore_ascii_case(b"crx_"))
        || bytes.windows(6).any(|w| w.eq_ignore_ascii_case(b"._crx_"))
}

/// Whether `aumid` is the one windows of `exe`'s default profile carry.
#[must_use]
pub fn is_default_browser_aumid(exe: &str, aumid: &str) -> bool {
    let is_chrome = file_name(exe).is_some_and(|name| name.eq_ignore_ascii_case("chrome.exe"));
    !is_separate_browser_aumid(aumid) && (!is_chrome || aumid.eq_ignore_ascii_case("chrome"))
}

/// Whether `aumid` names a web app or a non-default profile (`MSEdge.UserData.Profile1`)
/// instead of the browser itself. The default profile carries no profile suffix.
pub(super) fn is_separate_browser_aumid(aumid: &str) -> bool {
    is_chromium_pwa_aumid(aumid) || aumid.to_ascii_lowercase().contains(".userdata.")
}

/// The `AppUserModelID` the browser gives windows of the profile named by a shortcut's
/// `--profile-directory`. `None` for the default profile, web apps, custom data directories
/// and browsers whose base ID is not fixed.
pub(super) fn profile_aumid_from_arguments(exe: &str, arguments: &str) -> Option<String> {
    const SWITCH: &str = "--profile-directory=";
    let base = match file_name(exe)?.to_ascii_lowercase().as_str() {
        "chrome.exe" => "Chrome",
        "msedge.exe" => "MSEdge",
        "brave.exe" => "Brave",
        _ => return None,
    };
    let lower = arguments.to_ascii_lowercase();
    if lower.contains("--user-data-dir") || lower.contains("--app") {
        return None;
    }
    let start = lower.find(SWITCH)?;
    let value = &arguments[start + SWITCH.len()..];
    let directory = if let Some(quoted) = value.strip_prefix('"') {
        quoted.split('"').next()?
    } else if arguments[..start].ends_with('"') {
        value.split('"').next()?
    } else {
        value.split_whitespace().next()?
    };
    // Chromium drops every other character when it builds the ID.
    let profile: String = directory
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.')
        .collect();
    (!profile.is_empty() && !profile.eq_ignore_ascii_case("Default"))
        .then(|| format!("{base}.UserData.{profile}"))
}

/// Splits a `path,index` icon resource as stored in window relaunch properties.
pub(super) fn split_icon_resource(resource: &str) -> (&str, i32) {
    let resource = resource.trim();
    let (path, index) = resource
        .rsplit_once(',')
        .and_then(|(path, index)| Some((path, index.trim().parse().ok()?)))
        .unwrap_or((resource, 0));
    (path.trim().trim_matches('"'), index)
}

#[cfg(test)]
#[path = "../../tests/unit/pins/chromium_tests.rs"]
mod tests;
