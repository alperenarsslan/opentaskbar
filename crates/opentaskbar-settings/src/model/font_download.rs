//! Downloading a UI font family from the picker.
//!
//! The setting only changes after the files are stored and loaded, so a failed or
//! superseded download leaves the previous font and the previous value in place.

use crate::*;
use opentaskbar_core::google_fonts;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FontDownloadPhase {
    #[default]
    Idle,
    Downloading(&'static str),
    Failed(&'static str),
}

/// Identifies one started download. Only the newest one may change anything.
#[derive(Clone, Debug)]
pub(crate) struct FontDownloadTicket {
    family: &'static str,
    generation: u64,
    cancelled: Arc<AtomicBool>,
}

#[derive(Debug, Default)]
pub(crate) struct FontDownloads {
    phase: FontDownloadPhase,
    generation: u64,
    current: Option<Arc<AtomicBool>>,
    /// Families downloaded without a click because the saved choice had no
    /// files. One attempt each: a failure is shown with a retry button.
    restored: Vec<&'static str>,
    /// Value of `ui_font_family` the renderer was last set up for.
    applied: Option<String>,
    /// Catalog families that are not installed, in picker order.
    offered: Vec<&'static str>,
    /// The offered families that are already on disk.
    stored: Vec<&'static str>,
}

impl FontDownloads {
    pub(crate) fn new(installed: &[String]) -> Self {
        let installed: HashSet<String> = installed.iter().map(|name| name.to_lowercase()).collect();
        Self {
            offered: google_fonts::CATALOG
                .iter()
                .copied()
                .filter(|family| !installed.contains(&family.to_lowercase()))
                .collect(),
            stored: google_fonts::stored_families(&google_fonts::store_dir()),
            ..Self::default()
        }
    }

    pub(crate) fn phase(&self) -> FontDownloadPhase {
        self.phase
    }

    /// Offered families, each with whether it still has to be downloaded.
    pub(crate) fn offered(&self) -> impl Iterator<Item = (&'static str, bool)> + '_ {
        self.offered
            .iter()
            .map(|family| (*family, !self.stored.contains(family)))
    }

    /// Starts a download and supersedes the one in progress.
    fn begin(&mut self, family: &'static str) -> FontDownloadTicket {
        self.cancel();
        let cancelled = Arc::new(AtomicBool::new(false));
        self.current = Some(Arc::clone(&cancelled));
        self.phase = FontDownloadPhase::Downloading(family);
        FontDownloadTicket {
            family,
            generation: self.generation,
            cancelled,
        }
    }

    /// Stops the download in progress and clears a failure message. Called when
    /// the user picks something else or discards the pending edits.
    pub(crate) fn cancel(&mut self) {
        if let Some(cancelled) = self.current.take() {
            cancelled.store(true, Ordering::Release);
        }
        self.generation = self.generation.wrapping_add(1);
        self.phase = FontDownloadPhase::Idle;
    }

    /// Records a result. `true` when it belongs to the newest download and
    /// succeeded, so the caller should select the family now.
    fn finish(&mut self, ticket: &FontDownloadTicket, succeeded: bool) -> bool {
        // The files are on disk either way, so the picker can stop marking it.
        if succeeded && !self.stored.contains(&ticket.family) {
            self.stored.push(ticket.family);
        }
        if ticket.generation != self.generation {
            return false;
        }
        self.current = None;
        self.phase = if succeeded {
            FontDownloadPhase::Idle
        } else {
            FontDownloadPhase::Failed(ticket.family)
        };
        succeeded
    }

    fn fail(&mut self, family: &'static str) {
        self.stored.retain(|known| *known != family);
        self.phase = FontDownloadPhase::Failed(family);
    }

    /// `true` once per family.
    fn may_restore(&mut self, family: &'static str) -> bool {
        let first = !self.restored.contains(&family);
        if first {
            self.restored.push(family);
        }
        first
    }

    /// `true` when `family` differs from the value the renderer was set up for.
    fn take_change(&mut self, family: &str) -> bool {
        let changed = self.applied.as_deref() != Some(family);
        if changed {
            self.applied = Some(family.to_owned());
        }
        changed
    }
}

impl SettingsView {
    /// Applies a picked catalog family: from disk when it is stored, otherwise
    /// after a background download.
    pub(crate) fn select_google_font(&mut self, family: &'static str, cx: &mut Context<Self>) {
        self.font_downloads.cancel();
        let stored = self.font_downloads.stored.contains(&family);
        if !(stored && self.commit_google_font(family, cx)) {
            self.start_font_download(family, false, cx);
        }
        cx.notify();
    }

    /// Follows changes of `ui_font_family` from every source (picker, undo,
    /// profile, import, Cancel). Cheap when nothing changed: no disk access.
    pub(crate) fn sync_ui_font(&mut self, cx: &mut Context<Self>) {
        if !self
            .font_downloads
            .take_change(&self.settings.ui_font_family)
        {
            return;
        }
        self.font_downloads.cancel();
        fonts::set_selected_family(&self.settings.ui_font_family);
        load_selected_font(cx);
        if let Some(family) = fonts::downloadable_family(&self.settings.ui_font_family)
            && !fonts::uses_family(family)
        {
            if self.font_downloads.may_restore(family) {
                self.start_font_download(family, true, cx);
            } else {
                // Offers a retry instead of requesting the files again.
                self.font_downloads.fail(family);
            }
        }
    }

    fn start_font_download(
        &mut self,
        family: &'static str,
        background: bool,
        cx: &mut Context<Self>,
    ) {
        let ticket = self.font_downloads.begin(family);
        let cancelled = Arc::clone(&ticket.cancelled);
        run_modal_then(
            cx,
            move || {
                let _scope = opentaskbar_platform::connectivity::background_scope(background);
                opentaskbar_platform::google_fonts::download(family, &cancelled)
            },
            move |view, result, cx| {
                if let Err(error) = &result
                    && *error != google_fonts::FontError::Cancelled
                {
                    opentaskbar_core::log::warn(format!(
                        "Could not download the font {family}: {error}"
                    ));
                }
                if view.font_downloads.finish(&ticket, result.is_ok()) {
                    view.commit_google_font(family, cx);
                }
                cx.notify();
            },
        );
    }

    /// Switches to a stored family. When its files turn out to be unusable, the
    /// previous font stays selected and the failure is shown.
    fn commit_google_font(&mut self, family: &'static str, cx: &mut Context<Self>) -> bool {
        fonts::set_selected_family(family);
        if !fonts::uses_family(family) {
            fonts::set_selected_family(&self.settings.ui_font_family);
            self.font_downloads.fail(family);
            return false;
        }
        load_selected_font(cx);
        // Chip previews are cached images; restored files do not change a setting.
        self.widget_previews = None;
        family.clone_into(&mut self.settings.ui_font_family);
        self.font_downloads.take_change(family);
        self.auto_save(cx);
        // The saved choice may have been waiting for these files.
        if self
            .saved_settings
            .ui_font_family
            .eq_ignore_ascii_case(family)
        {
            notify_docks_reload();
        }
        true
    }
}

fn load_selected_font(cx: &mut App) {
    if let Err(error) = fonts::load_downloaded_font(cx) {
        opentaskbar_core::log::warn(format!("Could not load the downloaded font: {error:#}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn downloads(stored: &[&'static str]) -> FontDownloads {
        FontDownloads {
            offered: vec!["Lato", "Roboto"],
            stored: stored.to_vec(),
            ..FontDownloads::default()
        }
    }

    #[test]
    fn successful_download_is_committed_once_and_marked_as_stored() {
        let mut state = downloads(&[]);
        let ticket = state.begin("Roboto");
        assert_eq!(state.phase(), FontDownloadPhase::Downloading("Roboto"));
        assert!(state.finish(&ticket, true));
        assert_eq!(state.phase(), FontDownloadPhase::Idle);
        assert_eq!(
            state.offered().collect::<Vec<_>>(),
            [("Lato", true), ("Roboto", false)]
        );
    }

    #[test]
    fn last_selection_wins_in_any_completion_order() {
        let mut state = downloads(&[]);
        let first = state.begin("Lato");
        let second = state.begin("Roboto");
        assert!(first.cancelled.load(Ordering::Acquire));
        assert!(!second.cancelled.load(Ordering::Acquire));

        // The older download still finishes; it must not be selected.
        assert!(!state.finish(&first, true));
        assert_eq!(state.phase(), FontDownloadPhase::Downloading("Roboto"));
        assert!(state.finish(&second, true));

        // And the other way around.
        let first = state.begin("Lato");
        let second = state.begin("Roboto");
        assert!(state.finish(&second, true));
        assert!(!state.finish(&first, false));
        assert_eq!(state.phase(), FontDownloadPhase::Idle);
    }

    #[test]
    fn choosing_another_font_or_discarding_drops_the_download() {
        let mut state = downloads(&[]);
        let ticket = state.begin("Roboto");
        state.cancel();
        assert!(ticket.cancelled.load(Ordering::Acquire));
        assert_eq!(state.phase(), FontDownloadPhase::Idle);
        assert!(!state.finish(&ticket, true));
        assert!(!state.finish(&ticket, false));
        assert_eq!(state.phase(), FontDownloadPhase::Idle);
    }

    #[test]
    fn failure_is_not_committed_and_can_be_retried() {
        let mut state = downloads(&[]);
        let ticket = state.begin("Roboto");
        assert!(!state.finish(&ticket, false));
        assert_eq!(state.phase(), FontDownloadPhase::Failed("Roboto"));
        assert!(state.offered().all(|(_, missing)| missing));

        let retry = state.begin("Roboto");
        assert_eq!(state.phase(), FontDownloadPhase::Downloading("Roboto"));
        assert!(state.finish(&retry, true));
    }

    #[test]
    fn unusable_stored_files_are_offered_for_download_again() {
        let mut state = downloads(&["Roboto"]);
        state.fail("Roboto");
        assert_eq!(state.phase(), FontDownloadPhase::Failed("Roboto"));
        assert!(state.offered().all(|(_, missing)| missing));
    }

    #[test]
    fn a_missing_saved_family_is_restored_at_most_once() {
        let mut state = downloads(&[]);
        assert!(state.may_restore("Roboto"));
        assert!(!state.may_restore("Roboto"));
        assert!(state.may_restore("Lato"));
    }

    #[test]
    fn renderer_is_updated_only_when_the_setting_changes() {
        let mut state = downloads(&[]);
        assert!(state.take_change(""));
        assert!(!state.take_change(""));
        assert!(state.take_change("Roboto"));
        assert!(!state.take_change("Roboto"));
        assert!(state.take_change(""));
    }

    #[test]
    fn installed_families_are_not_offered_twice() {
        let state = FontDownloads::new(&["roboto".to_owned(), "Arial".to_owned()]);
        assert!(state.offered().all(|(family, _)| family != "Roboto"));
        assert_eq!(
            state.offered().count() + 1,
            google_fonts::CATALOG.len(),
            "every other catalog family stays available"
        );
    }
}
