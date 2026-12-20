//! Brings the app that plays the current media to the front.

use crate::widgets::{media_ext, telemetry};
use opentaskbar_platform::{core_audio, pins};
use opentaskbar_shell::tracker::{self, RunningWindow};

/// Opens the player of `snapshot` off the UI thread: reading window lists, audio
/// sessions and browser tabs all wait on other processes.
pub fn open(snapshot: &telemetry::MediaSessionSnapshot) {
    let source = snapshot.source_app_id.clone();
    let title = snapshot.title.trim().to_owned();
    if source.trim().is_empty() || title.is_empty() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("opentaskbar-media-source".to_owned())
        .spawn(move || open_source(&source, &title));
    if let Err(error) = spawned {
        opentaskbar_core::log::warn(format!("Media source worker spawn failed: {error}"));
    }
}

fn open_source(source: &str, title: &str) {
    let windows = tracker::enumerate_windows();
    let candidates = source_windows(&windows, source);
    // A browser names only its active tab, so a song in another tab is found by
    // asking each window for its tabs.
    let playing = candidates
        .iter()
        .find(|window| window.title.contains(title))
        .or_else(|| {
            candidates
                .iter()
                .find(|window| media_ext::select_tab_with_title(window.hwnd, title))
        })
        .or(candidates.first());
    if let Some(window) = playing {
        tracker::activate_window_verified(window.hwnd, window.pid);
    } else if let Some(target) = launch_target(source) {
        // A player hidden in the tray shows its window again when it is started twice.
        pins::launch(target);
    } else {
        opentaskbar_core::log::warn("The app playing media could not be found");
    }
}

/// Windows of the app `source` names, exact app id matches first.
fn source_windows<'a>(windows: &'a [RunningWindow], source: &str) -> Vec<&'a RunningWindow> {
    let mut matches: Vec<_> = windows
        .iter()
        .filter_map(|window| {
            let aumid = (!window.aumid.is_empty()).then_some(window.aumid.as_str());
            let score = core_audio::match_score(&window.exe_path, aumid, source, None);
            (score > 0).then_some((score, window))
        })
        .collect();
    matches.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    matches.into_iter().map(|(_, window)| window).collect()
}

fn launch_target(source: &str) -> Option<String> {
    if source.contains('!') {
        return Some(format!("shell:AppsFolder\\{source}"));
    }
    let session = core_audio::find_app_session(&core_audio::list_app_sessions(), source)?;
    telemetry::process_image_path(session.process_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(hwnd: usize, exe_path: &str, aumid: &str) -> RunningWindow {
        RunningWindow {
            hwnd,
            pid: 1,
            title: String::new(),
            exe_path: exe_path.to_owned(),
            aumid: aumid.to_owned(),
            is_foreground: false,
        }
    }

    fn handles(windows: &[RunningWindow], source: &str) -> Vec<usize> {
        source_windows(windows, source)
            .iter()
            .map(|window| window.hwnd)
            .collect()
    }

    #[test]
    fn only_windows_of_the_playing_app_are_candidates() {
        let windows = [
            window(1, r"C:\Apps\Code.exe", ""),
            window(2, r"C:\Apps\chrome.exe", "Chrome"),
            window(3, r"C:\Apps\Spotify.exe", ""),
        ];
        assert_eq!(handles(&windows, "Spotify.exe"), [3]);
        assert_eq!(handles(&windows, "Deezer.exe"), [0usize; 0]);
    }

    #[test]
    fn the_exact_app_id_comes_before_other_windows_of_the_same_program() {
        let windows = [
            window(1, r"C:\Apps\chrome.exe", "Chrome"),
            window(2, r"C:\Apps\chrome.exe", "Chrome.UserData.Profile1"),
        ];
        assert_eq!(handles(&windows, "Chrome.UserData.Profile1"), [2, 1]);
    }
}
