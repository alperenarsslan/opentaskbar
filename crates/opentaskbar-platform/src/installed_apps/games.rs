//! Installed games the shell app list cannot offer as apps.
//!
//! Launchers register their games as internet shortcuts (`steam://rungameid/…`),
//! which the app list reports like web links, or without any Start menu entry.

use std::path::Path;

use opentaskbar_core::log;
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY, RRF_RT_REG_SZ,
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
};

use super::{AppIdentityKeys, InstalledApp, programs_folders, visit_start_menu_files};
use crate::win32_helpers::wide;

/// Link schemes game launchers register to start one game.
const GAME_LINK_SCHEMES: &[&str] = &[
    "steam",
    "com.epicgames.launcher",
    "link2ea",
    "origin",
    "origin2",
    "uplay",
    "battlenet",
    "goggalaxy",
];
const UNINSTALL_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
const STEAM_KEY_PREFIX: &str = "Steam App ";
/// Internet shortcuts are a few lines long; anything larger is something else.
const MAX_SHORTCUT_BYTES: u64 = 64 * 1024;

/// Games from the Start menu's internet shortcuts and from Steam's installed games.
/// Blocking: reads the registry and the Start menu folders.
pub(super) fn installed_games() -> Vec<InstalledApp> {
    let mut games = Vec::new();
    for folder in programs_folders() {
        visit_start_menu_files(Path::new(&folder), "url", &mut |path| {
            games.extend(shortcut_game(path));
        });
    }
    for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
        games.extend(steam_games(view));
    }
    games
}

fn game(name: &str, link: &str, icon_source: &str) -> InstalledApp {
    InstalledApp {
        name: name.to_owned(),
        launch_spec: link.to_owned(),
        icon_source: icon_source.to_owned(),
        identity: AppIdentityKeys::default(),
    }
}

fn shortcut_game(path: &Path) -> Option<InstalledApp> {
    if path.metadata().ok()?.len() > MAX_SHORTCUT_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let link = game_link(&String::from_utf8_lossy(&bytes))?.to_owned();
    // The shell draws the shortcut file with the game's own icon.
    Some(game(path.file_stem()?.to_str()?, &link, path.to_str()?))
}

/// The launcher link of an internet shortcut; `None` for web pages.
fn game_link(shortcut: &str) -> Option<&str> {
    let link = shortcut.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        key.trim().eq_ignore_ascii_case("URL").then(|| value.trim())
    })?;
    let (scheme, _) = link.split_once(':')?;
    GAME_LINK_SCHEMES
        .iter()
        .any(|known| known.eq_ignore_ascii_case(scheme))
        .then_some(link)
}

/// The app id in the name of a Steam game's uninstall key (`Steam App 1172470`).
fn steam_app_id(key: &str) -> Option<&str> {
    key.strip_prefix(STEAM_KEY_PREFIX)
        .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Steam games registered in one registry view.
fn steam_games(view: u32) -> Vec<InstalledApp> {
    let mut games = Vec::new();
    let path = wide(UNINSTALL_KEY);
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: the path is NUL-terminated and `key` is a writable output.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            path.as_ptr(),
            0,
            KEY_READ | view,
            &raw mut key,
        )
    };
    if status != ERROR_SUCCESS {
        log::warn(format!(
            "Installed games: uninstall list unreadable ({status})."
        ));
        return games;
    }
    for index in 0.. {
        // Registry key names hold at most 255 characters.
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        // SAFETY: `name` holds `len` UTF-16 units and the unused outputs are null.
        let status = unsafe {
            RegEnumKeyExW(
                key,
                index,
                name.as_mut_ptr(),
                &raw mut len,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            break;
        }
        let subkey = String::from_utf16_lossy(&name[..len as usize]);
        if let Some(id) = steam_app_id(&subkey)
            && let Some(title) = read_string(key, &subkey, "DisplayName")
        {
            let icon = read_string(key, &subkey, "DisplayIcon").unwrap_or_default();
            games.push(game(&title, &format!("steam://rungameid/{id}"), &icon));
        }
    }
    // SAFETY: `key` was opened above and is closed once.
    unsafe { RegCloseKey(key) };
    games
}

fn read_string(parent: HKEY, subkey: &str, value: &str) -> Option<String> {
    let (subkey, value) = (wide(subkey), wide(value));
    let mut buffer = [0u16; 1024];
    let mut size = size_of_val(&buffer) as u32;
    // SAFETY: both names are NUL-terminated and `size` is the byte length of `buffer`,
    // which RegGetValueW NUL-terminates.
    let status = unsafe {
        RegGetValueW(
            parent,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &raw mut size,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let end = buffer.iter().position(|&unit| unit == 0)?;
    let text = String::from_utf16_lossy(&buffer[..end]).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_launcher_links_are_games() {
        let steam = "[{000214A0-0000-0000-C000-000000000046}]\r\nProp3=19,0\r\n\
                     [InternetShortcut]\r\nIDList=\r\nIconIndex=0\r\n\
                     URL=steam://rungameid/1172470\r\nIconFile=C:\\Steam\\games\\a.ico\r\n";
        assert_eq!(game_link(steam), Some("steam://rungameid/1172470"));
        assert_eq!(
            game_link("[InternetShortcut]\nurl = com.epicgames.launcher://apps/x?action=launch"),
            Some("com.epicgames.launcher://apps/x?action=launch")
        );
        for other in [
            "[InternetShortcut]\r\nURL=https://support.steampowered.com/",
            "[InternetShortcut]\r\nURL=file:///C:/readme.html",
            "[InternetShortcut]\r\nIconFile=steam://rungameid/1",
            "",
        ] {
            assert_eq!(game_link(other), None, "{other}");
        }
    }

    #[test]
    fn steam_uninstall_keys_name_the_app_id() {
        assert_eq!(steam_app_id("Steam App 1172470"), Some("1172470"));
        for other in ["Steam", "Steam App ", "Steam App x1", "{1172470}"] {
            assert_eq!(steam_app_id(other), None, "{other}");
        }
    }

    #[test]
    fn start_menu_game_shortcuts_become_searchable_apps() {
        let root = std::env::temp_dir().join(format!("ot-games-{}", std::process::id()));
        let folder = root.join("Steam");
        std::fs::create_dir_all(&folder).expect("test folder");
        let write = |name: &str, url: &str| {
            std::fs::write(
                folder.join(name),
                format!("[InternetShortcut]\r\nURL={url}\r\n"),
            )
            .expect("test shortcut");
        };
        write("Apex Legends.url", "steam://rungameid/1172470");
        write(
            "Steam Support Center.url",
            "https://support.steampowered.com/",
        );
        let mut games = Vec::new();
        visit_start_menu_files(&root, "url", &mut |path| games.extend(shortcut_game(path)));
        std::fs::remove_dir_all(&root).expect("test folder is removed");
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].name, "Apex Legends");
        assert_eq!(games[0].launch_spec, "steam://rungameid/1172470");
        assert!(games[0].icon_source.ends_with("Apex Legends.url"));
    }
}
