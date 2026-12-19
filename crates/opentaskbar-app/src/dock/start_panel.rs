//! The dock's own Start menu: search, dock pins, installed apps and power actions.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use opentaskbar_core::i18n as loc;
use opentaskbar_core::text::fold_search_text;
use opentaskbar_platform::{icon_cache, installed_apps};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{KEYEVENTF_KEYUP, keybd_event};
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::dock::state::DockState;
use crate::dock::{BorderStyle, ContextAction, ShellButton, dynamic_island, run};
use crate::ui::flyout::{
    self, AppTile, FlyoutBlock, FlyoutButton, FlyoutIcon, FlyoutOptions, FlyoutSpec, LiveEvent,
    LiveOutcome, LiveUpdateHandle,
};

const TAG: &str = "start-menu";
const PANEL_WIDTH_DIPS: f32 = 420.0;
const SEARCH_ID: u32 = 1;
const POWER_ID: u32 = 2;
const LOCK_ID: u32 = 3;
const SLEEP_ID: u32 = 4;
const RESTART_ID: u32 = 5;
const SHUT_DOWN_ID: u32 = 6;
const FIRST_PIN_ID: u32 = 100;
const FIRST_APP_ID: u32 = 10_000;
/// Icons arrive in groups, so the first ones show while the rest still load.
const ICON_BATCH: usize = 32;

#[derive(Clone)]
struct StartApp {
    name: String,
    folded_name: String,
    launch_spec: String,
    icon_source: String,
    icon: Option<FlyoutIcon>,
}

type Apps = Arc<Vec<StartApp>>;

/// Installed apps, kept between openings so the menu shows its list at once. Every opening
/// refreshes it in the background.
struct Catalog {
    /// `None` until the first enumeration finished.
    apps: Option<Apps>,
    refreshing: bool,
    /// The panel to repaint; a refresh outlives the panel that started it.
    update: Option<LiveUpdateHandle>,
}

static CATALOG: Mutex<Catalog> = Mutex::new(Catalog {
    apps: None,
    refreshing: false,
    update: None,
});

fn catalog() -> MutexGuard<'static, Catalog> {
    CATALOG.lock().unwrap_or_else(PoisonError::into_inner)
}

fn refresh_catalog(update: LiveUpdateHandle) {
    let known = {
        let mut catalog = catalog();
        catalog.update = Some(update);
        if std::mem::replace(&mut catalog.refreshing, true) {
            return;
        }
        catalog.apps.clone().unwrap_or_default()
    };
    if let Err(error) = std::thread::Builder::new()
        .name("opentaskbar-start-menu".to_owned())
        .spawn(move || {
            load_apps(&known);
            catalog().refreshing = false;
        })
    {
        opentaskbar_core::log::error(format!("Could not start the app list worker: {error}"));
        catalog().refreshing = false;
    }
}

fn load_apps(known: &[StartApp]) {
    let mut apps: Vec<StartApp> = installed_apps::enumerate_installed_apps()
        .into_iter()
        .map(|app| StartApp {
            icon: known
                .iter()
                .find(|known| known.icon_source == app.icon_source)
                .and_then(|known| known.icon.clone()),
            folded_name: fold_search_text(&app.name),
            name: app.name,
            launch_spec: app.launch_spec,
            icon_source: app.icon_source,
        })
        .collect();
    publish(&apps);
    let missing: Vec<usize> = (0..apps.len())
        .filter(|&index| apps[index].icon.is_none())
        .collect();
    for batch in missing.chunks(ICON_BATCH) {
        let sources: Vec<String> = batch
            .iter()
            .map(|&index| apps[index].icon_source.clone())
            .collect();
        let icons = icon_cache::resolve_batch_raw(&sources);
        for &index in batch {
            let app = &mut apps[index];
            app.icon = icons
                .get(&app.icon_source)
                .and_then(Option::as_ref)
                .map(|raw| FlyoutIcon {
                    width: raw.width,
                    height: raw.height,
                    bgra: raw.pixels.to_vec(),
                });
        }
        publish(&apps);
    }
}

fn publish(apps: &[StartApp]) {
    let mut catalog = catalog();
    catalog.apps = Some(Arc::new(apps.to_vec()));
    if let Some(update) = &catalog.update {
        update.notify();
    }
}

