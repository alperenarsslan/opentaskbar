//! The dock's own Start menu: search, dock pins, installed apps and power actions.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use opentaskbar_core::i18n as loc;
use opentaskbar_core::text::fold_search_text;
use opentaskbar_platform::{icon_cache, installed_apps, pins};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{KEYEVENTF_KEYUP, keybd_event};
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::dock::messages::with_dock_state;
use crate::dock::state::DockState;
use crate::dock::{BorderStyle, ContextAction, ShellButton, run as dock_run};
use crate::ui::flyout::{
    self, AppTile, FlyoutBlock, FlyoutButton, FlyoutEdge, FlyoutIcon, FlyoutOptions, FlyoutSpec,
    LiveEvent, LiveOutcome, LiveUpdateHandle,
};

mod files;

use self::files::Files;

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
const FIRST_FILE_ID: u32 = 1_000_000;
/// Icons arrive in groups, so the first ones show while the rest still load.
const ICON_BATCH: usize = 32;
/// How many apps keep a launch count; the least launched one makes room for a new one.
const MAX_COUNTED_APPS: usize = 64;
const LAUNCHES_FILE_NAME: &str = "start-menu-launches.txt";

#[derive(Clone)]
struct StartApp {
    name: String,
    folded_name: String,
    /// Folded file name of the app's executable without extension (`code`, `msedge`), or
    /// empty when the app has none, as packaged apps do.
    folded_exe: String,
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

/// How often each launch spec was started from this menu. `None` until first read.
static LAUNCHES: Mutex<Option<LaunchCounts>> = Mutex::new(None);

type LaunchCounts = HashMap<String, u32>;

fn launches_path() -> std::path::PathBuf {
    opentaskbar_core::paths::journal_path(LAUNCHES_FILE_NAME)
}

/// The launch counts, read from disk on first use. A missing file means nothing was counted.
fn launch_counts() -> LaunchCounts {
    let mut launches = LAUNCHES.lock().unwrap_or_else(PoisonError::into_inner);
    launches
        .get_or_insert_with(|| match std::fs::read_to_string(launches_path()) {
            Ok(text) => parse_launch_counts(&text),
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    opentaskbar_core::log::error(format!(
                        "Could not read the Start menu launch counts: {error}"
                    ));
                }
                LaunchCounts::new()
            }
        })
        .clone()
}

/// Counts one launch from the menu and stores the counts.
fn record_launch(spec: &str) {
    let mut counts = launch_counts();
    count_launch(&mut counts, spec);
    let text = format_launch_counts(&counts);
    *LAUNCHES.lock().unwrap_or_else(PoisonError::into_inner) = Some(counts);
    if let Err(error) = write_atomically(&launches_path(), &text) {
        opentaskbar_core::log::error(format!(
            "Could not save the Start menu launch counts: {error}"
        ));
    }
}

fn write_atomically(path: &Path, text: &str) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = std::path::PathBuf::from(tmp);
    let written = std::fs::File::create(&tmp).and_then(|mut file| {
        file.write_all(text.as_bytes())?;
        file.sync_all()
    });
    if let Err(error) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    opentaskbar_core::settings::replace_file_with_retry(&tmp, path)
}

/// One `count<TAB>launch spec` line per app; unreadable lines are skipped.
fn parse_launch_counts(text: &str) -> LaunchCounts {
    text.lines()
        .filter_map(|line| {
            let (count, spec) = line.split_once('\t')?;
            let count = count.parse::<u32>().ok().filter(|&count| count > 0)?;
            (!spec.is_empty()).then(|| (spec.to_owned(), count))
        })
        .take(MAX_COUNTED_APPS)
        .collect()
}

fn format_launch_counts(counts: &LaunchCounts) -> String {
    let mut entries: Vec<(&String, &u32)> = counts.iter().collect();
    entries.sort_by_key(|&(spec, &count)| (Reverse(count), spec));
    let mut text = String::new();
    for (spec, count) in entries {
        // Writing to a `String` cannot fail.
        let _ = writeln!(text, "{count}\t{spec}");
    }
    text
}

