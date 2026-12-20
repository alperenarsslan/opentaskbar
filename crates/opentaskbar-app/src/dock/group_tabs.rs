//! Window tabs of an app group with open windows.
//!
//! The group stays one dock slot. While it has open windows, that slot widens
//! into a strip: the group's coloured name followed by one tab per window, all
//! joined by a line in the group colour. Layout, painting and hit testing read
//! the same [`GroupStrip`]. A collapsed strip is only the name, below small icons
//! of the apps with open windows.

use crate::dock::dcomp::{StripIconPaint, StripPaint, StripTabPaint};
use crate::dock::*;

/// App icon size the strip sizes below are authored for (DIPs).
const REFERENCE_ICON: f32 = 34.0;
/// Space before every tab (DIPs).
const TAB_GAP: f32 = 4.0;
const TAB_FULL: f32 = 156.0;
/// Narrowest tab that still shows its title; a narrower one is icon-only.
const TAB_MIN_TITLED: f32 = 92.0;
/// Titled tabs change width in steps and only grow past this much free room, so
/// a widget that gets a little wider or narrower does not resize every tab.
const TAB_STEP: f32 = 12.0;
const LABEL_PADDING: f32 = 10.0;
const LABEL_MAX: f32 = 120.0;
/// Most app icons a collapsed strip shows; the rest become a "+n".
const MINI_MAX: usize = 5;
/// Text size of the group name and the tab titles.
pub(crate) const STRIP_TEXT_DIPS: f32 = 11.5;
/// Room between a tab's icon and the top and bottom edge of the tab.
const TAB_PADDING: f32 = 2.5;
/// Thickness of the line that joins a group.
const LINE_HEIGHT: f32 = 2.5;

/// Vertical layout of every strip, in DIPs from the top of the tabs.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct StripRows {
    /// Top of the tabs on the dock's shelf.
    top: f32,
    pub(crate) icon: f32,
    pub(crate) tab_height: f32,
    pub(crate) line_top: f32,
    pub(crate) height: f32,
}

impl StripRows {
    /// `size` is relative to the dock's own app icons. Tab icons share their
    /// center line, and the group line takes the place of the running dots.
    fn new(profile: layout::SizeProfile, size: f32) -> Self {
        let scale = profile.icon / REFERENCE_ICON;
        let (padding, line) = (TAB_PADDING * scale, LINE_HEIGHT * scale);
        let (icon_top, icon_bottom, dot_top) =
            app_icon_vertical_metrics(0.0, profile.shelf, profile.icon);
        let center = (icon_top + icon_bottom) * 0.5;
        let room = center.min(profile.shelf - center - line - 2.0 * scale) - padding;
        let icon = (profile.icon * size).min(room * 2.0);
        let tab_height = icon + padding * 2.0;
        let top = center - tab_height * 0.5;
        let line_top = dot_top.max(top + tab_height + scale) - top;
        Self {
            top,
            icon,
            tab_height,
            line_top,
            height: line_top + line,
        }
    }
}

/// Lift of a group strip while it is dragged (DIPs).
const STRIP_DRAG_LIFT: f32 = 6.0;

/// An app pulled out of its group by one of its window tabs.
#[derive(Clone, Debug)]
pub(crate) struct MemberDrag {
    group_id: String,
    /// The app's entry in the group's settings.
    member_spec: String,
    icon: GroupMemberIcon,
    start: (f32, f32),
    active: bool,
    /// Group slot the app joins when dropped now.
    target: Option<usize>,
}

/// What dropping a dragged group member does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MemberDrop {
    /// Back on its own group: nothing changes.
    Stay,
    /// Into another group.
    MoveTo(String),
    /// Anywhere else: it leaves the group and stays pinned on the dock.
    Ungroup,
}

/// Decides a drop from the group id of the slot under the pointer (`None`
/// when that slot is no group) and whether the pointer is on the source slot.
pub(crate) fn member_drop(
    source_group: &str,
    target_group: Option<&str>,
    on_source: bool,
) -> MemberDrop {
    match target_group {
        Some(target) if !target.eq_ignore_ascii_case(source_group) => {
            MemberDrop::MoveTo(target.to_owned())
        }
        Some(_) => MemberDrop::Stay,
        None if on_source => MemberDrop::Stay,
        None => MemberDrop::Ungroup,
    }
}