/// Indexes of the apps whose name contains every word of `query`, best match first.
fn matching_apps(apps: &[StartApp], query: &str) -> Vec<usize> {
    let query = fold_search_text(query.trim());
    let words: Vec<&str> = query.split_whitespace().collect();
    let mut matches: Vec<(u8, usize)> = apps
        .iter()
        .enumerate()
        .filter(|(_, app)| words.iter().all(|word| app.folded_name.contains(word)))
        .map(|(index, app)| {
            let name = &app.folded_name;
            let rank = if name.starts_with(&query) {
                0
            } else if name
                .split(|ch: char| !ch.is_alphanumeric())
                .any(|part| words.first().is_some_and(|word| part.starts_with(word)))
            {
                1
            } else {
                2
            };
            (rank, index)
        })
        .collect();
    // Stable: equal ranks keep the alphabetical order of the list.
    matches.sort_by_key(|(rank, _)| *rank);
    matches.into_iter().map(|(_, index)| index).collect()
}

struct Pin {
    name: String,
    launch_path: String,
    icon: Option<FlyoutIcon>,
}

/// What one open panel shows.
struct PanelView {
    pins: Vec<Pin>,
    /// The list the row ids refer to; a background refresh replaces it with the next spec.
    apps: Option<Apps>,
    query: String,
    power_open: bool,
}

enum Choice {
    Launch(String),
    Power(ContextAction),
}

impl PanelView {
    fn on_event(&mut self, event: LiveEvent) -> Result<LiveOutcome, Choice> {
        match event {
            LiveEvent::Update => self.apps.clone_from(&catalog().apps),
            LiveEvent::TextChange {
                id: SEARCH_ID,
                text,
            } => self.query = text,
            LiveEvent::TextCommit {
                id: SEARCH_ID,
                text,
            } => {
                let apps = self.apps.as_deref().map_or(&[][..], Vec::as_slice);
                if let Some(&best) = matching_apps(apps, &text).first()
                    && !text.trim().is_empty()
                {
                    return Err(Choice::Launch(apps[best].launch_spec.clone()));
                }
                return Ok(LiveOutcome::Unchanged);
            }
            LiveEvent::Click(POWER_ID) => self.power_open = !self.power_open,
            LiveEvent::Click(id) => {
                return self.choice(id).map_or(Ok(LiveOutcome::Unchanged), Err);
            }
            _ => return Ok(LiveOutcome::Unchanged),
        }
        Ok(LiveOutcome::Update(self.spec()))
    }

    fn choice(&self, id: u32) -> Option<Choice> {
        let power = match id {
            LOCK_ID => Some(ContextAction::LockWorkstation),
            SLEEP_ID => Some(ContextAction::SleepComputer),
            RESTART_ID => Some(ContextAction::RestartComputer),
            SHUT_DOWN_ID => Some(ContextAction::ShutDownComputer),
            _ => None,
        };
        if let Some(action) = power {
            return Some(Choice::Power(action));
        }
        let launch = if let Some(index) = id.checked_sub(FIRST_APP_ID) {
            &self.apps.as_ref()?.get(index as usize)?.launch_spec
        } else {
            let index = id.checked_sub(FIRST_PIN_ID)?;
            &self.pins.get(index as usize)?.launch_path
        };
        Some(Choice::Launch(launch.clone()))
    }

    fn spec(&self) -> FlyoutSpec {
        let mut blocks = vec![
            FlyoutBlock::TextInput {
                id: SEARCH_ID,
                label: format!("\u{E721}{}", loc::t("AppGroupEditorSearchLabel")),
                value: self.query.clone(),
                numeric: false,
                password: false,
                min: 0.0,
                max: 0.0,
            },
            FlyoutBlock::ListStart,
        ];
        let searching = !self.query.trim().is_empty();
        if !searching && !self.pins.is_empty() {
            blocks.push(FlyoutBlock::SectionHeading(loc::t("StartMenuPinned")));
            blocks.push(FlyoutBlock::AppTileGrid(
                (FIRST_PIN_ID..)
                    .zip(&self.pins)
                    .map(|(id, pin)| AppTile {
                        id,
                        title: pin.name.clone(),
                        icon: pin.icon.clone(),
                        running: false,
                    })
                    .collect(),
            ));
            blocks.push(FlyoutBlock::Spacer(6.0));
        }
        if !searching {
            blocks.push(FlyoutBlock::SectionHeading(loc::t("StartMenuAllApps")));
        }
        match self.apps.as_deref() {
            None => blocks.push(FlyoutBlock::Note(loc::t("AppGroupEditorLoading"))),
            Some(apps) => {
                let shown = if searching {
                    matching_apps(apps, &self.query)
                } else {
                    (0..apps.len()).collect()
                };
                if shown.is_empty() {
                    blocks.push(FlyoutBlock::Note(loc::t("AppGroupEditorNoResults")));
                }
                blocks.extend(shown.into_iter().map(|index| FlyoutBlock::ActionRow {
                    id: FIRST_APP_ID + index as u32,
                    title: apps[index].name.clone(),
                    subtitle: None,
                    badge: None,
                    icon: apps[index].icon.clone(),
                    destructive: false,
                }));
            }
        }
        blocks.push(FlyoutBlock::ListEnd);
        blocks.push(FlyoutBlock::Spacer(8.0));
        if self.power_open {
            let button =
                |id, key, glyph| FlyoutButton::new(id, loc::t(key), false).with_glyph(glyph);
            blocks.push(FlyoutBlock::ButtonBar(vec![
                button(LOCK_ID, "LockWorkstation", 0xE72E),
                button(SLEEP_ID, "SleepComputer", 0xE708),
            ]));
            blocks.push(FlyoutBlock::ButtonBar(vec![
                button(RESTART_ID, "RestartComputer", 0xE72C),
                button(SHUT_DOWN_ID, "ShutDownComputer", 0xE7E8),
            ]));
        }
        blocks.push(FlyoutBlock::ButtonBar(vec![FlyoutButton {
            full_width: true,
            ..FlyoutButton::new(POWER_ID, loc::t("StartMenuPower"), self.power_open)
                .with_glyph(0xE7E8)
        }]));
        FlyoutSpec {
            atmosphere: None,
            title: String::new(),
            subtitle: None,
            width_dips: PANEL_WIDTH_DIPS,
            blocks,
        }
    }
}

