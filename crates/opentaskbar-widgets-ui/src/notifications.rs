//! Notification bell of the Quick Settings chip and the dock's own notification panel.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use opentaskbar_core::i18n as loc;
use opentaskbar_platform::notification_center::{
    self, CenterNotification, NotificationCenterState,
};
use opentaskbar_platform::{icon_cache, pins, toast_activation};
use opentaskbar_ui::flyout::{FlyoutBlock, FlyoutButton, FlyoutIcon, FlyoutSpec, LiveUpdateHandle};

use crate::{telemetry, time_of_day_text};

pub(crate) const CLEAR_ID: u32 = 1;
pub(crate) const DO_NOT_DISTURB_ID: u32 = 2;
pub(crate) const WINDOWS_CENTER_ID: u32 = 3;
const FIRST_ROW_ID: u32 = 100;
const PANEL_WIDTH_DIPS: f32 = 380.0;

/// What the bell shows. Windows keeps counting toasts as unread until its own notification
/// center opens, so the ones already seen in the dock's panel are tracked here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NotificationBell {
    state: NotificationCenterState,
    seen: u32,
}

impl NotificationBell {
    pub(crate) fn observe(&mut self, state: NotificationCenterState) {
        self.state = state;
        // Clearing toasts lowers the count; a later one must be news again.
        self.seen = self.seen.min(state.unread.unwrap_or(0));
    }

    pub(crate) fn mark_seen(&mut self) {
        self.seen = self.state.unread.unwrap_or(0);
    }

    pub fn unread(&self) -> u32 {
        self.state.unread.unwrap_or(0).saturating_sub(self.seen)
    }

    pub fn do_not_disturb(&self) -> bool {
        self.state.do_not_disturb
    }

