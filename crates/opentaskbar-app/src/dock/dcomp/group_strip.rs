//! Painter of an app group's window tabs (see `dock::group_tabs`).
// Direct2D drawing is FFI; every call runs inside `DcompEngine::draw_surface`.
#![allow(clippy::undocumented_unsafe_blocks)]

use super::ink::Ink;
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
    pub(crate) strip: GroupStrip,
    pub(crate) height: f32,
    pub(crate) dpi: f32,
    pub(crate) is_dark: bool,
    pub(crate) ink: design::Rgb,
}

#[derive(Clone)]
pub(crate) struct StripTabPaint {
    pub(crate) title: String,
    pub(crate) active: bool,
    pub(crate) hovered: bool,
    pub(crate) icon: Option<RawIcon>,
    pub(crate) halo: Option<GlyphHalo>,
    pub(crate) icon_generation: u64,
}

impl PartialEq for StripTabPaint {
    /// `icon_generation` stands in for the icon pixels.
    fn eq(&self, other: &Self) -> bool {
        self.title == other.title
            && self.active == other.active
            && self.hovered == other.hovered
            && self.icon_generation == other.icon_generation
    }
}

impl DcompEngine {
    pub(crate) fn strip_text_width(&self, text: &str) -> f32 {
        measure_text(self, text, STRIP_TEXT_DIPS, true)
    }

    pub(crate) fn create_group_strip_surface(
        &self,
        paint: &StripPaint,
    ) -> Result<IDCompositionSurface> {
        let width_px = (paint.strip.width() * paint.dpi).ceil().max(1.0) as u32;
        let height_px = (paint.height * paint.dpi).ceil().max(1.0) as u32;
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
        let line = 2.5 * k;
        let bottom = paint.height - line - 2.5 * k;
        let radius = 7.0 * k;
        let text_size = STRIP_TEXT_DIPS * k;
        unsafe {
            ink.fill(
                (0.0, paint.height - line, strip.width(), paint.height),
                line * 0.5,
                paint.color,
                1.0,
            )?;

            let (red, green, blue) = paint.color;
            let on_color = design::tokens::Rgba::from_rgb(red, green, blue)
                .best_foreground(design::active_accent_text(), 4.5);
            let label_inset = (bottom * 0.16).round();
            let label = (0.0, label_inset, strip.label_width, bottom - label_inset);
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
                let size = (20.0 * k).min(bottom - 4.0);
                let icon_left = if strip.titled {
                    left + 7.0 * k
                } else {
                    left + (strip.tab_width - size) * 0.5
                };
                let icon_top = (bottom - size) * 0.5;
                let icon_rect = (icon_left, icon_top, icon_left + size, icon_top + size);
                if let Some(icon) = &tab.icon {
                    if let Some(halo) = tab.halo {
                        let halo = glyph_backdrop_pixels(icon, halo);
                        draw_premultiplied(dc, &halo, icon.width, icon.height, ink.d2d(icon_rect))?;
                    }
                    let mut pixels = icon.pixels.to_vec();
                    opentaskbar_platform::icon_cache::straight_to_premultiplied(&mut pixels);
                    draw_premultiplied(dc, &pixels, icon.width, icon.height, ink.d2d(icon_rect))?;
                } else if let Some(letter) = tab.title.chars().next() {
                    ink.text(
                        &letter.to_uppercase().to_string(),
                        text_size,
                        true,
                        0,
                        icon_rect,
                        paint.ink,
                        0.9,
                    )?;
                }
                if strip.titled {
                    ink.text(
                        &tab.title,
                        text_size,
                        tab.active,
                        1,
                        (icon_rect.2 + 6.0 * k, 0.0, right - 6.0 * k, bottom),
                        paint.ink,
                        if tab.active || tab.hovered { 1.0 } else { 0.82 },
                    )?;
                }
            }
        }
        Ok(())
    }
}