impl DockState {
    /// Opens the dock's Start menu, or closes it when it is the one already open.
    pub(crate) fn toggle_start_panel(&mut self, from_winkey: bool) {
        self.pressed_shell_start_was_open = false;
        if flyout::should_suppress_reopen(TAG) {
            return;
        }
        if self.hover_flyout_open {
            flyout::dismiss_active_flyout();
            if from_winkey && !self.start_panel_open {
                // Another flyout was in the way. Its modal loop ends after this message, so the
                // dock's own loop opens the menu.
                // SAFETY: posts a private message to this dock's live window.
                unsafe {
                    PostMessageW(
                        self.hwnd as _,
                        crate::dock::WM_APP_WINKEY_START_TOGGLE,
                        self.monitor.handle,
                        0,
                    );
                }
            }
            return;
        }
        if from_winkey {
            claim_last_input();
        }
        let update = LiveUpdateHandle::new();
        refresh_catalog(update.clone());
        let mut view = PanelView {
            pins: self
                .pins
                .iter()
                .map(|pin| Pin {
                    name: pin.name.clone(),
                    launch_path: pin.launch_path.clone(),
                    icon: self.resolve_group_member_flyout_icon(&pin.launch_path),
                })
                .collect(),
            apps: catalog().apps.clone(),
            query: String::new(),
            power_open: false,
        };
        let (anchor_x, anchor_y) = self
            .shell_button_anchor_dips(ShellButton::Start)
            .map_or_else(
                || self.flyout_anchor_center_px(),
                |rect| self.flyout_anchor_px(rect),
            );
        self.hide_tooltip_for_flyout();
        self.hover_flyout_open = true;
        self.start_panel_open = true;
        let mut choice = None;
        {
            let _modal_guard = dynamic_island::ModalFlyoutGuard::enter();
            flyout::set_next_live_update_handle(Some(update));
            let spec = view.spec();
            flyout::show_flyout_live_with_options(
                TAG,
                self.hwnd,
                self.is_dark,
                anchor_x,
                anchor_y,
                spec,
                BorderStyle::from_menu_settings(self.is_dark, &self.settings),
                FlyoutOptions::stack().with_edge(self.dock_flyout_edge()),
                |event| {
                    view.on_event(event).unwrap_or_else(|picked| {
                        choice = Some(picked);
                        LiveOutcome::Close
                    })
                },
            );
        }
        self.hover_flyout_open = false;
        self.start_panel_open = false;
        match choice {
            Some(Choice::Launch(spec)) => self.launch_app_on_dock(spec, None, false),
            Some(Choice::Power(action)) => self.execute_context_action(action),
            None => {}
        }
    }
}

