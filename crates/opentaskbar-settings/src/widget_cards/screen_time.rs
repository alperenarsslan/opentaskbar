//! Screen Time widget settings drawer: selectable visual style cards in a
//! two-column grid with cached Direct2D chip previews, daily goal, duration
//! format, tracking toggle, and history clear action.

use opentaskbar_core::settings::{DockSettings, ScreenTimeChipStyle, ScreenTimeDurationFormat};

use crate::*;

/// Settings key bumped on clear so the running dock reloads and re-reads the emptied store.
const SCREEN_TIME_CLEARED_SEQ_KEY: &str = "ScreenTimeClearedSeq";

pub(super) fn style_title_and_desc(style: ScreenTimeChipStyle) -> (&'static str, &'static str) {
    match style {
        ScreenTimeChipStyle::AppStack => ("ScreenTimeStyleAppStack", "ScreenTimeStyleAppStackDesc"),
        ScreenTimeChipStyle::TimeOnly => ("ScreenTimeStyleTimeOnly", "ScreenTimeStyleTimeOnlyDesc"),
        ScreenTimeChipStyle::GoalRing => ("ScreenTimeStyleGoalRing", "ScreenTimeStyleGoalRingDesc"),
        ScreenTimeChipStyle::SegmentedBar => (
            "ScreenTimeStyleSegmentedBar",
            "ScreenTimeStyleSegmentedBarDesc",
        ),
        ScreenTimeChipStyle::Remaining => {
            ("ScreenTimeStyleRemaining", "ScreenTimeStyleRemainingDesc")
        }
        ScreenTimeChipStyle::FocusCapsule => (
            "ScreenTimeStyleFocusCapsule",
            "ScreenTimeStyleFocusCapsuleDesc",
        ),
        ScreenTimeChipStyle::IconsOnly => {
            ("ScreenTimeStyleIconsOnly", "ScreenTimeStyleIconsOnlyDesc")
        }
    }
}

fn format_option_label(format: ScreenTimeDurationFormat) -> String {
    match format {
        ScreenTimeDurationFormat::Short => loc::t("ScreenTimeFormatShort").to_owned(),
        ScreenTimeDurationFormat::Colon => loc::t("ScreenTimeFormatColon").to_owned(),
        ScreenTimeDurationFormat::Decimal => loc::t("ScreenTimeFormatDecimal").to_owned(),
    }
}

impl SettingsView {
    pub(crate) fn render_screen_time_drawer(
        &self,
        t: &UiTheme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let current_style = self.settings.screen_time_chip_style();
        let current_goal = self.settings.screen_time_daily_goal_secs();
        let current_format = self.settings.screen_time_duration_format();
        let cleared = self
            .screen_time_last_clear
            .is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(3));

        let style_grid = self.render_screen_time_style_grid(current_style, t, cx);

        // A hand-edited goal outside the presets stays selectable instead of rendering blank.
        let mut goal_values = DockSettings::SCREEN_TIME_DAILY_GOAL_PRESETS.to_vec();
        if !goal_values.contains(&current_goal) {
            goal_values.push(current_goal);
            goal_values.sort_unstable();
        }
        let goal_options: Vec<(String, u32)> = goal_values
            .into_iter()
            .map(|secs| {
                let label = if secs % 3600 == 0 {
                    loc::t_fmt("AwakeHoursShort", &[&(secs / 3600).to_string()])
                } else {
                    opentaskbar_ui::flyout::format_screen_time_duration(u64::from(secs))
                };
                (label, secs)
            })
            .collect();

        let format_options: Vec<(String, ScreenTimeDurationFormat)> = ScreenTimeDurationFormat::ALL
            .into_iter()
            .map(|fmt| (format_option_label(fmt), fmt))
            .collect();

