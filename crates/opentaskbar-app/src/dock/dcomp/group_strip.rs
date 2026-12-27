//! Painter of an app group's window tabs (see `dock::group_tabs`).
// Direct2D drawing is FFI; every call runs inside `DcompEngine::draw_surface`.
#![allow(clippy::undocumented_unsafe_blocks)]

use super::ink::Ink;
use crate::dock::StripIconVisual;
use crate::dock::dcomp::*;
use crate::dock::group_tabs::{GroupStrip, STRIP_TEXT_DIPS};

/// Everything the strip surface shows; an equal value needs no repaint.
#[derive(Clone, PartialEq)]
#[allow(clippy::struct_excessive_bools)] // independent paint inputs
pub(crate) struct StripPaint {
    pub(crate) label: String,
    pub(crate) color: design::Rgb,
    pub(crate) label_hovered: bool,
    /// A dragged app is about to drop into this group.
    pub(crate) receiving: bool,
    pub(crate) unread: bool,
    pub(crate) tabs: Vec<StripTabPaint>,
    /// Open apps of a collapsed strip, and how many more there are.
    pub(crate) minis: Vec<StripIconPaint>,
    pub(crate) more_minis: usize,
    pub(crate) strip: GroupStrip,
    pub(crate) dpi: f32,
    pub(crate) is_dark: bool,
    pub(crate) ink: design::Rgb,
}

/// Tab behind an icon; the icon itself is a visual of its own.
#[derive(Clone, PartialEq)]
pub(crate) struct StripTabPaint {
    pub(crate) title: String,
    pub(crate) active: bool,
    pub(crate) hovered: bool,
}

#[derive(Clone)]
pub(crate) struct StripIconPaint {
    pub(crate) label: String,
    pub(crate) icon: Option<RawIcon>,
    pub(crate) halo: Option<GlyphHalo>,
    pub(crate) generation: u64,
}

impl PartialEq for StripIconPaint {
    /// `generation` stands in for the icon pixels.
    fn eq(&self, other: &Self) -> bool {
        self.label == other.label && self.generation == other.generation
    }
}

impl DcompEngine {
    pub(crate) fn strip_text_width(&self, text: &str) -> f32 {
        measure_text(self, text, STRIP_TEXT_DIPS, true)
    }

    /// Empty icon visual for the tab of window `hwnd`.
    pub(crate) fn create_strip_icon(&self, hwnd: usize) -> Result<StripIconVisual> {
        let (icon, glyph, backdrop) = (
            self.create_node()?,
            self.create_node()?,
            self.create_node()?,
        );
        icon.add_child(&backdrop);
        icon.add_child(&glyph);
        Ok(StripIconVisual {
            hwnd,
            icon,
            glyph,
            backdrop,
            bound: None,
            surface_px: 1.0,
            scale: 1.0,
            scale_velocity: 0.0,
        })
    }

    pub(crate) fn create_group_strip_surface(
        &self,
        paint: &StripPaint,
    ) -> Result<IDCompositionSurface> {
        let width_px = (paint.strip.width() * paint.dpi).ceil().max(1.0) as u32;
        let height_px = (paint.strip.rows.height * paint.dpi).ceil().max(1.0) as u32;
        self.draw_surface(width_px, height_px, |dc, _, _| unsafe {
            let previous = set_dpi_transform(dc, paint.dpi);
            let drawn = self.paint_group_strip(dc, paint);
            dc.SetTransform(&raw const previous);
            drawn
        })
    }

