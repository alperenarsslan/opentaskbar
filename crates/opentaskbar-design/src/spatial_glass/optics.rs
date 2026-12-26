//! Optical profile and light of the clear dock materials. The curved rim is
//! rasterized into the same bounded surface as the other dock highlights.

use opentaskbar_core::settings::{
    DEFAULT_GLASS_BLUR_SIGMA, DEFAULT_GLASS_READABILITY, DEFAULT_GLASS_SATURATION,
    DockGlassMaterial,
};

use super::SpatialGlassConfig;

/// Refractive index of the rim.
const GLASS_INDEX: f32 = 1.5;
/// Slider default dock opacity (`0.90`).
const DEFAULT_CLEAR_OPACITY: f32 = 0.90;
/// Upper opacity passed to clear glass (clamped below 1.0 so the glass host stays active).
const MAX_CLEAR_OPACITY: f32 = 0.99;
/// Tolerance around slider defaults to absorb `f32`/`f64` round-trip rounding.
const DEFAULT_EPS: f32 = 1e-4;
/// Maximum clear-look blur sigma at slider maximum (36 px), per look.
const THIN_CLEAR_MAX_BLUR: f32 = 18.0;
const LENS_EDGE_MAX_BLUR: f32 = 20.0;
const LIGHT_FROST_MAX_BLUR: f32 = 24.0;
/// Saturation range mapped around neutral `1.0` at the slider default (`1.32`).
const CLEAR_SAT_MIN: f32 = 0.55;
const CLEAR_SAT_MAX: f32 = 1.80;
/// Maximum neutral body tint weight added when dock opacity is pushed above default (`0.90`).
const CLEAR_MAX_TINT_DARK: f32 = 0.45;
const CLEAR_MAX_TINT_LIGHT: f32 = 0.52;
/// Minimum rim light scale at `0.0` dock opacity so low opacity only softens the rim gently.
const CLEAR_MIN_RIM_SCALE: f32 = 0.70;

/// Maps the shared blur slider (`0..=36`, default `9`) around a clear look's base blur.
///
/// At default `9.0` each look keeps its exact base blur (`0.0` for Thin Clear and Lens Edge,
/// `1.8` for Light Frost). Zero maps to no blur and `36.0` maps to a clearly frosted dock
/// while keeping the three looks distinct.
#[must_use]
pub(super) fn clear_blur_sigma(
    material: DockGlassMaterial,
    slider_sigma: f32,
    base_sigma: f32,
) -> f32 {
    let base = if base_sigma.is_finite() {
        base_sigma.max(0.0)
    } else {
        0.0
    };
    if !slider_sigma.is_finite() {
        return base;
    }
    let default = DEFAULT_GLASS_BLUR_SIGMA as f32;
    let s = slider_sigma.clamp(0.0, 36.0);
    if (s - default).abs() <= DEFAULT_EPS {
        return base;
    }
    if s < default {
        return base * (s / default);
    }
    let max_sigma = match material {
        DockGlassMaterial::ThinClear => THIN_CLEAR_MAX_BLUR,
        DockGlassMaterial::LensEdge => LENS_EDGE_MAX_BLUR,
        DockGlassMaterial::LightFrost => LIGHT_FROST_MAX_BLUR,
        DockGlassMaterial::Original | DockGlassMaterial::Unknown => base,
    };
    let t = (s - default) / (36.0 - default);
    base + (max_sigma - base) * t
}

/// Maps the shared vibrancy slider (`0.8..=2.0`, default `1.32`) around neutral `1.0`.
///
/// Default `1.32` maps to exact `1.0` (untouched backdrop); lower values desaturate down to
/// `0.55` and higher values boost vibrancy up to `1.80`.
#[must_use]
pub(super) fn clear_saturation(slider_saturation: f32) -> f32 {
    if !slider_saturation.is_finite() {
        return 1.0;
    }
    let default = DEFAULT_GLASS_SATURATION as f32;
    let s = slider_saturation.clamp(0.8, 2.0);
    if (s - default).abs() <= DEFAULT_EPS {
        return 1.0;
    }
    if s < default {
        CLEAR_SAT_MIN + (1.0 - CLEAR_SAT_MIN) * ((s - 0.8) / (default - 0.8))
    } else {
        1.0 + (CLEAR_SAT_MAX - 1.0) * ((s - default) / (2.0 - default))
    }
}

