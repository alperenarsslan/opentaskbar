//! A shareable copy of the visual preferences.
//!
//! The file is an allowlist: only the fields named in [`SharedAppearance`] are ever written
//! or read, so pins, paths, accounts, widget data and per-app overrides cannot travel with
//! it, and nothing in it can name a file, a command or an address. Reading is strict about
//! shape (unknown fields and values are refused) and forgiving about ranges (numbers are
//! clamped like the settings file itself).

use std::fs;
use std::io::{self, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::*;

/// Suggested file extension, without the dot.
pub const APPEARANCE_FILE_EXTENSION: &str = "otlook";
const FORMAT: &str = "OpenTaskbarAppearance";
const VERSION: u32 = 1;
/// A complete file is about 3 KiB; anything near this size is not one of ours.
const MAX_FILE_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppearanceShareError {
    /// The file could not be read or written.
    Io,
    /// Not an appearance file, damaged, too large, or holding a value this build refuses.
    Invalid,
    /// Written by a build with a later schema.
    NewerVersion,
}

/// One list drives the file schema, the copy out of the settings and the copy back, so a
/// field cannot be exported without also being restored by undo.
macro_rules! shared_appearance {
    ($($field:ident: $kind:ty,)+) => {
        #[allow(clippy::struct_excessive_bools)]
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
        #[serde(rename_all = "PascalCase", deny_unknown_fields)]
        pub struct SharedAppearance {
            $(pub $field: $kind,)+
        }

        impl SharedAppearance {
            fn copied_from(settings: &DockSettings) -> Self {
                Self { $($field: Clone::clone(&settings.$field),)+ }
            }

            /// Overwrites the visual preferences and leaves every other setting alone.
            pub fn apply_to(&self, settings: &mut DockSettings) {
                $(settings.$field = Clone::clone(&self.$field);)+
            }
        }
    };
}

shared_appearance! {
    theme: AppTheme,
    dock_background: SurfaceBackground,
    menu_background: SurfaceBackground,
    widget_background: SurfaceBackground,
    settings_background: SurfaceBackground,
    dock_opacity: f64,
    menu_opacity: f64,
    widget_opacity: f64,
    settings_opacity: f64,
    dock_border_thickness: f64,
    menu_border_thickness: f64,
    widget_border_thickness: f64,
    settings_border_thickness: f64,
    dock_border_color: Option<String>,
    menu_border_color: Option<String>,
    widget_border_color: Option<String>,
    settings_border_color: Option<String>,
    dynamic_island_use_theme: bool,
    dynamic_island_background: SurfaceBackground,
    dynamic_island_background_color: Option<String>,
    dynamic_island_opacity: f64,
    dock_shell_style: DockShellStyle,
    island_gap_dips: i32,
    dock_corner_style: DockCornerStyle,
    dock_corner_radius: Option<i32>,
    icon_container_style: IconContainerStyle,
    icon_container_opacity: f64,
    icon_style: IconStyle,
    active_indicator_style: ActiveIndicatorStyle,
    dock_glass_material: DockGlassMaterial,
    glass_rim_style: GlassRimStyle,
    glass_blur_sigma: f64,
    glass_saturation: f64,
    glass_edge_glow: f64,
    glass_pointer_light: bool,
    glass_noise: f64,
    glass_readability: f64,
    smart_glass: bool,
    icon_animations: IconAnimationSettings,
    micro_animations: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct FileOut<'a> {
    format: &'a str,
    version: u32,
    appearance: &'a SharedAppearance,
}

/// Read before the body so a later schema is reported as such, not as damage.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct FileHeader {
    format: String,
    version: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct FileIn {
    #[serde(rename = "Format")]
    _format: String,
    #[serde(rename = "Version")]
    _version: u32,
    appearance: SharedAppearance,
}

impl SharedAppearance {
    /// The current look, with every number in range and unusable colours left out.
    pub fn capture(settings: &DockSettings) -> Self {
        let mut look = Self::copied_from(settings);
        for (color, alpha) in look.colors_mut() {
            if !color.as_deref().is_none_or(|hex| is_color(hex, alpha)) {
                *color = None;
            }
        }
        look.clamped()
    }

    /// Serializes the look. A value written by a later build cannot be described to others,
    /// so it is refused here instead of producing a file no build accepts.
    pub fn encode(&self) -> Result<String, AppearanceShareError> {
        let body = serde_json::to_value(self).map_err(|_| AppearanceShareError::Invalid)?;
        if has_unknown_choice(&body) {
            return Err(AppearanceShareError::Invalid);
        }
        serde_json::to_string_pretty(&FileOut {
            format: FORMAT,
            version: VERSION,
            appearance: self,
        })
        .map_err(|_| AppearanceShareError::Invalid)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, AppearanceShareError> {
        if bytes.len() > MAX_FILE_BYTES {
            return Err(AppearanceShareError::Invalid);
        }
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let header: FileHeader =
            serde_json::from_slice(bytes).map_err(|_| AppearanceShareError::Invalid)?;
        if header.format != FORMAT || header.version == 0 {
            return Err(AppearanceShareError::Invalid);
        }
        if header.version > VERSION {
            return Err(AppearanceShareError::NewerVersion);
        }
        let file: FileIn =
            serde_json::from_slice(bytes).map_err(|_| AppearanceShareError::Invalid)?;
        let mut look = file.appearance;
        let colors_ok = look
            .colors_mut()
            .into_iter()
            .all(|(color, alpha)| color.as_deref().is_none_or(|hex| is_color(hex, alpha)));
        let body = serde_json::to_value(&look).map_err(|_| AppearanceShareError::Invalid)?;
        if !colors_ok || has_unknown_choice(&body) {
            return Err(AppearanceShareError::Invalid);
        }
        Ok(look.clamped())
    }

    /// Writes the look to a file the user picked.
    pub fn save(&self, path: &Path) -> Result<(), AppearanceShareError> {
        fs::write(path, self.encode()?).map_err(|_| AppearanceShareError::Io)
    }

    /// Reads a look without ever loading more than the size limit.
    pub fn load(path: &Path) -> Result<Self, AppearanceShareError> {
        let read = || -> io::Result<Vec<u8>> {
            let mut bytes = Vec::new();
            fs::File::open(path)?
                .take(MAX_FILE_BYTES as u64 + 1)
                .read_to_end(&mut bytes)?;
            Ok(bytes)
        };
        Self::decode(&read().map_err(|_| AppearanceShareError::Io)?)
    }

    /// Every colour, with whether its setting accepts an alpha channel.
    fn colors_mut(&mut self) -> [(&mut Option<String>, bool); 5] {
        [
            (&mut self.dock_border_color, true),
            (&mut self.menu_border_color, true),
            (&mut self.widget_border_color, true),
            (&mut self.settings_border_color, true),
            (&mut self.dynamic_island_background_color, false),
        ]
    }

    /// The same limits the settings file gets when it is loaded.
    fn clamped(mut self) -> Self {
        for (value, min, max) in [
            (&mut self.dock_opacity, 0.0, 1.0),
            (&mut self.menu_opacity, 0.0, 1.0),
            (&mut self.widget_opacity, 0.0, 1.0),
            (&mut self.settings_opacity, 0.0, 1.0),
            (&mut self.dynamic_island_opacity, 0.1, 1.0),
            (&mut self.dock_border_thickness, 0.0, 12.0),
            (&mut self.menu_border_thickness, 0.0, 12.0),
            (&mut self.widget_border_thickness, 0.0, 12.0),
            (&mut self.settings_border_thickness, 0.0, 12.0),
            (&mut self.icon_container_opacity, 0.0, 1.0),
            (&mut self.glass_blur_sigma, 0.0, 36.0),
            (&mut self.glass_saturation, 0.8, 2.0),
            (&mut self.glass_edge_glow, 0.0, 1.0),
            (&mut self.glass_noise, 0.0, 1.0),
            (&mut self.glass_readability, 0.0, 1.0),
        ] {
            *value = value.clamp(min, max);
        }
        self.island_gap_dips = self.island_gap_dips.clamp(0, 200);
        self.dock_corner_radius = self.dock_corner_radius.map(|radius| radius.clamp(0, 48));
        self.icon_animations = self.icon_animations.sanitized();
        self
    }
}

fn is_color(text: &str, alpha: bool) -> bool {
    text.strip_prefix('#').is_some_and(|digits| {
        (digits.len() == 6 || (alpha && digits.len() == 8))
            && digits.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

/// Every visual enum maps a name it does not know to `Unknown`. Colours start with `#`, so
/// no other string in the body can spell it.
fn has_unknown_choice(value: &Value) -> bool {
    match value {
        Value::String(text) => text == "Unknown",
        Value::Array(items) => items.iter().any(has_unknown_choice),
        Value::Object(fields) => fields.values().any(has_unknown_choice),
        _ => false,
    }
}
