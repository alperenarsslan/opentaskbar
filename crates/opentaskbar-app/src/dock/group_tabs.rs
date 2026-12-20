//! Window tabs of an app group with open windows.
//!
//! The group stays one dock slot. While it has open windows, that slot widens
//! into a strip: the group's coloured name followed by one tab per window, all
//! joined by a line in the group colour. Layout, painting and hit testing read
//! the same [`GroupStrip`].

use crate::dock::dcomp::{StripPaint, StripTabPaint};
use crate::dock::*;

/// Cell size the strip sizes below are authored for (DIPs).
const REFERENCE_CELL: f32 = 44.0;
/// Space before every tab (DIPs).
const TAB_GAP: f32 = 4.0;
const TAB_FULL: f32 = 136.0;
/// Narrowest tab that still shows its title; a narrower one is icon-only.
const TAB_MIN_TITLED: f32 = 76.0;
const TAB_ICON_ONLY: f32 = 34.0;
const LABEL_PADDING: f32 = 10.0;
const LABEL_MAX: f32 = 120.0;
/// Text size of the group name and the tab titles.
pub(crate) const STRIP_TEXT_DIPS: f32 = 11.5;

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
    /// Measured by [`DockState::layout_group_strips`]; zero until then.
    pub(crate) label_width: f32,
    pub(crate) tab_width: f32,
    pub(crate) titled: bool,
    pub(crate) scale: f32,
}

impl GroupStrip {
    pub(crate) fn gap(&self) -> f32 {
        TAB_GAP * self.scale
    }

    pub(crate) fn width(&self) -> f32 {
        self.label_width + self.tabs.len() as f32 * (self.tab_width + self.gap())
    }

    /// Start of tab `index`, from the strip's left edge.
    pub(crate) fn tab_start(&self, index: usize) -> f32 {
        self.label_width + self.gap() + index as f32 * (self.tab_width + self.gap())
    }

    pub(crate) fn part_center(&self, part: StripPart) -> f32 {
        match part {
            StripPart::Label => self.label_width * 0.5,
            StripPart::Tab(index) => self.tab_start(index) + self.tab_width * 0.5,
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
        if into_tabs < 0.0 {
            return Some(StripPart::Label);
        }
        let index = (into_tabs / (self.tab_width + self.gap()).max(1.0)) as usize;
        Some(StripPart::Tab(index.min(self.tabs.len() - 1)))
    }
}

/// Width of every tab when `available` DIPs are left for each one, and whether
/// it has room for a title. `scale` follows the dock size.
fn tab_width(available: f32, scale: f32) -> (f32, bool) {
    if available >= TAB_MIN_TITLED * scale {
        (available.min(TAB_FULL * scale).floor(), true)
    } else {
        (TAB_ICON_ONLY * scale, false)
    }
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
        let cell = self.size_profile().cell;
        let scale = cell / REFERENCE_CELL;
        let widened: f32 = self
            .slots
            .iter()
            .map(|slot| {
                let extent = slot.layout_extent(now, cell);
                extent.extra * extent.fraction
            })
            .sum();
        let mut available =
            self.max_content_width() - (self.rest_content_width_at(now) - widened).max(0.0);
        let mut count = 0;
        for slot in &mut self.slots {
            let Some(strip) = &mut slot.strip else {
                continue;
            };
            strip.scale = scale;
            strip.label_width = (self.dcomp.strip_text_width(&slot.label) * scale
                + 2.0 * LABEL_PADDING * scale)
                .clamp(cell * 0.6, LABEL_MAX * scale)
                .ceil();
            count += strip.tabs.len();
            available += cell - strip.label_width - strip.tabs.len() as f32 * TAB_GAP * scale;
        }
        let (width, titled) = tab_width(available / count.max(1) as f32, scale);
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
    /// the hovered tab's. The group name has no window, so it shows none.
    pub(crate) fn preview_items(&self, index: usize) -> Vec<PreviewItem> {
        let Some(slot) = self.slots.get(index) else {
            return Vec::new();
        };
        if slot.strip.is_none() {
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

    /// Draws slot `index`'s strip centered on `center` with its bottom edge on
    /// `bottom`, repainting the surface only when its content changed.
    pub(crate) fn draw_group_strip(&mut self, index: usize, center: f32, bottom: f32) {
        let dpi = self.dpi;
        let height = self.size_profile().icon;
        let hovered = (self.hovered_idx == Some(index))
            .then(|| self.hovered_strip_part())
            .flatten();
        let receiving = self
            .drag
            .is_some_and(|drag| drag.active && drag.merge_target == Some(index));
        let slot = &self.slots[index];
        let Some(strip) = &slot.strip else {
            return;
        };
        let tabs = strip
            .tabs
            .iter()
            .enumerate()
            .map(|(tab_index, tab)| {
                let icon = slot
                    .group_members
                    .get(tab.member)
                    .and_then(group_member_icon_key)
                    .and_then(|key| self.icon_surfaces.get(key.as_ref()));
                StripTabPaint {
                    title: tab.title.clone(),
                    active: tab.active,
                    hovered: hovered == Some(StripPart::Tab(tab_index)),
                    icon: icon.and_then(|icon| icon.raw.clone()),
                    halo: icon.and_then(|icon| icon.backdrop_halo),
                    icon_generation: icon.map_or(0, |icon| icon.generation),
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
            strip: strip.clone(),
            height,
            dpi,
            is_dark: self.is_dark,
            ink: design::active_palette(self.is_dark).text_primary,
        };
        let left = center - strip.width() * 0.5;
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
        node.set_transform(
            1.0,
            1.0,
            (left * dpi).round(),
            ((bottom - height) * dpi).round(),
        );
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
            label_width: 60.0,
            tab_width: 100.0,
            titled: true,
            scale: 1.0,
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
    fn tabs_shrink_and_then_drop_their_titles() {
        assert_eq!(tab_width(500.0, 1.0), (TAB_FULL, true));
        assert_eq!(tab_width(100.0, 1.0), (100.0, true));
        assert_eq!(tab_width(TAB_MIN_TITLED - 1.0, 1.0), (TAB_ICON_ONLY, false));
        assert_eq!(tab_width(-40.0, 1.0), (TAB_ICON_ONLY, false));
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