/// Maps the shared readability slider (`0..=1`, default `0.5`) for clear looks.
///
/// At or below default `0.5` readability stays `0.0` (clear look default); values above
/// `0.5` ramp linearly up to full readability protection (`1.0`) at `1.0`.
#[must_use]
pub(super) fn clear_readability(slider_readability: f32) -> f32 {
    if !slider_readability.is_finite() {
        return 0.0;
    }
    let default = DEFAULT_GLASS_READABILITY as f32;
    let s = slider_readability.clamp(0.0, 1.0);
    if s <= default + DEFAULT_EPS {
        0.0
    } else {
        ((s - default) / (1.0 - default)).clamp(0.0, 1.0)
    }
}

/// Maps the dock opacity (`0..=1`, default `0.90`) for clear looks into
/// `(rim_scale, body_tint)`.
///
/// At default `0.90` this returns `(1.0, 0.0)` so existing clear docks stay identical.
/// Lower opacities soften the rim light gently from `1.0` at `0.90` down to `0.70` at
/// `0.0` without scaling blur or grain; higher opacities add a neutral translucent
/// body veil while keeping the clear rim at full strength.
#[must_use]
pub(super) fn clear_opacity_adjust(surface_opacity: f32, is_dark: bool) -> (f32, f32) {
    if !surface_opacity.is_finite() {
        return (1.0, 0.0);
    }
    let op = surface_opacity.clamp(0.0, 1.0);
    if (op - DEFAULT_CLEAR_OPACITY).abs() <= DEFAULT_EPS {
        return (1.0, 0.0);
    }
    if op < DEFAULT_CLEAR_OPACITY {
        let t = (op / DEFAULT_CLEAR_OPACITY).clamp(0.0, 1.0);
        (CLEAR_MIN_RIM_SCALE + (1.0 - CLEAR_MIN_RIM_SCALE) * t, 0.0)
    } else {
        let t = ((op - DEFAULT_CLEAR_OPACITY) / (MAX_CLEAR_OPACITY - DEFAULT_CLEAR_OPACITY))
            .clamp(0.0, 1.0);
        let max_tint = if is_dark {
            CLEAR_MAX_TINT_DARK
        } else {
            CLEAR_MAX_TINT_LIGHT
        };
        (1.0, max_tint * t)
    }
}

/// Whether a clear look needs a live backdrop brush in the composition tree.
///
/// Thin Clear and Lens Edge at default slider values need none and leave the middle
/// transparent with zero backdrop work.
#[cfg(any(windows, test))]
#[must_use]
pub(super) fn clear_uses_backdrop(config: SpatialGlassConfig) -> bool {
    config.adaptive
        || (config.blur_sigma.is_finite() && config.blur_sigma > 0.0)
        || (config.saturation.is_finite() && (config.saturation - 1.0).abs() > 0.001)
        || (config.readability.is_finite() && config.readability > 0.0)
        || (config.tint_alpha.is_finite() && config.tint_alpha > 0.001)
}

/// Optical shape of one clear look, in DIPs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClearOptics {
    /// Width of the curved rim; everything further inside is flat glass.
    pub bezel: f32,
    /// Glass thickness used for the highlight along the curved edge.
    pub depth: f32,
    /// Strength of the directional rim light (`0.0..=1.0`).
    pub light: f32,
    /// Backdrop blur (`0.0` = perfectly clear).
    pub blur_sigma: f32,
    /// Width of the bright line on the rim, relative to the reference drawing.
    pub line: f32,
}

impl ClearOptics {
    /// Whether to include the curved part of the optical profile.
    pub fn refracts(&self) -> bool {
        self.depth > 0.0
    }

    /// Only a frosted centre needs a live brush at default sliders.
    #[cfg(test)]
    pub(super) fn frost_sigma(self) -> Option<f32> {
        (self.blur_sigma.is_finite() && self.blur_sigma > 0.0).then_some(self.blur_sigma)
    }

    /// `None` for the original glass, which does not use this model.
    pub const fn for_material(material: DockGlassMaterial) -> Option<Self> {
        let (bezel, depth, light, blur_sigma, line) = match material {
            // The reference is drawn enlarged, where its line is a soft gradient. On a
            // real dock the same light falls on one or two pixels and reads as a frame,
            // so the thin look uses less of it on a narrower line.
            DockGlassMaterial::ThinClear => (8.0, 7.0, 0.42, 0.0, 0.7),
            DockGlassMaterial::LensEdge => (23.0, 34.0, 1.0, 0.0, 1.0),
            DockGlassMaterial::LightFrost => (15.0, 15.0, 0.6, 1.8, 1.0),
            DockGlassMaterial::Original | DockGlassMaterial::Unknown => return None,
        };
        Some(Self {
            bezel,
            depth,
            light,
            blur_sigma,
            line,
        })
    }
}

