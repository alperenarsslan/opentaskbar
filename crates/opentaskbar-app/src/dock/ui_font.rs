//! Brings back a downloaded UI font whose files are missing or damaged.
//!
//! The dock starts with the bundled font in that case. A background thread then
//! makes a few attempts and asks the docks to reload once the files are there.
//! With complete files on disk nothing here touches the network.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use opentaskbar_core::google_fonts;
use opentaskbar_core::settings::DockSettings;
use opentaskbar_core::threads::StopSignal;

use crate::design::fonts;

/// Wait before each attempt. The network is often not up yet right after sign-in.
const ATTEMPT_DELAYS: [Duration; 4] = [
    Duration::ZERO,
    Duration::from_secs(30),
    Duration::from_mins(2),
    Duration::from_mins(10),
];

/// Stops one restore: `stopped` ends a running download, `wake` a waiting thread.
#[derive(Default)]
struct Cancel {
    stopped: AtomicBool,
    wake: StopSignal,
}

impl Cancel {
    fn request(&self) {
        self.stopped.store(true, Ordering::Release);
        self.wake.request();
    }
}

struct Restore {
    family: &'static str,
    cancel: Arc<Cancel>,
}

static CURRENT: Mutex<Option<Restore>> = Mutex::new(None);

/// Checks the selected family after its settings were applied. Every dock calls
/// this on every reload; one family gets one series of attempts until the user
/// selects something else.
pub(crate) fn restore_missing(settings: &DockSettings) {
    let wanted = fonts::downloadable_family(&settings.ui_font_family);
    let started = {
        let mut current = CURRENT.lock().unwrap_or_else(PoisonError::into_inner);
        replace_restore(&mut current, wanted)
    };
    let Some((family, cancel)) = started else {
        return;
    };
    let loaded = fonts::uses_family(family);
    let spawned = std::thread::Builder::new()
        .name("ui-font-restore".to_owned())
        .spawn(move || run(family, &cancel, loaded));
    if let Err(error) = spawned {
        opentaskbar_core::log::warn(format!("Could not start the font restore: {error}"));
    }
}

/// Makes `wanted` the family being restored and cancels a different one. Returns
/// the new restore, or `None` when nothing has to start.
fn replace_restore(
    current: &mut Option<Restore>,
    wanted: Option<&'static str>,
) -> Option<(&'static str, Arc<Cancel>)> {
    if current.as_ref().map(|restore| restore.family) == wanted {
        return None;
    }
    if let Some(previous) = current.take() {
        previous.cancel.request();
    }
    let family = wanted?;
    let cancel = Arc::new(Cancel::default());
    *current = Some(Restore {
        family,
        cancel: Arc::clone(&cancel),
    });
    Some((family, cancel))
}

fn run(family: &'static str, cancel: &Cancel, loaded: bool) {
    // Offline attempts end at once instead of waiting for a connection.
    let _scope = opentaskbar_platform::connectivity::background_scope(true);
    let stored = || !google_fonts::needs_download(&google_fonts::store_dir(), family);
    if stored() {
        // Another process finished the download after the dock had looked.
        if !loaded {
            opentaskbar_settings::notify_docks_reload();
        }
        return;
    }
    let restored = attempt(
        &ATTEMPT_DELAYS,
        &mut |delay| cancel.wake.wait_timeout(delay),
        &mut || {
            stored()
                || opentaskbar_platform::google_fonts::download(family, &cancel.stopped)
                    .inspect_err(|error| {
                        opentaskbar_core::log::warn(format!(
                            "Could not restore the font {family}: {error}"
                        ));
                    })
                    .is_ok()
        },
    );
    if restored {
        opentaskbar_settings::notify_docks_reload();
    }
}

/// Runs `restore` until it succeeds. `wait` returns `true` when the restore was
/// cancelled, which ends the series.
fn attempt(
    delays: &[Duration],
    wait: &mut dyn FnMut(Duration) -> bool,
    restore: &mut dyn FnMut() -> bool,
) -> bool {
    delays.iter().any(|delay| !wait(*delay) && restore())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_family_starts_one_series_until_the_selection_changes() {
        let mut current = None;
        let (family, first) = replace_restore(&mut current, Some("Roboto")).expect("first restore");
        assert_eq!(family, "Roboto");
        assert!(replace_restore(&mut current, Some("Roboto")).is_none());
        assert!(!first.stopped.load(Ordering::Acquire));

        let (family, second) = replace_restore(&mut current, Some("Lato")).expect("new selection");
        assert_eq!(family, "Lato");
        assert!(first.stopped.load(Ordering::Acquire));
        assert!(first.wake.is_requested());

        assert!(replace_restore(&mut current, None).is_none());
        assert!(second.stopped.load(Ordering::Acquire));
        assert!(replace_restore(&mut current, Some("Lato")).is_some());
    }

    #[test]
    fn attempts_are_bounded() {
        let mut waits = Vec::new();
        let mut attempts = 0;
        let restored = attempt(
            &ATTEMPT_DELAYS,
            &mut |delay| {
                waits.push(delay);
                false
            },
            &mut || {
                attempts += 1;
                false
            },
        );
        assert!(!restored);
        assert_eq!(waits, ATTEMPT_DELAYS);
        assert_eq!(attempts, ATTEMPT_DELAYS.len());
    }

    #[test]
    fn attempts_stop_after_success() {
        let mut attempts = 0;
        assert!(attempt(&ATTEMPT_DELAYS, &mut |_| false, &mut || {
            attempts += 1;
            attempts == 2
        }));
        assert_eq!(attempts, 2);
    }

    #[test]
    fn a_cancelled_series_does_not_download_again() {
        let mut waits = 0;
        let mut attempts = 0;
        // Cancelled while waiting for the second attempt; the flag is sticky.
        let restored = attempt(
            &ATTEMPT_DELAYS,
            &mut |_| {
                waits += 1;
                waits > 1
            },
            &mut || {
                attempts += 1;
                false
            },
        );
        assert!(!restored);
        assert_eq!(attempts, 1);
    }
}