/// Adds one launch of `spec`. A new app replaces the least launched one when the list is full.
fn count_launch(counts: &mut LaunchCounts, spec: &str) {
    if let Some(count) = counts.get_mut(spec) {
        *count = count.saturating_add(1);
        return;
    }
    if counts.len() >= MAX_COUNTED_APPS
        && let Some(least) = counts
            .iter()
            .min_by_key(|&(spec, &count)| (count, Reverse(spec)))
            .map(|(spec, _)| spec.clone())
    {
        counts.remove(&least);
    }
    counts.insert(spec.to_owned(), 1);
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
    let mut apps: Vec<StartApp> = installed_apps::enumerate_searchable_apps()
        .into_iter()
        .map(|app| StartApp {
            icon: known
                .iter()
                .find(|known| known.icon_source == app.icon_source)
                .and_then(|known| known.icon.clone()),
            folded_name: fold_search_text(&app.name),
            folded_exe: app
                .identity
                .exe_path
                .as_deref()
                .and_then(|path| std::path::Path::new(path).file_stem())
                .map(|stem| fold_search_text(&stem.to_string_lossy()))
                .unwrap_or_default(),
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
                .map(flyout_icon);
        }
        publish(&apps);
    }
}

fn flyout_icon(raw: &icon_cache::RawIcon) -> FlyoutIcon {
    FlyoutIcon {
        width: raw.width,
        height: raw.height,
        bgra: raw.pixels.clone(),
    }
}

fn publish(apps: &[StartApp]) {
    let mut catalog = catalog();
    catalog.apps = Some(Arc::new(apps.to_vec()));
    if let Some(update) = &catalog.update {
        update.notify();
    }
}

/// Indexes of the apps that match `query`, most launched first, then best match. A name
/// matches when it holds
/// every word of `query`, or when the letters of `query` begin its words in order
/// (`vs code` and `vsc` find "Visual Studio Code"). An app also matches by the start of its
/// executable's name (`msedge`).
fn matching_apps(apps: &[StartApp], query: &str, launches: &LaunchCounts) -> Vec<usize> {
    let query = fold_search_text(query.trim());
    let words: Vec<&str> = query.split_whitespace().collect();
    let compact: String = query.chars().filter(|ch| ch.is_alphanumeric()).collect();
    if compact.is_empty() {
        return Vec::new();
    }
    let mut matches: Vec<(Reverse<u32>, u8, usize)> = apps
        .iter()
        .enumerate()
        .filter_map(|(index, app)| {
            let name = &app.folded_name;
            let name_words: Vec<&str> = name
                .split(|ch: char| !ch.is_alphanumeric())
                .filter(|part| !part.is_empty())
                .collect();
            let rank = if name.starts_with(&query) {
                0
            } else if words.iter().all(|word| name.contains(word)) {
                if name_words
                    .iter()
                    .any(|part| words.first().is_some_and(|word| part.starts_with(word)))
                {
                    1
                } else {
                    2
                }
            } else if word_starts_match(&name_words, &compact) {
                3
            } else if app.folded_exe.starts_with(&compact) {
                4
            } else {
                return None;
            };
            let launched = launches.get(&app.launch_spec).copied().unwrap_or(0);
            Some((Reverse(launched), rank, index))
        })
        .collect();
    // Stable: equal keys keep the alphabetical order of the list.
    matches.sort_by_key(|&(launched, rank, _)| (launched, rank));
    matches.into_iter().map(|(_, _, index)| index).collect()
}

/// Whether `query` splits into pieces that each begin one of `words`, in order. A word may
/// be passed over, so `vsc` matches "visual studio code" and `code` matches it too.
fn word_starts_match(words: &[&str], query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let Some((word, rest)) = words.split_first() else {
        return false;
    };
    let shared: Vec<usize> = word
        .chars()
        .zip(query.char_indices())
        .take_while(|(letter, (_, typed))| letter == typed)
        .map(|(_, (offset, typed))| offset + typed.len_utf8())
        .collect();
    // Longest piece first: whole words are the likelier intent.
    shared
        .iter()
        .rev()
        .any(|&end| word_starts_match(rest, &query[end..]))
        || word_starts_match(rest, query)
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
    files: Files,
    query: String,
    launches: LaunchCounts,
    power_open: bool,
}

enum Choice {
    Launch(String),
    OpenFile(String),
    Power(ContextAction),
}