/// Inward shift of the backdrop at `t` (`0` = outer edge, `1` = flat glass) for a
/// convex rim, from Snell's law. The unit is the unit of `depth`.
pub(super) fn edge_shift(t: f32, bezel: f32, depth: f32) -> f32 {
    if t >= 1.0 || bezel <= 0.0 {
        return 0.0;
    }
    let k = 1.0 - t.max(0.0);
    let profile = (1.0 - k.powi(4)).max(0.0).powf(0.25);
    let slope = k.powi(3) / profile.powi(3).max(1e-4) * (depth / bezel).min(1.0);
    let incoming = slope.atan();
    let refracted = (incoming.sin() / GLASS_INDEX).asin();
    depth * (0.35 + 0.65 * profile) * (incoming - refracted).tan()
}

/// Bake the lens highlight once per physical row of the bezel. The profile
/// depends on thickness and scale, never on the desktop or the bar length.
pub(super) fn rim_profile(optics: ClearOptics, radius_px: f32, dpi: f32) -> Vec<f32> {
    let width = (optics.bezel * dpi).min(radius_px);
    if !optics.refracts() || !width.is_finite() || width < 1.0 {
        return Vec::new();
    }
    let bezel = width / dpi;
    (0..width.ceil() as usize)
        .map(|row| {
            let t = (row as f32 + 0.5) / width;
            (edge_shift(t, bezel, optics.depth) / bezel).clamp(0.0, 1.0)
        })
        .collect()
}

/// Premultiplied BGRA rim light: a thin highlight that follows a light from the
/// upper left, its weaker exit on the lower right and a faint inner contact line.
/// The flat middle stays fully transparent.
pub(super) fn rim_light_bgra(
    (width, height): (u32, u32),
    radius_px: f32,
    dpi: f32,
    optics: ClearOptics,
    strength: f32,
) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let mut pixels = vec![0_u8; w * h * 4];
    let light = optics.light * strength;
    if light <= 0.0 || !dpi.is_finite() || dpi <= 0.0 {
        return pixels;
    }
    let radius_px = radius_px.clamp(0.0, width.min(height) as f32 * 0.5);
    let profile = rim_profile(optics, radius_px, dpi);
    let (half_w, half_h) = (w as f32 / dpi * 0.5, h as f32 / dpi * 0.5);
    let radius = radius_px / dpi;
    let bezel = optics.bezel.min(radius).max(1.0);
    let reach = bezel.max(9.0);
    let line_width = (0.75 + 0.35 / dpi) * optics.line;
    let gauss = |v: f32| (-v * v).exp();
    for (index, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = ((index % w) as f32 + 0.5) / dpi - half_w;
        let y = ((index / w) as f32 + 0.5) / dpi - half_h;
        let (a, b) = (x.abs() - half_w + radius, y.abs() - half_h + radius);
        let distance = a.max(0.0).hypot(b.max(0.0)) + a.max(b).min(0.0) - radius;
        let coverage = (0.5 - distance * dpi).clamp(0.0, 1.0);
        let inset = (-distance).max(0.0);
        if coverage <= 0.0 || inset > reach {
            continue;
        }
        let (nx, ny) = if a > 0.0 && b > 0.0 {
            let length = a.hypot(b).max(1e-6);
            (a / length, b / length)
        } else if a > b {
            (1.0, 0.0)
        } else {
            (0.0, 1.0)
        };
        let face = -(nx * x.signum() * 0.5 + ny * y.signum() * 0.866);
        let u = x / half_w;
        let (run, direction) = if face > 0.0 {
            (0.5 + 0.5 * gauss((u + 0.55) / 0.5), face.powf(1.2) * 0.95)
        } else {
            (0.4 + 0.6 * gauss((u - 0.6) / 0.42), (-face).powf(1.6) * 0.7)
        };
        let line = gauss((inset - 0.55) / line_width);
        let bend = profile.get((inset * dpi) as usize).copied().unwrap_or(0.0);
        let lit = (light
            * (line * (0.14 + direction * run)
                + 0.12 * bend * (1.0 - line) * direction * run
                + (-inset / (bezel * 0.22)).exp() * 0.13 * face.max(0.0) * run))
            .clamp(0.0, 0.96);
        let contact = if face < 0.0 { 0.95 } else { 0.5 };
        let dim = (light * 0.3 * gauss((inset - 2.3) / 1.5) * contact
            + 0.1 * line * strength.min(1.0))
        .clamp(0.0, 1.0);
        let white = (lit * coverage * 255.0).round() as u8;
        let alpha = ((1.0 - (1.0 - lit) * (1.0 - dim)) * coverage * 255.0).round() as u8;
        *pixel = [white, white, white, alpha.max(white)];
    }
    pixels
}
