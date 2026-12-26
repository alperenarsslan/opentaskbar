//! Text rendering with a family from the app's own font store.
//!
//! The files are opened through a private DirectWrite collection instead of the
//! session font table. Nothing is registered with the system, so there is nothing
//! to release on exit, and the process-wide copy of the system collection does
//! not need to be refreshed for a font that arrived while the app is running.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use opentaskbar_core::google_fonts::{self, FamilyStamp, StoredFace};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_SIMULATIONS_BOLD, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWriteCreateFactory, IDWriteFactory5,
    IDWriteFont, IDWriteFontCollection,
};
use windows::core::{BOOL, HSTRING, Interface};

/// A stored family that DirectWrite accepted.
pub(super) struct DownloadedFamily {
    pub(super) family: &'static str,
    /// Differs for every opened set of files, see [`super::font_revision`].
    pub(super) revision: u64,
    stamp: FamilyStamp,
    collection: IDWriteFontCollection,
    /// Family names to request for weights 500 and 600.
    medium: String,
    semibold: String,
}

impl DownloadedFamily {
    /// Opens the stored files of `family` below `root`. `None` when the regular
    /// face is missing or damaged, or when DirectWrite does not list the family.
    pub(super) fn open(root: &Path, family: &'static str) -> Option<Self> {
        static NEXT_REVISION: AtomicU64 = AtomicU64::new(1);
        // Taken first: a file replaced during the load then changes the stamp.
        let stamp = google_fonts::family_stamp(root, family);
        let stored = google_fonts::read_family(root, family)?;
        let collection = private_collection(&stored.faces)
            .inspect_err(|error| {
                opentaskbar_core::log::warn(format!("Could not load the stored font: {error}"));
            })
            .ok()?;
        face_weight(&collection, family, 400)?;
        let offered = |weight| stored.faces.iter().any(|face| face.weight == weight);
        Some(Self {
            family,
            revision: NEXT_REVISION.fetch_add(1, Ordering::Relaxed),
            stamp,
            medium: name_for_weight(&collection, family, "Medium", 500, offered(500)),
            semibold: name_for_weight(&collection, family, "SemiBold", 600, offered(600)),
            collection,
        })
    }

    /// `true` while the files on disk are the ones this value was opened from.
    pub(super) fn is_current(&self, root: &Path) -> bool {
        self.stamp == google_fonts::family_stamp(root, self.family)
    }

    /// `true` when both values were opened from the same files.
    #[cfg(feature = "gpui")]
    pub(super) fn same_files(&self, other: &Self) -> bool {
        self.family == other.family && self.stamp == other.stamp
    }

    pub(super) fn name_for(&self, weight: u16) -> &str {
        match weight {
            500 => &self.medium,
            600 => &self.semibold,
            _ => self.family,
        }
    }

    pub(super) fn collection_for(&self, family: &str) -> Option<IDWriteFontCollection> {
        [self.family, self.medium.as_str(), self.semibold.as_str()]
            .into_iter()
            .any(|name| name.eq_ignore_ascii_case(family))
            .then(|| self.collection.clone())
    }
}

fn private_collection(faces: &[StoredFace]) -> windows::core::Result<IDWriteFontCollection> {
    // SAFETY: every interface is created here and kept alive by the call that uses
    // it; the paths are NUL-terminated and outlive their calls.
    unsafe {
        let factory: IDWriteFactory5 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let builder = factory.CreateFontSetBuilder()?;
        for face in faces {
            let path = HSTRING::from(face.path.as_path());
            let file = factory.CreateFontFileReference(&path, None)?;
            builder.AddFontFile(&file)?;
        }
        let set = builder.CreateFontSet()?;
        factory.CreateFontCollectionFromFontSet(&set)?.cast()
    }
}

/// Weight of the file DirectWrite picks for `weight` under `family`, or `None`
/// when the collection has no such family.
///
/// DirectWrite thickens a lighter face when a family has no bold one and reports the
/// requested weight for it. That is not a stored face, so the file behind it counts.
pub(super) fn face_weight(
    collection: &IDWriteFontCollection,
    family: &str,
    weight: u16,
) -> Option<u16> {
    let mut index = 0u32;
    let mut exists = BOOL(0);
    // SAFETY: the out-parameters are live locals and the collection is alive.
    unsafe {
        collection
            .FindFamilyName(&HSTRING::from(family), &raw mut index, &raw mut exists)
            .ok()?;
        if !exists.as_bool() {
            return None;
        }
        let faces = collection.GetFontFamily(index).ok()?;
        let font = faces
            .GetFirstMatchingFont(
                DWRITE_FONT_WEIGHT(i32::from(weight)),
                DWRITE_FONT_STRETCH_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
            )
            .ok()?;
        let synthesized =
            |font: &IDWriteFont| font.GetSimulations().0 & DWRITE_FONT_SIMULATIONS_BOLD.0 != 0;
        if !synthesized(&font) {
            return u16::try_from(font.GetWeight().0).ok();
        }
        // Only the heaviest stored face is ever thickened.
        (0..faces.GetFontCount())
            .filter_map(|index| faces.GetFont(index).ok())
            .filter(|font| !synthesized(font))
            .filter_map(|font| u16::try_from(font.GetWeight().0).ok())
            .max()
    }
}

/// The family name that reaches `weight`. Files of the middle weights often carry
/// a separate legacy family ("Family Medium"); when the collection groups by that
/// name, asking for the weight under the plain name would miss the face (#424).
/// A weight the family does not offer uses the nearest face of the plain name.
fn name_for_weight(
    collection: &IDWriteFontCollection,
    family: &str,
    style: &str,
    weight: u16,
    offered: bool,
) -> String {
    let legacy = format!("{family} {style}");
    if offered
        && face_weight(collection, family, weight) != Some(weight)
        && face_weight(collection, &legacy, weight) == Some(weight)
    {
        legacy
    } else {
        family.to_owned()
    }
}