/// Windows gives the foreground, and with it the keyboard, only to the process behind the last
/// input. The hook swallowed the Win key, so this unassigned key takes its place.
fn claim_last_input() {
    let key = run::VK_WIN_COMBO_MASK;
    // SAFETY: injects a press and release of an unassigned virtual key.
    unsafe {
        keybd_event(key, 0, 0, 0);
        keybd_event(key, 0, KEYEVENTF_KEYUP, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str) -> StartApp {
        StartApp {
            name: name.to_owned(),
            folded_name: fold_search_text(name),
            launch_spec: format!("run:{name}"),
            icon_source: String::new(),
            icon: None,
        }
    }

    fn view(apps: &[&str], pins: &[&str]) -> PanelView {
        PanelView {
            pins: pins
                .iter()
                .map(|name| Pin {
                    name: (*name).to_owned(),
                    launch_path: format!("pin:{name}"),
                    icon: None,
                })
                .collect(),
            apps: Some(Arc::new(apps.iter().map(|name| app(name)).collect())),
            query: String::new(),
            power_open: false,
        }
    }

    fn row_titles(spec: &FlyoutSpec) -> Vec<&str> {
        spec.blocks
            .iter()
            .filter_map(|block| match block {
                FlyoutBlock::ActionRow { title, .. } => Some(title.as_str()),
                _ => None,
            })
            .collect()
    }

    fn offers(spec: &FlyoutSpec, action: u32) -> bool {
        spec.blocks.iter().any(|block| {
            matches!(block, FlyoutBlock::ButtonBar(buttons)
                if buttons.iter().any(|button| button.id == action))
        })
    }

    fn launched(outcome: Result<LiveOutcome, Choice>) -> Option<String> {
        match outcome {
            Err(Choice::Launch(spec)) => Some(spec),
            _ => None,
        }
    }

    const APPS: [&str; 4] = [
        "Adobe Reader",
        "Görev Yöneticisi",
        "Microsoft Edge",
        "Reader",
    ];

    #[test]
    fn search_folds_letters_and_puts_the_closest_name_first() {
        let apps: Vec<StartApp> = APPS.iter().map(|name| app(name)).collect();
        assert_eq!(matching_apps(&apps, "reader"), [3, 0]);
        assert_eq!(matching_apps(&apps, "GOREV yon"), [1]);
        assert_eq!(matching_apps(&apps, "edge"), [2]);
        assert_eq!(matching_apps(&apps, "steam"), [0_usize; 0]);
    }

    #[test]
    fn typing_filters_the_rows_and_enter_starts_the_best_match() {
        let mut view = view(&APPS, &["Files"]);
        assert_eq!(row_titles(&view.spec()), APPS);
        let typed = view.on_event(LiveEvent::TextChange {
            id: SEARCH_ID,
            text: "reader".to_owned(),
        });
        let Ok(LiveOutcome::Update(spec)) = typed else {
            panic!("typing must redraw the list");
        };
        assert_eq!(row_titles(&spec), ["Reader", "Adobe Reader"]);
        assert!(
            !spec
                .blocks
                .iter()
                .any(|block| matches!(block, FlyoutBlock::AppTileGrid(_)))
        );
        let enter = |view: &mut PanelView, text: &str| {
            launched(view.on_event(LiveEvent::TextCommit {
                id: SEARCH_ID,
                text: text.to_owned(),
            }))
        };
        assert_eq!(enter(&mut view, "reader").as_deref(), Some("run:Reader"));
        // Enter in an empty field must not start whatever happens to be first.
        assert_eq!(enter(&mut view, " "), None);
        assert_eq!(enter(&mut view, "steam"), None);
    }

    #[test]
    fn rows_and_tiles_start_their_own_app() {
        let mut view = view(&APPS, &["Files", "Mail"]);
        let mut click = |id| launched(view.on_event(LiveEvent::Click(id)));
        assert_eq!(click(FIRST_PIN_ID + 1).as_deref(), Some("pin:Mail"));
        assert_eq!(
            click(FIRST_APP_ID + 2).as_deref(),
            Some("run:Microsoft Edge")
        );
        assert_eq!(click(FIRST_PIN_ID + 2), None);
        assert_eq!(click(FIRST_APP_ID + 4), None);
    }

    #[test]
    fn power_actions_need_a_second_click() {
        let mut view = view(&[], &[]);
        assert!(!offers(&view.spec(), SHUT_DOWN_ID));
        let Ok(LiveOutcome::Update(spec)) = view.on_event(LiveEvent::Click(POWER_ID)) else {
            panic!("the power button must only open its actions");
        };
        for action in [LOCK_ID, SLEEP_ID, RESTART_ID, SHUT_DOWN_ID, POWER_ID] {
            assert!(offers(&spec, action));
        }
        assert!(matches!(
            view.on_event(LiveEvent::Click(SHUT_DOWN_ID)),
            Err(Choice::Power(ContextAction::ShutDownComputer))
        ));
    }
}