    /// # Safety
    /// `dc` must be between `BeginDraw` and `EndDraw`.
    unsafe fn paint_group_strip(&self, dc: &ID2D1DeviceContext, paint: &StripPaint) -> Result<()> {
        let ink = Ink::new(self, dc, (0.0, 0.0), paint.is_dark)?;
        let strip = &paint.strip;
        let k = strip.scale;
        let rows = strip.rows;
        let bottom = rows.tab_height;
        let radius = 7.0 * k;
        let text_size = STRIP_TEXT_DIPS * k;
        unsafe {
            ink.fill(
                (0.0, rows.line_top, strip.width(), rows.height),
                (rows.height - rows.line_top) * 0.5,
                paint.color,
                1.0,
            )?;

            let (red, green, blue) = paint.color;
            let on_color = design::tokens::Rgba::from_rgb(red, green, blue)
                .best_foreground(design::active_accent_text(), 4.5);
            let label = if strip.collapsed {
                // The name moves down to make room for the open apps.
                let active = strip.tabs.iter().any(|tab| tab.active);
                let tile = (0.0, 0.0, strip.label_width, bottom);
                ink.fill(tile, radius, paint.ink, if active { 0.20 } else { 0.07 })?;
                (0.0, (bottom * 0.56).round(), strip.label_width, bottom)
            } else {
                let inset = (bottom * 0.16).round();
                (0.0, inset, strip.label_width, bottom - inset)
            };
            ink.fill(label, radius, paint.color, 1.0)?;
            if paint.label_hovered || paint.receiving {
                ink.fill(
                    label,
                    radius,
                    (on_color.r, on_color.g, on_color.b),
                    if paint.receiving { 0.28 } else { 0.14 },
                )?;
            }
            let text_pad = 8.0 * k;
            ink.text(
                &paint.label,
                text_size,
                true,
                0,
                (label.0 + text_pad, label.1, label.2 - text_pad, label.3),
                (on_color.r, on_color.g, on_color.b),
                1.0,
            )?;
            if paint.unread {
                let dot = 7.0 * k;
                ink.fill(
                    (
                        label.2 - dot,
                        label.1 - dot * 0.3,
                        label.2,
                        label.1 + dot * 0.7,
                    ),
                    dot * 0.5,
                    ink.pal.danger,
                    1.0,
                )?;
            }

            let size = strip.mini_size();
            let cells = paint.minis.len() + usize::from(paint.more_minis > 0);
            let row_width = cells as f32 * strip.mini_pitch() - 3.0 * k;
            let mini_top = (label.1 - size) * 0.5;
            let mini = |index: usize| {
                let left =
                    (strip.label_width - row_width) * 0.5 + index as f32 * strip.mini_pitch();
                (left, mini_top, left + size, mini_top + size)
            };
            for (index, app) in paint.minis.iter().enumerate() {
                let rect = mini(index);
                if let Some(icon) = &app.icon {
                    if let Some(halo) = app.halo {
                        let halo = glyph_backdrop_pixels(icon, halo);
                        draw_premultiplied(dc, &halo, icon.width, icon.height, ink.d2d(rect))?;
                    }
                    let mut pixels = icon.pixels.to_vec();
                    opentaskbar_platform::icon_cache::straight_to_premultiplied(&mut pixels);
                    draw_premultiplied(dc, &pixels, icon.width, icon.height, ink.d2d(rect))?;
                } else if let Some(letter) = app.label.chars().next() {
                    let letter = letter.to_uppercase().to_string();
                    ink.text(&letter, text_size, true, 0, rect, paint.ink, 0.9)?;
                }
            }
            if paint.more_minis > 0 {
                let more = format!("+{}", paint.more_minis);
                let rect = mini(paint.minis.len());
                ink.text(&more, text_size * 0.85, true, 0, rect, paint.ink, 0.9)?;
            }

            for (index, tab) in paint.tabs.iter().enumerate() {
                let left = strip.tab_start(index);
                let right = left + strip.tab_width;
                let fill = if tab.active {
                    0.20
                } else if tab.hovered {
                    0.14
                } else {
                    0.07
                };
                ink.fill((left, 0.0, right, bottom), radius, paint.ink, fill)?;
                if strip.titled {
                    ink.text(
                        &tab.title,
                        text_size,
                        tab.active,
                        1,
                        (
                            strip.tab_icon_start(index) + rows.icon + 6.0 * k,
                            0.0,
                            right - 6.0 * k,
                            bottom,
                        ),
                        paint.ink,
                        if tab.active || tab.hovered { 1.0 } else { 0.82 },
                    )?;
                }
            }
        }
        Ok(())
    }
}