/// One open window of a group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GroupTab {
    pub(crate) hwnd: usize,
    pub(crate) pid: u32,
    pub(crate) title: String,
    pub(crate) active: bool,
    /// Index of the window's app in `DockSlot::group_members`.
    pub(crate) member: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StripPart {
    Label,
    Tab(usize),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct GroupStrip {
    pub(crate) tabs: Vec<GroupTab>,
    /// The user folded the tabs into the group name.
    pub(crate) collapsed: bool,
    /// Measured by [`DockState::layout_group_strips`]; zero until then.
    pub(crate) label_width: f32,
    pub(crate) tab_width: f32,
    pub(crate) titled: bool,
    /// Size of text and spacing relative to the reference icon.
    pub(crate) scale: f32,
    pub(crate) rows: StripRows,
}

impl GroupStrip {
    pub(crate) fn gap(&self) -> f32 {
        TAB_GAP * self.scale
    }

    /// Number of tabs the strip has room for.
    pub(crate) fn shown_tabs(&self) -> usize {
        if self.collapsed { 0 } else { self.tabs.len() }
    }

    pub(crate) fn width(&self) -> f32 {
        self.label_width + self.shown_tabs() as f32 * (self.tab_width + self.gap())
    }

    /// Apps with open windows, as indices into `DockSlot::group_members`.
    pub(crate) fn open_members(&self) -> Vec<usize> {
        let mut members: Vec<usize> = self.tabs.iter().map(|tab| tab.member).collect();
        members.dedup();
        members
    }

    /// Edge of one app icon on a collapsed strip.
    pub(crate) fn mini_size(&self) -> f32 {
        self.rows.tab_height * 0.44
    }

    /// Distance between the starts of two such icons.
    pub(crate) fn mini_pitch(&self) -> f32 {
        self.mini_size() + 3.0 * self.scale
    }

    /// Left edge of tab `index`'s icon, from the strip's left edge.
    pub(crate) fn tab_icon_start(&self, index: usize) -> f32 {
        let inset = if self.titled {
            5.0 * self.scale
        } else {
            (self.tab_width - self.rows.icon) * 0.5
        };
        self.tab_start(index) + inset
    }

    /// How far `x` is from tab `index`. A wide tab counts as close along its
    /// whole title, not just at its center.
    fn tab_distance(&self, index: usize, x: f32) -> f32 {
        let reach = (self.tab_width - self.rows.icon).max(0.0) * 0.5;
        ((x - self.part_center(StripPart::Tab(index))).abs() - reach).max(0.0)
    }

    /// Start of tab `index`, from the strip's left edge.
    pub(crate) fn tab_start(&self, index: usize) -> f32 {
        self.label_width + self.gap() + index as f32 * (self.tab_width + self.gap())
    }

    pub(crate) fn part_center(&self, part: StripPart) -> f32 {
        match part {
            StripPart::Tab(index) if !self.collapsed => {
                self.tab_start(index) + self.tab_width * 0.5
            }
            _ => self.label_width * 0.5,
        }
    }

    /// Part under `x`, measured from the strip's left edge. Gaps belong to the
    /// nearer part, so a click between two tabs is never lost.
    pub(crate) fn part_at(&self, x: f32) -> Option<StripPart> {
        let half_gap = self.gap() * 0.5;
        if self.tabs.is_empty() || x < -half_gap || x > self.width() + half_gap {
            return None;
        }
        let into_tabs = x - self.label_width - half_gap;
        if self.collapsed || into_tabs < 0.0 {
            return Some(StripPart::Label);
        }
        let index = (into_tabs / (self.tab_width + self.gap()).max(1.0)) as usize;
        Some(StripPart::Tab(index.min(self.tabs.len() - 1)))
    }
}

/// Width of every tab when `available` DIPs are left for each one, and whether
/// it shows a title. Without one it is `icon_only` wide.
/// `shown` is the width tabs of this size have now, zero for none yet.
fn tab_width(
    available: f32,
    scale: f32,
    icon_only: f32,
    style: GroupTabStyle,
    (shown, shown_titled): (f32, bool),
) -> (f32, bool) {
    let step = TAB_STEP * scale;
    let (full, min) = (TAB_FULL * scale, TAB_MIN_TITLED * scale);
    let returning = shown > 0.0 && !shown_titled;
    let needed = if returning { min + step } else { min };
    if style == GroupTabStyle::IconOnly || available < needed {
        return (icon_only, false);
    }
    if available >= full {
        return (full.floor(), true);
    }
    if shown_titled && shown <= available && available < shown + step {
        return (shown, true);
    }
    let steps = ((available - min) / step).floor();
    ((min + steps * step).floor(), true)
}

/// App icons a collapsed strip shows when `open` apps have windows.
fn mini_icons(open: usize) -> usize {
    if open > MINI_MAX { MINI_MAX - 1 } else { open }
}

/// Icon places those apps take, the "+n" included.
fn mini_cells(open: usize) -> usize {
    open.min(MINI_MAX)
}

/// Tabs of a group's windows in member order; windows of one app keep theirs.
pub(crate) fn group_tabs(
    windows: impl Iterator<Item = (usize, PreviewItem)>,
    running: &[RunningWindow],
) -> Vec<GroupTab> {
    let mut tabs: Vec<GroupTab> = windows
        .map(|(member, window)| GroupTab {
            active: running
                .iter()
                .any(|live| live.hwnd == window.hwnd && live.is_foreground),
            hwnd: window.hwnd,
            pid: window.pid,
            title: window.title,
            member,
        })
        .collect();
    tabs.sort_by_key(|tab| tab.member);
    tabs
}

impl DockSlot {
    /// Main-axis room of the slot relative to a regular `cell`.
    pub(crate) fn layout_extent(&self, now: Instant, cell: f32) -> sync::SlotExtent {
        sync::SlotExtent {
            fraction: self.layout_fraction(now),
            extra: self
                .strip
                .as_ref()
                .map_or(0.0, |strip| (strip.width() - cell).max(0.0)),
        }
    }
}

impl DockState {
    /// Sizes every group strip for the room the dock has: full tabs first,
    /// then narrower titles, then icons alone.
    pub(crate) fn layout_group_strips(&mut self) {
        if self.slots.iter().all(|slot| slot.strip.is_none()) {
            return;
        }
        let now = Instant::now();
        let profile = self.size_profile();
        let cell = profile.cell;
        let rows = StripRows::new(profile, self.settings.group_tab_scale as f32);
        let scale = rows.icon / REFERENCE_ICON;
        // Width of everything else once every opening cell is fully open:
        // measuring a cell mid-animation would resize the tabs a second time.
        let gap = self.slot_gap();
        let animated: f32 = self
            .slots
            .iter()
            .map(|slot| {
                let extent = slot.layout_extent(now, cell);
                extent.extra * extent.fraction - (cell + gap) * (1.0 - extent.fraction)
            })
            .sum();
        let mut available =
            self.max_content_width() - (self.rest_content_width_at(now) - animated).max(0.0);
        let mut count = 0;
        let mut shown = (0.0, false);
        for slot in &mut self.slots {
            let Some(strip) = &mut slot.strip else {
                continue;
            };
            if strip.scale == scale {
                shown = (strip.tab_width, strip.titled);
            }
            strip.scale = scale;
            strip.rows = rows;
            strip.label_width = (self.dcomp.strip_text_width(&slot.label) * scale
                + 2.0 * LABEL_PADDING * scale)
                .clamp(cell * 0.6, LABEL_MAX * scale)
                .ceil();
            if strip.collapsed {
                let icons = mini_cells(strip.open_members().len()) as f32;
                strip.label_width = strip
                    .label_width
                    .max((icons * strip.mini_pitch() + 2.0 * LABEL_PADDING * scale).ceil());
            }
            count += strip.shown_tabs();
            available += cell - strip.label_width - strip.shown_tabs() as f32 * TAB_GAP * scale;
        }
        let (width, titled) = tab_width(
            available / count.max(1) as f32,
            scale,
            rows.icon + cell - profile.icon,
            self.settings.group_tab_style,
            shown,
        );
        for strip in self.slots.iter_mut().filter_map(|slot| slot.strip.as_mut()) {
            strip.tab_width = width;
            strip.titled = titled;
        }
    }

    /// Widest content the dock can show without scrolling.
    fn max_content_width(&self) -> f32 {
        let monitor = self.mon_w_dips();
        if layout::themed_full_width_active(&self.settings) {
            return monitor;
        }
        let max = (monitor - 16.0).max(200.0);
        self.effective
            .width_dips
            .or(self.settings.dock_custom_width_dips)
            .map_or(max, |width| width.min(max))
    }

    /// Part of slot `index`'s strip at main-axis position `main`.
    pub(crate) fn strip_part_at(&self, index: usize, main: f32) -> Option<StripPart> {
        let strip = self.slots.get(index)?.strip.as_ref()?;
        strip.part_at(main - self.live_slot_center_x(index) + strip.width() * 0.5)
    }

    pub(crate) fn hovered_strip_part(&self) -> Option<StripPart> {
        self.strip_part_at(self.hovered_idx?, self.hover_mouse_x?)
    }

    /// Window of the tab at `main` on slot `index`.
    pub(crate) fn strip_window_at(&self, index: usize, main: f32) -> Option<(usize, u32)> {
        let Some(StripPart::Tab(tab)) = self.strip_part_at(index, main) else {
            return None;
        };
        let tab = self.slots[index].strip.as_ref()?.tabs.get(tab)?;
        Some((tab.hwnd, tab.pid))
    }

    /// Offset of `hwnd`'s tab from the center of slot `index`.
    pub(crate) fn strip_window_offset(&self, index: usize, hwnd: usize) -> f32 {
        self.slots
            .get(index)
            .and_then(|slot| slot.strip.as_ref())
            .and_then(|strip| {
                let tab = strip.tabs.iter().position(|tab| tab.hwnd == hwnd)?;
                Some(strip.part_center(StripPart::Tab(tab)) - strip.width() * 0.5)
            })
            .unwrap_or(0.0)
    }

    /// Windows the hover preview shows for slot `index`: all of them, or just
    /// the hovered tab's. The name in front of tabs has no window of its own.
    pub(crate) fn preview_items(&self, index: usize) -> Vec<PreviewItem> {
        let Some(slot) = self.slots.get(index) else {
            return Vec::new();
        };
        if slot.strip.as_ref().is_none_or(|strip| strip.collapsed) {
            return slot.windows.clone();
        }
        let hovered = self
            .hover_mouse_x
            .and_then(|main| self.strip_window_at(index, main));
        slot.windows
            .iter()
            .filter(|window| Some((window.hwnd, window.pid)) == hovered)
            .cloned()
            .collect()
    }

    /// Arms a drag of the app whose tab is under the press on slot `index`.
    /// Returns `false` when the press is not on a tab. Strips only exist on
    /// horizontal docks, so `mx` is the main axis.
    pub(crate) fn arm_member_drag(&mut self, index: usize, mx: f32, my: f32) -> bool {
        if self.edit.active() {
            return false;
        }
        let Some(StripPart::Tab(tab)) = self.strip_part_at(index, mx) else {
            return false;
        };
        let slot = &self.slots[index];
        let Some(member) = slot
            .strip
            .as_ref()
            .and_then(|strip| strip.tabs.get(tab))
            .map(|tab| tab.member)
        else {
            return false;
        };
        let Some(member_spec) = self
            .settings
            .app_groups
            .iter()
            .find(|group| group.id.eq_ignore_ascii_case(&slot.group_id))
            .and_then(|group| group.executable_paths.get(member))
            .cloned()
        else {
            return false;
        };
        let Some(icon) = slot.group_members.get(member).cloned() else {
            return false;
        };
        self.member_drag = Some(MemberDrag {
            group_id: slot.group_id.clone(),
            member_spec,
            icon,
            start: (mx, my),
            active: false,
            target: None,
        });
        true
    }

    /// Group slot other than `group_id`'s at the pointer.
    fn member_drop_target(&self, group_id: &str, mx: f32, my: f32) -> Option<usize> {
        self.app_slot_at(mx, my).filter(|&index| {
            let slot = &self.slots[index];
            slot.group_index.is_some() && !slot.group_id.eq_ignore_ascii_case(group_id)
        })
    }

    /// Follows the pointer with the dragged app. Returns `false` when no
    /// member drag is armed.
    pub(crate) fn track_member_drag(&mut self, mx: f32, my: f32) -> bool {
        let Some(drag) = &self.member_drag else {
            return false;
        };
        let moved = (mx - drag.start.0).hypot(my - drag.start.1);
        if !drag.active && moved < DRAG_THRESHOLD_PX {
            return true;
        }
        let target = self.member_drop_target(&drag.group_id, mx, my);
        let became_active = !drag.active;
        let retargeted = drag.target != target;
        if let Some(drag) = &mut self.member_drag {
            drag.active = true;
            drag.target = target;
        }
        if became_active {
            self.hide_preview_now();
            self.hover_mouse_x = None;
            self.hovered_idx = None;
        }
        self.show_member_ghost(self.click_screen_point(mx, my));
        if became_active || retargeted {
            self.update_visuals();
        }
        true
    }

    fn show_member_ghost(&self, point: POINT) {
        let Some(drag) = &self.member_drag else {
            return;
        };
        widget_drag_ghost::show_app(point, &self.dcomp, || {
            let key = group_member_icon_key(&drag.icon)?;
            let icon = self.icon_surfaces.get(key.as_ref())?.raw.clone()?;
            let dock_scale =
                (self.settings.display_dock_scale(self.monitor.settings_id()) as f32).max(0.1);
            Some(widget_drag_ghost::AppGhostFrame {
                icon,
                size_dips: self.size_profile().icon,
                dpi: self.dpi,
                raw_dpi: (self.monitor.dpi_scale / dock_scale).max(0.1),
                grab_offset_dips: (0.0, 0.0),
                source_hwnd: self.hwnd,
            })
        });
    }

    /// Drops a dragged app. Returns `false` when the press never became a
    /// drag, so the release still counts as a click on its tab.
    pub(crate) fn finish_member_drag(&mut self, mx: f32, my: f32) -> bool {
        let Some(drag) = self.member_drag.take() else {
            return false;
        };
        if !drag.active {
            return false;
        }
        widget_drag_ghost::end();
        self.pressed_idx = None;
        let under = self
            .app_slot_at(mx, my)
            .and_then(|index| self.slots.get(index));
        let on_source =
            under.is_some_and(|slot| slot.group_id.eq_ignore_ascii_case(&drag.group_id));
        let target_group = under
            .filter(|slot| slot.group_index.is_some())
            .map(|slot| slot.group_id.as_str());
        let changed = match member_drop(&drag.group_id, target_group, on_source) {
            MemberDrop::Stay => false,
            MemberDrop::MoveTo(target) => opentaskbar_core::settings::move_member(
                &mut self.settings,
                &drag.group_id,
                &target,
                &drag.member_spec,
            ),
            MemberDrop::Ungroup => opentaskbar_core::settings::remove_member(
                &mut self.settings,
                &drag.group_id,
                &drag.member_spec,
            ),
        };
        if changed {
            if let Err(error) = self.save_settings_change(&settings::settings_path()) {
                opentaskbar_core::log::error(format!("Could not save app group change: {error}"));
                tray::show_action_error(self.hwnd, &loc::t("ErrorSaveAppGroup"));
            }
            self.reload_settings_live();
        }
        self.update_visuals();
        true
    }

    /// Drops an armed or running member drag without changing anything.
    pub(crate) fn cancel_member_drag(&mut self) {
        if self.member_drag.take().is_some_and(|drag| drag.active) {
            widget_drag_ghost::end();
        }
    }

    /// Draws a dragged group's strip under the pointer instead of one icon.
    pub(crate) fn draw_dragged_group_strip(
        &mut self,
        index: usize,
        pose: DragPose,
        (shelf_top, shelf_height): (f32, f32),
        window_width: f32,
    ) {
        let Some(width) = self.slots[index].strip.as_ref().map(GroupStrip::width) else {
            return;
        };
        let half = width * 0.5;
        let center = pose
            .center
            .clamp(half + 4.0, (window_width - half - 4.0).max(half + 4.0));
        let lift = STRIP_DRAG_LIFT * pose.lift.clamp(0.0, 1.0);
        self.draw_group_strip(index, center, (shelf_top - lift, shelf_height));
    }

    /// Folds slot `index`'s tabs into the group name, or unfolds them.
    pub(crate) fn toggle_group_strip(&mut self, index: usize) {
        let reflow = self.reflow_snapshot();
        let Some(slot) = self.slots.get_mut(index) else {
            return;
        };
        let Some(strip) = &mut slot.strip else {
            return;
        };
        strip.collapsed = !strip.collapsed;
        let collapsed = &mut self.settings.collapsed_app_groups;
        collapsed.retain(|id| *id != slot.group_id);
        if strip.collapsed {
            collapsed.push(slot.group_id.clone());
        }
        self.hide_preview_now();
        self.sync_window_bounds();
        self.finish_reflow(reflow);
        self.update_hovered_index_from_mouse();
        self.ensure_animation();
        self.update_visuals();
        if let Err(error) = self.save_settings_change(&settings::settings_path()) {
            opentaskbar_core::log::error(format!("Could not save collapsed app group: {error}"));
            tray::show_action_error(self.hwnd, &loc::t("ErrorSaveAppGroup"));
        } else if self.reload_msg != 0 {
            // SAFETY: posts a registered message without pointers; this dock
            // ignores its own broadcast.
            unsafe { PostMessageW(HWND_BROADCAST, self.reload_msg, self.hwnd, 0) };
        }
    }

    /// Scale slot `index`'s tab icons grow to under the pointer, per tab;
    /// `None` while nothing magnifies them.
    fn strip_icon_targets(&self, index: usize) -> Option<impl Fn(usize) -> f32 + use<'_>> {
        let strip = self.slots.get(index)?.strip.as_ref()?;
        let pointer = self.hover_mouse_x?;
        if strip.collapsed
            || !fisheye_enabled(&self.settings)
            || self.drag.is_some_and(|drag| drag.active)
            || self.stack_drag.is_some_and(|drag| drag.active)
            || self.widget_drag.is_some_and(|drag| drag.active)
        {
            return None;
        }
        let x = pointer - self.live_slot_center_x(index) + strip.width() * 0.5;
        // Tabs keep their width, so their icons may only use the room inside.
        let peak = layout::compute_no_overlap_max_scale(
            strip.tab_width + strip.gap(),
            strip.rows.icon,
            profile_max_scale_with_animations(&self.settings, &self.icon_animations)
                .min(self.session_max_scale),
        );
        Some(move |tab| {
            layout::fisheye_target_scale_with_profile(
                &self.settings,
                &self.icon_animations,
                self.size_profile(),
                Some(strip.tab_distance(tab, x)),
                0.0,
                peak,
                0.0,
            )
        })
    }

    pub(crate) fn strip_icons_in_motion(&self, index: usize) -> bool {
        let Some(visual) = self.slot_visuals.get(index) else {
            return false;
        };
        if visual.strip_icons.is_empty() {
            return false;
        }
        let target = self.strip_icon_targets(index);
        visual.strip_icons.iter().enumerate().any(|(tab, icon)| {
            let target = target.as_ref().map_or(1.0, |target| target(tab));
            (icon.scale - target).abs() >= 0.004 || icon.scale_velocity.abs() >= 0.02
        })
    }

    /// Steps the tab icons with the spring of the other dock icons. Returns
    /// whether one is still moving.
    pub(crate) fn step_strip_icons(&mut self, dt: f32, (stiffness, damping): (f32, f32)) -> bool {
        let mut moving = false;
        for index in 0..self.slot_visuals.len() {
            if self.slot_visuals[index].strip_icons.is_empty() {
                continue;
            }
            let mut icons = std::mem::take(&mut self.slot_visuals[index].strip_icons);
            let target = self.strip_icon_targets(index);
            for (tab, icon) in icons.iter_mut().enumerate() {
                let (scale, velocity, settled) = layout::step_spring_with(
                    icon.scale,
                    target.as_ref().map_or(1.0, |target| target(tab)),
                    icon.scale_velocity,
                    dt,
                    layout::MAX_FISHEYE_SCALE,
                    stiffness,
                    damping,
                );
                icon.scale = scale;
                icon.scale_velocity = velocity;
                moving |= !settled;
            }
            drop(target);
            self.slot_visuals[index].strip_icons = icons;
        }
        moving
    }

    /// Scale of the largest icon slot `index` shows right now.
    pub(crate) fn drawn_icon_scale(&self, index: usize) -> f32 {
        let slot = self.slots.get(index).map_or(1.0, |slot| slot.scale);
        self.slot_visuals.get(index).map_or(slot, |visual| {
            visual
                .strip_icons
                .iter()
                .fold(slot, |scale, icon| scale.max(icon.scale))
        })
    }

    /// Gives every shown tab of slot `index` an icon visual with its artwork.
    fn bind_strip_icons(&mut self, index: usize) {
        let tabs: Vec<(usize, usize)> = self.slots[index]
            .strip
            .iter()
            .flat_map(|strip| &strip.tabs[..strip.shown_tabs()])
            .map(|tab| (tab.hwnd, tab.member))
            .collect();
        let visual = &mut self.slot_visuals[index];
        let Some(parent) = &visual.strip else {
            return;
        };
        if !visual
            .strip_icons
            .iter()
            .map(|icon| icon.hwnd)
            .eq(tabs.iter().map(|tab| tab.0))
        {
            let mut old = std::mem::take(&mut visual.strip_icons);
            parent.remove_all_children();
            for (hwnd, _) in &tabs {
                let icon = match old.iter().position(|icon| icon.hwnd == *hwnd) {
                    Some(found) => old.swap_remove(found),
                    None => match self.dcomp.create_strip_icon(*hwnd) {
                        Ok(icon) => icon,
                        Err(error) => {
                            opentaskbar_core::log::warn(format!("Group tab has no icon: {error}"));
                            break;
                        }
                    },
                };
                parent.add_child(&icon.icon);
                visual.strip_icons.push(icon);
            }
        }
        for (position, (_, member)) in tabs.iter().enumerate() {
            let Some(icon) = self.slot_visuals[index].strip_icons.get(position) else {
                break;
            };
            let Some(member) = self.slots[index].group_members.get(*member) else {
                continue;
            };
            let key = group_member_icon_key(member).unwrap_or_default();
            let loaded = self.icon_surfaces.get(key.as_ref());
            let generation = loaded.map_or(0, |entry| entry.generation);
            if icon
                .bound
                .as_ref()
                .is_some_and(|(bound, at)| *bound == key && *at == generation)
            {
                continue;
            }
            let key = key.into_owned();
            let (surface, backdrop, surface_px) = if let Some(entry) = loaded {
                (
                    Some(entry.surface.clone()),
                    entry.backdrop.clone(),
                    entry.surface_px,
                )
            } else {
                let label = member.label.clone();
                (self.fallback_surface_for(&label), None, icon_cache::ICON_PX)
            };
            let icon = &mut self.slot_visuals[index].strip_icons[position];
            Self::bind_icon_group(
                &icon.glyph,
                &icon.backdrop,
                surface.as_ref(),
                backdrop.as_ref(),
            );
            icon.surface_px = surface_px.max(1) as f32;
            icon.bound = Some((key, generation));
        }
    }

    /// Draws slot `index`'s strip centered on `center` on the shelf with this
    /// top and height, repainting the surface only when its content changed.
    pub(crate) fn draw_group_strip(
        &mut self,
        index: usize,
        center: f32,
        (shelf_top, shelf_height): (f32, f32),
    ) {
        self.bind_strip_icons(index);
        let dpi = self.dpi;
        let hovered = (self.hovered_idx == Some(index))
            .then(|| self.hovered_strip_part())
            .flatten();
        let receiving = self
            .drag
            .is_some_and(|drag| drag.active && drag.merge_target == Some(index))
            || self
                .member_drag
                .as_ref()
                .is_some_and(|drag| drag.target == Some(index));
        let slot = &self.slots[index];
        let Some(strip) = &slot.strip else {
            return;
        };
        let tabs = strip.tabs[..strip.shown_tabs()]
            .iter()
            .enumerate()
            .map(|(tab_index, tab)| StripTabPaint {
                title: tab.title.clone(),
                active: tab.active,
                hovered: hovered == Some(StripPart::Tab(tab_index)),
            })
            .collect();
        let members = if strip.collapsed {
            strip.open_members()
        } else {
            Vec::new()
        };
        let minis = members
            .iter()
            .take(mini_icons(members.len()))
            .filter_map(|member| slot.group_members.get(*member))
            .map(|member| {
                let icon = group_member_icon_key(member)
                    .and_then(|key| self.icon_surfaces.get(key.as_ref()));
                StripIconPaint {
                    label: member.label.clone(),
                    icon: icon.and_then(|icon| icon.raw.clone()),
                    halo: icon.and_then(|icon| icon.backdrop_halo),
                    generation: icon.map_or(0, |icon| icon.generation),
                }
            })
            .collect();
        let paint = StripPaint {
            label: slot.label.clone(),
            color: group_color(
                design::active_palette(self.is_dark),
                slot.group_index.unwrap_or_default(),
            ),
            label_hovered: hovered == Some(StripPart::Label),
            receiving,
            unread: slot.badge > 0 || slot.attention_lit(),
            tabs,
            minis,
            more_minis: members.len() - mini_icons(members.len()),
            strip: strip.clone(),
            dpi,
            is_dark: self.is_dark,
            ink: design::active_palette(self.is_dark).text_primary,
        };
        let left = center - strip.width() * 0.5;
        let top = shelf_top + strip.rows.top;
        let size = strip.rows.icon;
        let icon_bottom = (strip.rows.tab_height + size) * 0.5;
        // `(center, size, lift)` of every tab icon, from the strip's corner.
        let icons: Vec<(f32, f32, f32)> = self.slot_visuals[index]
            .strip_icons
            .iter()
            .enumerate()
            .map(|(tab, icon)| {
                let press = if hovered == Some(StripPart::Tab(tab)) {
                    slot.press_scale
                } else {
                    1.0
                };
                (
                    strip.tab_icon_start(tab) + size * 0.5,
                    size * icon.scale * press,
                    self.slot_lift(icon.scale, shelf_top, shelf_height),
                )
            })
            .collect();
        let visual = &mut self.slot_visuals[index];
        let Some(node) = &visual.strip else {
            return;
        };
        if visual.bound_strip.as_ref() != Some(&paint) {
            match self.dcomp.create_group_strip_surface(&paint) {
                Ok(surface) => {
                    node.set_content(Some(&surface));
                    visual.bound_strip = Some(paint);
                }
                Err(error) => {
                    opentaskbar_core::log::warn(format!("Group tabs not painted: {error}"));
                }
            }
        }
        node.set_opacity(1.0);
        node.set_transform(1.0, 1.0, (left * dpi).round(), (top * dpi).round());
        for (icon, (center, size, lift)) in visual.strip_icons.iter().zip(icons) {
            let scale = size * dpi / icon.surface_px;
            let (x, y) = (
                (center - size * 0.5) * dpi,
                (icon_bottom - lift - size) * dpi,
            );
            // A resting icon sits on whole pixels, so it stays sharp.
            let (x, y) = if icon.scale == 1.0 {
                (x.round(), y.round())
            } else {
                (x, y)
            };
            icon.icon.set_transform(scale, scale, x, y);
        }
    }
}