        vec![
            style_grid,
            self.setting_row(
                Some("ScreenTimeDailyGoalSecs"),
                t,
                Some("\u{E916}"),
                loc::t("ScreenTimeDailyGoal"),
                Some(loc::t("SettingDescScreenTimeDailyGoal").into()),
                self.enum_dropdown(
                    "screen-time-daily-goal",
                    t,
                    goal_options,
                    current_goal,
                    |this, secs, cx| {
                        this.settings.set_screen_time_daily_goal_secs(secs);
                        this.auto_save(cx);
                    },
                    cx,
                ),
                SettingRowLayout::Inline,
            ),
            self.setting_row(
                Some("ScreenTimeDurationFormat"),
                t,
                Some("\u{E823}"),
                loc::t("ScreenTimeDurationFormat"),
                Some(loc::t("SettingDescScreenTimeDurationFormat").into()),
                self.enum_dropdown(
                    "screen-time-duration-format",
                    t,
                    format_options,
                    current_format,
                    |this, fmt, cx| {
                        this.settings.set_screen_time_duration_format(fmt);
                        this.auto_save(cx);
                    },
                    cx,
                ),
                SettingRowLayout::Inline,
            ),
            self.setting_row(
                Some("ScreenTimeTrackingEnabled"),
                t,
                Some(widgets::screen_time::SCREEN_TIME_GLYPH_STR),
                loc::t("ScreenTimeTrackingToggle"),
                Some(loc::t("SettingDescScreenTimeTracking").into()),
                self.bool_switch(
                    "sw-screen-time-tracking",
                    t,
                    BoolSwitchBinding::Extra {
                        key: DockSettings::SCREEN_TIME_TRACKING_SETTING.into(),
                        default: true,
                    },
                    cx,
                ),
                SettingRowLayout::Inline,
            ),
            self.setting_row(
                Some("ScreenTimeClearHistory"),
                t,
                Some("\u{E74D}"),
                loc::t("ScreenTimeClearHistory"),
                Some(loc::t("SettingDescScreenTimeClearHistory").into()),
                button_with_state(
                    SharedString::from("screen-time-clear"),
                    t,
                    if cleared {
                        loc::t("ScreenTimeHistoryCleared")
                    } else {
                        loc::t("ScreenTimeClearHistory")
                    },
                    ButtonVariant::Secondary,
                    true,
                    cx.listener(|this, _, _, cx| {
                        match opentaskbar_widgets::screen_time::clear_default_history() {
                            Ok(seq) => {
                                // The running dock re-reads the store when it sees the
                                // settings file change; bumping this key makes it do so.
                                this.settings.extra.insert(
                                    SCREEN_TIME_CLEARED_SEQ_KEY.to_owned(),
                                    serde_json::json!(seq),
                                );
                                this.screen_time_last_clear = Some(std::time::Instant::now());
                                this.auto_save(cx);
                            }
                            Err(err) => this.report_save_error(err, cx),
                        }
                    }),
                ),
                SettingRowLayout::Inline,
            ),
        ]
    }

    fn render_screen_time_style_grid(
        &self,
        current: ScreenTimeChipStyle,
        t: &UiTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use plainui::accessibility::{
            AccessibilityInfo, SemanticRole, wrap_accessible, wrap_accessible_with_actions,
        };
        use plainui::semantic_actions::{ActionError, SemanticAction};
        use std::rc::Rc;

        let options = ScreenTimeChipStyle::ALL.map(|style| {
            let (title_key, desc_key) = style_title_and_desc(style);
            (style, title_key, loc::t(title_key), loc::t(desc_key))
        });
        let handles = options.each_ref().map(|(style, key, _, _)| {
            self.switch_focus_handle(&(*key).into(), cx)
                .tab_index(0)
                .tab_stop(current == *style)
        });
        let targets = options.each_ref().map(|(style, _, _, _)| *style);
        let focus_targets = handles.clone();
        let select = Rc::new(cx.listener(move |this, index: &usize, window, cx| {
            focus_targets[*index].focus(window, cx);
            let next = targets[*index];
            if this.settings.screen_time_chip_style() != next {
                this.settings.set_screen_time_chip_style(next);
                this.auto_save(cx);
                cx.notify();
            }
        }));

        let title = loc::t("ScreenTimeAppearance");
        let header = div()
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .w(px(28.0))
                    .h(px(28.0))
                    .rounded(px(7.0))
                    .bg(rgba(t.accent_soft))
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .child(icon_glyph("\u{E790}", 14.0, t.accent)),
            )
            .child(
                div()
                    .text_size(px(fonts::scaled_role_size(
                        opentaskbar_design::tokens::TypeRole::Control,
                    )))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgba(t.text_primary))
                    .child(title),
            );

        let count = options.len();
        let mut grid_rows = div().w_full().flex().flex_col().gap(px(10.0));
        for (row_index, pair) in options.chunks(2).enumerate() {
            let mut row = div().w_full().flex().gap(px(10.0));
            for (column, (style, _key, card_title, card_desc)) in pair.iter().enumerate() {
                let index = row_index * 2 + column;
                let selected = *style == current;
                let focus = handles[index].clone();
                let click = select.clone();
                let key_select = select.clone();
                let invoke = select.clone();
                let card = self.render_screen_time_style_card(
                    *style, card_title, card_desc, selected, &focus, t,
                );
                let interactive = card
                    .on_click(move |_, win, app| click(&index, win, app))
                    .on_key_down(move |event: &gpui::KeyDownEvent, win, app| {
                        let modifiers = &event.keystroke.modifiers;
                        if modifiers.control
                            || modifiers.alt
                            || modifiers.platform
                            || modifiers.function
                            || modifiers.shift
                        {
                            return;
                        }
                        let next = match event.keystroke.key.as_str() {
                            "space" | "enter" => index,
                            "left" => (index + count - 1) % count,
                            "right" => (index + 1) % count,
                            "up" => (index + count - 2) % count,
                            "down" => (index + 2) % count,
                            "home" => 0,
                            "end" => count - 1,
                            _ => return,
                        };
                        key_select(&next, win, app);
                        app.stop_propagation();
                    });
                let mut info = AccessibilityInfo::for_role(SemanticRole::RadioButton);
                info.name = Some((*card_title).into());
                info.description = Some((*card_desc).into());
                info.checked = Some(selected);
                info.selected = Some(selected);
                row = row.child(wrap_accessible_with_actions(
                    interactive.into_any_element(),
                    info,
                    Some(focus),
                    Rc::new(move |action, _, win, app| match action {
                        SemanticAction::Select
                        | SemanticAction::AddToSelection
                        | SemanticAction::Invoke => {
                            invoke(&index, win, app);
                            Ok(())
                        }
                        _ => Err(ActionError::Unsupported),
                    }),
                ));
            }
            if pair.len() == 1 {
                row = row.child(div().flex_1().min_w_0());
            }
            grid_rows = grid_rows.child(row);
        }

        let mut group_info = AccessibilityInfo::for_role(SemanticRole::RadioGroup);
        group_info.name = Some(title.into());
        group_info.selection_required = true;
        let group = wrap_accessible(grid_rows.into_any_element(), group_info, None);

        div()
            .w_full()
            .py(px(12.0))
            .border_b_1()
            .border_color(rgba(t.border))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(header)
            .child(group)
            .into_any_element()
    }

    fn render_screen_time_style_card(
        &self,
        style: ScreenTimeChipStyle,
        title: &str,
        desc: &str,
        selected: bool,
        focus: &gpui::FocusHandle,
        t: &UiTheme,
    ) -> gpui::Stateful<gpui::Div> {
        let selected_bg = t.accent_soft;
        let card_bg = if selected {
            selected_bg
        } else {
            t.surface_muted
        };
        let card_border = if selected { t.accent } else { t.border };
        let hover_bg = if selected {
            selected_bg
        } else {
            style_card_hover(t)
        };

        apply_focus_ring(
            div()
                .id(SharedString::from(format!(
                    "screen-time-style-{}",
                    style.as_str()
                )))
                .track_focus(focus)
                .flex_1()
                .min_w_0()
                .p(px(9.0))
                .rounded(px(10.0))
                .bg(rgba(card_bg))
                .border_1()
                .border_color(rgba(card_border))
                .cursor_pointer()
                .hover(move |s| s.bg(rgba(hover_bg))),
            t,
            FocusPolicy::FocusVisible,
        )
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .w_full()
                .h(px(46.0))
                .px(px(6.0))
                .rounded(px(7.0))
                .bg(rgba(t.popover_bg))
                .border_1()
                .border_color(rgba(t.border))
                .overflow_hidden()
                .flex()
                .items_center()
                .justify_center()
                .child(self.render_screen_time_style_preview(style)),
        )
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .min_w_0()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .child(
                            div()
                                .text_size(px(fonts::scaled_size(12.5)))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgba(t.text_primary))
                                .truncate()
                                .child(title.to_owned()),
                        )
                        .child(
                            div()
                                .text_size(px(fonts::scaled_size(11.0)))
                                .text_color(rgba(t.text_secondary))
                                .truncate()
                                .child(desc.to_owned()),
                        ),
                )
                .child(style_check_dot(selected, t)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_time_style_picker_lists_seven_cards_with_localized_labels() {
        assert_eq!(ScreenTimeChipStyle::ALL.len(), 7);
        assert_eq!(ScreenTimeChipStyle::ALL[0], ScreenTimeChipStyle::AppStack);
        assert_eq!(ScreenTimeChipStyle::ALL[6], ScreenTimeChipStyle::IconsOnly);

        let rows: Vec<&[ScreenTimeChipStyle]> = ScreenTimeChipStyle::ALL.chunks(2).collect();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[3], &[ScreenTimeChipStyle::IconsOnly]);

        for style in ScreenTimeChipStyle::ALL {
            let (title_key, desc_key) = style_title_and_desc(style);
            let title = loc::t(title_key);
            let desc = loc::t(desc_key);
            assert!(!title.is_empty() && title != title_key, "{title_key}");
            assert!(!desc.is_empty() && desc != desc_key, "{desc_key}");
        }
        assert_eq!(
            loc::t(loc::Key::ScreenTimeStyleIconsOnly.locale("en-US")),
            "Icons Only"
        );
        assert_eq!(
            loc::t(loc::Key::ScreenTimeStyleIconsOnlyDesc.locale("en-US")),
            "Top 3 app icons, no time text"
        );
        assert_eq!(
            loc::t(loc::Key::ScreenTimeStyleIconsOnly.locale("tr-TR")),
            "Yalnızca Simgeler"
        );
        assert_eq!(
            loc::t(loc::Key::ScreenTimeStyleIconsOnlyDesc.locale("tr-TR")),
            "İlk 3 uygulama simgesi, süre yazısı yok"
        );
    }
}