    pub(crate) fn tooltip(&self) -> String {
        let unread = match self.unread() {
            0 => loc::t("NotificationsTitle").to_owned(),
            count => loc::t_fmt("NotificationsUnread", &[&count.to_string()]),
        };
        if self.do_not_disturb() {
            format!("{unread} · {}", loc::t("NotificationsDoNotDisturbOn"))
        } else {
            unread
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Row {
    notification: CenterNotification,
    icon: Option<FlyoutIcon>,
}

#[derive(Clone, Debug, PartialEq)]
enum Content {
    Loading,
    Unavailable,
    Ready { rows: Vec<Row>, has_more: bool },
}

/// Content of one open panel, filled by a background thread.
#[derive(Clone)]
pub(crate) struct NotificationPanel {
    content: Arc<Mutex<Content>>,
}

impl NotificationPanel {
    /// Starts reading the notification center; `update` repaints the panel as results arrive.
    pub(crate) fn load(update: LiveUpdateHandle) -> Self {
        let panel = Self {
            content: Arc::new(Mutex::new(Content::Loading)),
        };
        let loader = panel.clone();
        if !spawn(move || loader.read(&update)) {
            *panel.lock() = Content::Unavailable;
        }
        panel
    }

    fn read(&self, update: &LiveUpdateHandle) {
        *self.lock() = match notification_center::list() {
            Ok(list) => Content::Ready {
                rows: list
                    .newest
                    .into_iter()
                    .map(|notification| Row {
                        notification,
                        icon: None,
                    })
                    .collect(),
                has_more: list.has_more,
            },
            Err(_) => Content::Unavailable,
        };
        update.notify();
        if self.load_icons() {
            update.notify();
        }
    }

    fn lock(&self) -> MutexGuard<'_, Content> {
        self.content.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Resolves the app icons without holding the lock. Returns whether any was found.
    fn load_icons(&self) -> bool {
        let targets: Vec<String> = match &*self.lock() {
            Content::Ready { rows, .. } => rows
                .iter()
                .filter_map(|row| app_target(&row.notification))
                .collect(),
            Content::Loading | Content::Unavailable => return false,
        };
        let icons = icon_cache::resolve_batch_raw(&targets);
        let mut found = false;
        if let Content::Ready { rows, .. } = &mut *self.lock() {
            for row in rows {
                row.icon = app_target(&row.notification)
                    .and_then(|target| icons.get(&target)?.as_ref())
                    .map(|raw| FlyoutIcon {
                        width: raw.width,
                        height: raw.height,
                        bgra: raw.pixels.clone(),
                    });
                found |= row.icon.is_some();
            }
        }
        found
    }

    /// Opens what the clicked row links to, or else its app, and takes the row out of the
    /// notification center. Returns whether there was anything to open.
    pub(crate) fn open_row(&self, action_id: u32) -> bool {
        let notification = match &*self.lock() {
            Content::Ready { rows, .. } => action_id
                .checked_sub(FIRST_ROW_ID)
                .and_then(|index| rows.get(index as usize))
                .map(|row| row.notification.clone()),
            Content::Loading | Content::Unavailable => None,
        };
        let Some((notification, app)) =
            notification.and_then(|toast| app_target(&toast).map(|app| (toast, app)))
        else {
            return false;
        };
        spawn(move || {
            // The link is gone once the toast is removed.
            pins::launch(toast_activation::link(notification.id).unwrap_or(app));
            // A failure is logged by the platform layer.
            notification_center::remove(notification.id).ok();
        })
    }

    /// Empties the notification center; whatever Windows refuses to remove is listed again.
    pub(crate) fn clear(&self, update: LiveUpdateHandle) {
        let panel = self.clone();
        spawn(move || {
            if notification_center::clear().is_ok() {
                *panel.lock() = Content::Ready {
                    rows: Vec::new(),
                    has_more: false,
                };
                update.notify();
            } else {
                panel.read(&update);
            }
        });
    }

    pub(crate) fn spec(
        &self,
        do_not_disturb: bool,
        clock_24_hour: bool,
        is_dark: bool,
    ) -> FlyoutSpec {
        spec(&self.lock(), do_not_disturb, clock_24_hour, is_dark)
    }
}

fn spawn(work: impl FnOnce() + Send + 'static) -> bool {
    match std::thread::Builder::new()
        .name("opentaskbar-notifications".to_owned())
        .spawn(work)
    {
        Ok(_) => true,
        Err(error) => {
            opentaskbar_core::log::warn(format!("Notification worker did not start: {error}"));
            false
        }
    }
}

fn app_target(notification: &CenterNotification) -> Option<String> {
    let app_id = &notification.app_id;
    (!app_id.is_empty()).then(|| format!(r"shell:AppsFolder\{app_id}"))
}

fn spec(content: &Content, do_not_disturb: bool, clock_24_hour: bool, is_dark: bool) -> FlyoutSpec {
    let button = |id, label_key| FlyoutButton::new(id, loc::t(label_key), false);
    let has_rows = matches!(content, Content::Ready { rows, .. } if !rows.is_empty());
    let do_not_disturb_button = button(DO_NOT_DISTURB_ID, "NotificationsDoNotDisturb");
    let buttons = if has_rows {
        vec![
            button(CLEAR_ID, "NotificationsClearAll"),
            do_not_disturb_button,
        ]
    } else {
        vec![FlyoutButton {
            full_width: true,
            ..do_not_disturb_button
        }]
    };
    let windows_center = || FlyoutBlock::FullWidthButton {
        id: WINDOWS_CENTER_ID,
        label: loc::t("NotificationCenter").into(),
        primary: false,
    };

    let mut blocks = vec![
        FlyoutBlock::PanelHeader {
            glyph: if do_not_disturb { 0xE7ED } else { 0xEA8F },
            glyph_color: opentaskbar_design::active_palette(is_dark).widget_blue,
            title: loc::t("NotificationsTitle").into(),
            subtitle: do_not_disturb.then(|| loc::t("NotificationsDoNotDisturbOn").to_owned()),
            action_id: None,
            action_glyph: None,
            action_active: false,
        },
        FlyoutBlock::ButtonBar(buttons),
    ];
    match content {
        Content::Loading => blocks.push(FlyoutBlock::Note(loc::t("QuickLoading").into())),
        Content::Unavailable => {
            blocks.push(FlyoutBlock::Note(loc::t("NotificationsUnavailable").into()));
            blocks.push(windows_center());
        }
        Content::Ready { rows, .. } if rows.is_empty() => blocks.push(FlyoutBlock::EmptyState {
            glyph: 0xEA8F,
            label: loc::t("NotificationsEmpty").into(),
            detail: None,
        }),
        Content::Ready { rows, has_more } => {
            let today = telemetry::local_clock_info();
            blocks.extend(rows.iter().zip(FIRST_ROW_ID..).map(|(row, id)| {
                let notification = &row.notification;
                let subtitle = match notification.body.as_str() {
                    "" => notification.app_name.clone(),
                    body => format!("{} · {body}", notification.app_name),
                };
                FlyoutBlock::ActionRow {
                    id,
                    title: if notification.title.is_empty() {
                        notification.app_name.clone()
                    } else {
                        notification.title.clone()
                    },
                    subtitle: Some(subtitle),
                    badge: arrival_label(notification.timestamp_unix, &today, clock_24_hour),
                    icon: row.icon.clone(),
                    destructive: false,
                }
            }));
            if *has_more {
                blocks.push(windows_center());
            }
        }
    }
    FlyoutSpec {
        atmosphere: None,
        title: "".into(),
        subtitle: None,
        width_dips: PANEL_WIDTH_DIPS,
        blocks,
    }
}

/// Time of day for today's toasts, the date for older ones.
fn arrival_label(
    timestamp_unix: u64,
    today: &telemetry::LocalClockInfo,
    clock_24_hour: bool,
) -> Option<String> {
    let local = notification_center::local_time(timestamp_unix)?;
    let (month, day) = (u32::from(local.wMonth), u32::from(local.wDay));
    let is_today = (i32::from(local.wYear), month, day) == (today.year, today.month, today.day);
    Some(if is_today {
        time_of_day_text(
            u32::from(local.wHour) * 60 + u32::from(local.wMinute),
            clock_24_hour,
        )
    } else {
        telemetry::format_month_day(loc::language(), month, day, true)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counted(unread: u32) -> NotificationCenterState {
        NotificationCenterState {
            unread: Some(unread),
            do_not_disturb: false,
        }
    }

    fn toast(title: &str, body: &str) -> Row {
        Row {
            notification: CenterNotification {
                id: 7,
                app_id: "App!Main".to_owned(),
                app_name: "Mail".to_owned(),
                title: title.to_owned(),
                body: body.to_owned(),
                timestamp_unix: 0,
            },
            icon: None,
        }
    }

    #[test]
    fn toasts_seen_in_the_panel_stop_counting_until_new_ones_arrive() {
        let mut bell = NotificationBell::default();
        bell.observe(counted(6));
        assert_eq!(bell.unread(), 6);
        bell.mark_seen();
        assert_eq!(bell.unread(), 0);
        bell.observe(counted(8));
        assert_eq!(bell.unread(), 2);
        // Windows' own center marks everything read, so the next toast is one new one.
        bell.observe(counted(0));
        bell.observe(counted(1));
        assert_eq!(bell.unread(), 1);
        // Windows without the count shows the plain bell.
        bell.observe(NotificationCenterState::default());
        assert_eq!(bell.unread(), 0);
    }

    #[test]
    fn the_tooltip_names_unread_toasts_and_do_not_disturb() {
        let mut bell = NotificationBell::default();
        assert_eq!(bell.tooltip(), loc::t("NotificationsTitle"));
        bell.observe(NotificationCenterState {
            unread: Some(3),
            do_not_disturb: true,
        });
        let tooltip = bell.tooltip();
        assert!(tooltip.contains('3'));
        assert!(tooltip.contains(loc::t("NotificationsDoNotDisturbOn")));
    }

    #[test]
    fn rows_fall_back_to_the_app_name_and_clear_needs_something_to_clear() {
        let ready = |has_more| Content::Ready {
            rows: vec![toast("Hello", "World"), toast("", "")],
            has_more,
        };
        let blocks = spec(&ready(false), false, true, true).blocks;
        let rows: Vec<_> = blocks
            .iter()
            .filter_map(|block| match block {
                FlyoutBlock::ActionRow {
                    id,
                    title,
                    subtitle,
                    ..
                } => Some((*id, title.as_str(), subtitle.as_deref())),
                _ => None,
            })
            .collect();
        assert_eq!(
            rows,
            [
                (100, "Hello", Some("Mail · World")),
                (101, "Mail", Some("Mail"))
            ]
        );
        let offers = |content: &Content, action: u32| {
            spec(content, false, true, true)
                .blocks
                .iter()
                .any(|block| match block {
                    FlyoutBlock::ButtonBar(buttons) => {
                        buttons.iter().any(|button| button.id == action)
                    }
                    FlyoutBlock::FullWidthButton { id, .. } => *id == action,
                    _ => false,
                })
        };
        assert!(offers(&ready(false), CLEAR_ID));
        // The Windows center holds what the panel cannot show.
        assert!(!offers(&ready(false), WINDOWS_CENTER_ID));
        assert!(offers(&ready(true), WINDOWS_CENTER_ID));
        assert!(offers(&Content::Unavailable, WINDOWS_CENTER_ID));
        for content in [
            Content::Loading,
            Content::Unavailable,
            Content::Ready {
                rows: Vec::new(),
                has_more: false,
            },
        ] {
            assert!(!offers(&content, CLEAR_ID), "{content:?}");
        }
    }

    #[test]
    fn older_toasts_show_their_date_instead_of_the_time() {
        let today = telemetry::local_clock_info();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after 1970")
            .as_secs();
        let label = |timestamp| arrival_label(timestamp, &today, true).expect("valid time");
        assert!(!label(now - 400 * 86_400).contains(':'));
        assert!(arrival_label(u64::MAX, &today, true).is_none());
    }
}