/// Theme colour that tells neighbouring groups apart.
fn group_color(palette: design::Palette, group_index: usize) -> design::Rgb {
    let colors = [
        palette.widget_blue,
        palette.success,
        palette.warning,
        palette.accent,
    ];
    colors[group_index % colors.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strip(tabs: usize) -> GroupStrip {
        GroupStrip {
            tabs: (0..tabs)
                .map(|index| GroupTab {
                    hwnd: index + 1,
                    pid: 7,
                    title: format!("Window {index}"),
                    active: false,
                    member: 0,
                })
                .collect(),
            collapsed: false,
            label_width: 60.0,
            tab_width: 100.0,
            titled: true,
            scale: 1.0,
            rows: StripRows::default(),
        }
    }

    #[test]
    fn every_point_of_the_strip_belongs_to_the_part_drawn_there() {
        let strip = strip(3);
        assert_eq!(strip.width(), 60.0 + 3.0 * 104.0);
        assert_eq!(strip.part_at(0.0), Some(StripPart::Label));
        assert_eq!(strip.part_at(59.0), Some(StripPart::Label));
        for index in 0..3 {
            let start = strip.tab_start(index);
            for x in [start, start + 50.0, start + 100.0] {
                assert_eq!(strip.part_at(x), Some(StripPart::Tab(index)), "x {x}");
            }
            assert_eq!(
                strip.part_at(strip.part_center(StripPart::Tab(index))),
                Some(StripPart::Tab(index))
            );
        }
        assert_eq!(strip.part_at(-10.0), None);
        assert_eq!(strip.part_at(strip.width() + 10.0), None);
    }

    #[test]
    fn a_dragged_app_joins_another_group_or_leaves_its_own() {
        assert_eq!(
            member_drop("common", Some("work"), false),
            MemberDrop::MoveTo("work".to_owned())
        );
        // Its own group, under any spelling, keeps it.
        assert_eq!(
            member_drop("common", Some("COMMON"), true),
            MemberDrop::Stay
        );
        assert_eq!(member_drop("common", None, true), MemberDrop::Stay);
        // A plain app or empty space takes it out of the group.
        assert_eq!(member_drop("common", None, false), MemberDrop::Ungroup);
    }

    #[test]
    fn a_collapsed_strip_is_only_its_name() {
        let mut strip = strip(3);
        strip.collapsed = true;
        assert_eq!(strip.width(), 60.0);
        for x in [0.0, 30.0, 60.0] {
            assert_eq!(strip.part_at(x), Some(StripPart::Label), "x {x}");
        }
        assert_eq!(strip.part_at(70.0), None);
        // A window restored or minimized from here flies to the name.
        assert_eq!(strip.part_center(StripPart::Tab(2)), 30.0);
    }

    #[test]
    fn a_collapsed_strip_shows_every_open_app_once() {
        let mut strip = strip(4);
        for (tab, member) in strip.tabs.iter_mut().zip([0, 0, 2, 2]) {
            tab.member = member;
        }
        assert_eq!(strip.open_members(), [0, 2]);
        assert_eq!((mini_icons(5), mini_cells(5)), (5, 5));
        assert_eq!((mini_icons(6), mini_cells(6)), (4, 5));
    }

    #[test]
    fn the_whole_tab_counts_as_near_its_icon() {
        let mut strip = strip(2);
        strip.rows.icon = 34.0;
        let start = strip.tab_start(0);
        assert_eq!(strip.tab_distance(0, start + 20.0), 0.0);
        assert_eq!(strip.tab_distance(0, start + 80.0), 0.0);
        assert!(strip.tab_distance(1, start + 80.0) > 0.0);
        assert!(strip.tab_distance(1, start) > strip.tab_distance(1, start + 80.0));
    }

    #[test]
    fn tabs_shrink_and_then_drop_their_titles() {
        let width = |available| {
            tab_width(
                available,
                1.0,
                44.0,
                GroupTabStyle::IconAndTitle,
                (0.0, false),
            )
        };
        assert_eq!(width(500.0), (TAB_FULL, true));
        assert_eq!(width(107.0), (TAB_MIN_TITLED + TAB_STEP, true));
        assert_eq!(width(TAB_MIN_TITLED - 1.0), (44.0, false));
        assert_eq!(width(-40.0), (44.0, false));
    }

    #[test]
    fn small_changes_of_the_free_room_keep_the_tab_width() {
        let width =
            |available, shown| tab_width(available, 1.0, 44.0, GroupTabStyle::IconAndTitle, shown);
        let shown = (104.0, true);
        for available in [104.0, 108.0, 115.0] {
            assert_eq!(width(available, shown), shown, "room {available}");
        }
        assert_eq!(width(103.0, shown), (92.0, true));
        assert_eq!(width(116.0, shown), (116.0, true));
        // Titles come back only with room to spare, so they cannot blink.
        let icons = (44.0, false);
        assert_eq!(width(TAB_MIN_TITLED, icons), icons);
        assert_eq!(width(TAB_MIN_TITLED + TAB_STEP, icons), (104.0, true));
    }

    #[test]
    fn icon_only_tabs_never_show_a_title() {
        assert_eq!(
            tab_width(500.0, 1.0, 44.0, GroupTabStyle::IconOnly, (0.0, false)),
            (44.0, false)
        );
    }

    #[test]
    fn tab_icons_match_the_dock_icons_and_every_size_fits_the_shelf() {
        for height in [32.0, 40.0, 48.0, 58.0, 66.0, 76.0] {
            let profile = layout::size_profile_for_height(&DockSettings::default(), Some(height));
            let same = StripRows::new(profile, 1.0);
            assert_eq!(same.icon, profile.icon, "shelf {height}");
            for size in [0.7, 1.0, 1.2] {
                let rows = StripRows::new(profile, size);
                assert!(rows.top >= 0.0, "shelf {height} size {size}");
                assert!(
                    rows.line_top >= rows.tab_height,
                    "shelf {height} size {size}"
                );
                assert!(
                    rows.top + rows.height <= profile.shelf,
                    "shelf {height} size {size}"
                );
            }
        }
    }

    #[test]
    fn tabs_follow_the_member_order_of_the_group() {
        let window = |hwnd| PreviewItem {
            hwnd,
            pid: 7,
            title: String::new(),
        };
        let tabs = group_tabs(
            [(1, window(10)), (0, window(20)), (1, window(5))].into_iter(),
            &[],
        );
        let order: Vec<_> = tabs.iter().map(|tab| tab.hwnd).collect();
        assert_eq!(order, [20, 10, 5]);
    }
}