impl PanelView {
    fn on_event(&mut self, event: LiveEvent) -> Result<LiveOutcome, Choice> {
        match event {
            LiveEvent::Update => {
                self.apps.clone_from(&catalog().apps);
                self.files = files::current();
            }
            LiveEvent::TextChange {
                id: SEARCH_ID,
                text,
            } => {
                files::request(&text);
                self.query = text;
            }
            LiveEvent::TextCommit {
                id: SEARCH_ID,
                text,
            } => {
                let apps = self.apps.as_deref().map_or(&[][..], Vec::as_slice);
                if let Some(&best) = matching_apps(apps, &text, &self.launches).first() {
                    return Err(Choice::Launch(apps[best].launch_spec.clone()));
                }
                return match &self.files {
                    // Hits of an earlier query must not open.
                    Files::Ready(found) if found.query == text.trim() => found
                        .hits
                        .first()
                        .map_or(Ok(LiveOutcome::Unchanged), |hit| {
                            Err(Choice::OpenFile(hit.path.clone()))
                        }),
                    _ => Ok(LiveOutcome::Unchanged),
                };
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
        if let Some(index) = id.checked_sub(FIRST_FILE_ID) {
            let Files::Ready(found) = &self.files else {
                return None;
            };
            let hit = found.hits.get(index as usize)?;
            return Some(Choice::OpenFile(hit.path.clone()));
        }
        let launch = if let Some(index) = id.checked_sub(FIRST_APP_ID) {
            &self.apps.as_ref()?.get(index as usize)?.launch_spec
        } else {
            let index = id.checked_sub(FIRST_PIN_ID)?;
            &self.pins.get(index as usize)?.launch_path
        };
        Some(Choice::Launch(launch.clone()))
    }

    fn has_file_rows(&self) -> bool {
        match &self.files {
            Files::Off => false,
            Files::Indexing => true,
            Files::Ready(found) => !found.hits.is_empty(),
        }
    }

    fn file_rows(&self) -> Vec<FlyoutBlock> {
        match &self.files {
            Files::Off => Vec::new(),
            Files::Indexing => vec![FlyoutBlock::Note(loc::t("AppGroupEditorLoading").into())],
            Files::Ready(found) => (FIRST_FILE_ID..)
                .zip(&found.hits)
                .map(|(id, hit)| FlyoutBlock::ActionRow {
                    id,
                    title: hit.name.clone(),
                    subtitle: Some(hit.folder.clone()),
                    badge: None,
                    icon: hit.icon.clone(),
                    destructive: false,
                })
                .collect(),
        }
    }

    fn spec(&self) -> FlyoutSpec {
        let mut blocks = vec![
            FlyoutBlock::TextInput {
                id: SEARCH_ID,
                label: format!("\u{E721}{}", loc::t("AppGroupEditorSearchLabel")).into(),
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
            blocks.push(FlyoutBlock::SectionHeading(
                loc::t("StartMenuPinned").into(),
            ));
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
            blocks.push(FlyoutBlock::SectionHeading(
                loc::t("StartMenuAllApps").into(),
            ));
        }
        match self.apps.as_deref() {
            None => blocks.push(FlyoutBlock::Note(loc::t("AppGroupEditorLoading").into())),
            Some(apps) => {
                let shown = if searching {
                    matching_apps(apps, &self.query, &self.launches)
                } else {
                    (0..apps.len()).collect()
                };
                if shown.is_empty() && !(searching && self.has_file_rows()) {
                    blocks.push(FlyoutBlock::Note(loc::t("AppGroupEditorNoResults").into()));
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
        if searching && self.has_file_rows() {
            blocks.push(FlyoutBlock::SectionHeading(loc::t("StartMenuFiles").into()));
            blocks.extend(self.file_rows());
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
            title: "".into(),
            subtitle: None,
            width_dips: PANEL_WIDTH_DIPS,
            blocks,
        }
    }
}

/// A Start menu that is ready to open.
pub(crate) struct Session {
    view: PanelView,
    update: LiveUpdateHandle,
    is_dark: bool,
    anchor: (i32, i32),
    border: BorderStyle,
    edge: FlyoutEdge,
}

impl Session {
    /// Shows the menu until it closes and returns what was picked.
    fn show(self, dock: usize) -> Option<Choice> {
        let mut view = self.view;
        let mut choice = None;
        flyout::set_next_live_update_handle(Some(self.update));
        let spec = view.spec();
        flyout::show_flyout_live_with_options(
            TAG,
            dock,
            self.is_dark,
            self.anchor.0,
            self.anchor.1,
            spec,
            self.border,
            FlyoutOptions::stack().with_edge(self.edge),
            |event| {
                view.on_event(event).unwrap_or_else(|picked| {
                    choice = Some(picked);
                    LiveOutcome::Close
                })
            },
        );
        choice
    }
}

/// Runs the Start menu that `DockState::toggle_start_panel` prepared. The menu's message loop
/// also serves the dock, so the dock's state must stay free until the menu closes: the dock
/// would neither draw nor answer the pointer otherwise.
pub(crate) fn run(dock: usize) {
    let session = with_dock_state(dock, |state| state.start_panel_session.take()).flatten();
    let Some(session) = session else {
        return;
    };
    let choice = session.show(dock);
    files::close();
    with_dock_state(dock, |state| state.finish_start_panel(choice));
}

impl DockState {
    /// Opens the dock's Start menu, or closes it when it is the one already open.
    pub(crate) fn toggle_start_panel(&mut self, from_winkey: bool) {
        self.pressed_shell_start_was_open = false;
        if flyout::should_suppress_reopen(TAG) {
            return;
        }
        if self.start_panel_open || self.hover_flyout_open {
            flyout::dismiss_active_flyout();
            return;
        }
        if from_winkey {
            claim_last_input();
        }
        let update = LiveUpdateHandle::new();
        refresh_catalog(update.clone());
        files::open(self.settings.start_menu_searches_files, update.clone());
        let view = PanelView {
            pins: self
                .pins
                .iter()
                .map(|pin| Pin {
                    name: pin.name.clone(),
                    launch_path: pin.launch_path.clone(),
                    icon: Self::resolve_group_member_flyout_icon(
                        &self.group_member_icon_candidates(&pin.launch_path),
                    ),
                })
                .collect(),
            apps: catalog().apps.clone(),
            files: files::current(),
            query: String::new(),
            launches: launch_counts(),
            power_open: false,
        };
        self.hide_tooltip_for_flyout();
        self.start_panel_open = true;
        // An open menu holds the dock, so it is anchored to where the dock will be.
        self.evaluate_auto_hide();
        let anchor = self
            .shell_button_anchor_dips(ShellButton::Start)
            .map_or_else(
                || self.flyout_anchor_center_px(),
                |rect| self.flyout_anchor_px(rect),
            );
        self.start_panel_session = Some(Box::new(Session {
            view,
            update,
            is_dark: self.is_dark,
            anchor,
            border: BorderStyle::from_menu_settings(self.is_dark, &self.settings),
            edge: self.dock_flyout_edge(),
        }));
        // SAFETY: posts a private message to this dock's live window.
        if unsafe { PostMessageW(self.hwnd as _, crate::dock::WM_APP_START_PANEL, 0, 0) } == 0 {
            opentaskbar_core::log::error("Could not open the Start menu of the dock.");
            self.start_panel_session = None;
            files::close();
            self.finish_start_panel(None);
        }
    }

    fn finish_start_panel(&mut self, choice: Option<Choice>) {
        self.start_panel_open = false;
        match choice {
            Some(Choice::Launch(spec)) => {
                record_launch(&spec);
                self.launch_app_on_dock(spec, None, false);
            }
            Some(Choice::OpenFile(path)) => pins::launch(path),
            Some(Choice::Power(action)) => self.execute_context_action(action),
            None => {}
        }
        self.evaluate_auto_hide();
        crate::dock::maybe_trim_working_set();
    }
}

/// Windows gives the foreground, and with it the keyboard, only to the process behind the last
/// input. The hook swallowed the Win key, so this unassigned key takes its place.
fn claim_last_input() {
    let key = dock_run::VK_WIN_COMBO_MASK;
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
            folded_exe: String::new(),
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
            files: Files::Off,
            query: String::new(),
            launches: LaunchCounts::new(),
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
        assert_eq!(matching_apps(&apps, "reader", &LaunchCounts::new()), [3, 0]);
        assert_eq!(matching_apps(&apps, "GOREV yon", &LaunchCounts::new()), [1]);
        assert_eq!(matching_apps(&apps, "edge", &LaunchCounts::new()), [2]);
        assert_eq!(
            matching_apps(&apps, "steam", &LaunchCounts::new()),
            [0_usize; 0]
        );
    }

    #[test]
    fn search_finds_apps_by_the_starts_of_their_words_and_their_executable() {
        let mut apps: Vec<StartApp> = ["Microsoft Edge", "Visual Studio", "Visual Studio Code"]
            .iter()
            .map(|name| app(name))
            .collect();
        apps[0].folded_exe = "msedge".to_owned();
        apps[1].folded_exe = "devenv".to_owned();
        apps[2].folded_exe = "code".to_owned();
        for query in ["vs code", "VSC", "vscode", "visual s code"] {
            assert_eq!(
                matching_apps(&apps, query, &LaunchCounts::new()),
                [2],
                "{query}"
            );
        }
        assert_eq!(matching_apps(&apps, "vs", &LaunchCounts::new()), [1, 2]);
        // A name that holds the typed words outranks a match by word starts or executable.
        assert_eq!(matching_apps(&apps, "code", &LaunchCounts::new()), [2]);
        assert_eq!(matching_apps(&apps, "s", &LaunchCounts::new()), [1, 2, 0]);
        assert_eq!(matching_apps(&apps, "msedge", &LaunchCounts::new()), [0]);
        assert_eq!(matching_apps(&apps, "deven", &LaunchCounts::new()), [1]);
        assert_eq!(
            matching_apps(&apps, "gy", &LaunchCounts::new()),
            [0_usize; 0]
        );
        assert_eq!(
            matching_apps(&apps, "csv", &LaunchCounts::new()),
            [0_usize; 0]
        );
        assert_eq!(
            matching_apps(&apps, " - ", &LaunchCounts::new()),
            [0_usize; 0]
        );
    }

    #[test]
    fn the_most_launched_match_comes_first_and_counts_survive_a_restart() {
        let apps: Vec<StartApp> = APPS.iter().map(|name| app(name)).collect();
        let mut counts = LaunchCounts::new();
        count_launch(&mut counts, "run:Adobe Reader");
        count_launch(&mut counts, "run:Adobe Reader");
        count_launch(&mut counts, "run:Microsoft Edge");
        assert_eq!(matching_apps(&apps, "reader", &counts), [0, 3]);
        assert_eq!(matching_apps(&apps, "e", &counts), [0, 2, 1, 3]);
        let restored = parse_launch_counts(&format_launch_counts(&counts));
        assert_eq!(restored, counts);
        assert_eq!(
            parse_launch_counts("2\trun:A\nbroken\n0\trun:B\nx\trun:C\n3\t\n"),
            LaunchCounts::from([("run:A".to_owned(), 2)])
        );
    }

    #[test]
    fn a_full_launch_list_drops_its_least_launched_app() {
        let mut counts: LaunchCounts = (0..MAX_COUNTED_APPS)
            .map(|index| (format!("run:{index}"), 2))
            .collect();
        counts.insert("run:0".to_owned(), 1);
        count_launch(&mut counts, "run:new");
        assert_eq!(counts.len(), MAX_COUNTED_APPS);
        assert!(!counts.contains_key("run:0"));
        assert_eq!(counts.get("run:new"), Some(&1));
        count_launch(&mut counts, "run:new");
        assert_eq!(counts.get("run:new"), Some(&2));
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
    fn files_follow_the_apps_and_enter_opens_only_an_answer_to_the_typed_text() {
        let mut view = view(&APPS, &[]);
        let commit = |text: &str| LiveEvent::TextCommit {
            id: SEARCH_ID,
            text: text.to_owned(),
        };
        view.query = "reader".to_owned();
        view.files = Files::Indexing;
        assert_eq!(row_titles(&view.spec()), ["Reader", "Adobe Reader"]);

        view.files = Files::Ready(Arc::new(files::FileHits {
            query: "reader".to_owned(),
            hits: vec![files::FileHit {
                name: "reader.txt".to_owned(),
                folder: r"C:\Notes".to_owned(),
                path: r"C:\Notes\reader.txt".to_owned(),
                icon: None,
            }],
        }));
        assert_eq!(
            row_titles(&view.spec()),
            ["Reader", "Adobe Reader", "reader.txt"]
        );
        assert!(matches!(
            view.on_event(LiveEvent::Click(FIRST_FILE_ID)),
            Err(Choice::OpenFile(path)) if path == r"C:\Notes\reader.txt"
        ));
        // An installed app goes first.
        assert_eq!(
            launched(view.on_event(commit("reader"))).as_deref(),
            Some("run:Reader")
        );
        view.apps = Some(Apps::default());
        assert!(matches!(
            view.on_event(commit(" reader ")),
            Err(Choice::OpenFile(_))
        ));
        assert!(view.on_event(commit("read")).is_ok());

        view.query.clear();
        assert!(!row_titles(&view.spec()).contains(&"reader.txt"));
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
