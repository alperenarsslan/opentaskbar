use super::*;
use std::path::PathBuf;

struct Store(PathBuf);

impl Store {
    /// A store that holds the bundled faces, which are valid static fonts.
    fn new(tag: &str, weights: &[u16]) -> Self {
        let store = Self(std::env::temp_dir().join(format!(
            "opentaskbar-downloaded-font-{tag}-{}",
            std::process::id()
        )));
        let _ = std::fs::remove_dir_all(&store.0);
        std::fs::create_dir_all(store.0.join("inter")).expect("store");
        for (weight, bytes) in INTER_WEIGHTS.into_iter().zip(bundled_fonts()) {
            if weights.contains(&weight) {
                std::fs::write(store.face(weight), bytes).expect("face");
            }
        }
        store
    }

    fn face(&self, weight: u16) -> PathBuf {
        self.0.join("inter").join(format!("{weight}.ttf"))
    }

    fn open(&self) -> Option<DownloadedFamily> {
        DownloadedFamily::open(&self.0, INTER_FAMILY)
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn weight_of(font: &DownloadedFamily, weight: u16) -> Option<u16> {
    let name = font.name_for(weight);
    let collection = font.collection_for(name)?;
    downloaded::face_weight(&collection, name, weight)
}

#[test]
fn downloaded_family_reaches_every_stored_weight() {
    let store = Store::new("weights", &INTER_WEIGHTS);
    let font = store.open().expect("downloaded family");
    for weight in INTER_WEIGHTS {
        assert_eq!(weight_of(&font, weight), Some(weight), "{weight}");
    }
    assert!(font.collection_for("Arial").is_none());
}

#[test]
fn missing_weights_use_the_nearest_stored_face() {
    let store = Store::new("nearest", &[400, 700]);
    let font = store.open().expect("downloaded family");
    assert_eq!(weight_of(&font, 400), Some(400));
    assert_eq!(weight_of(&font, 500), Some(400));
    assert_eq!(weight_of(&font, 600), Some(700));
    assert_eq!(weight_of(&font, 700), Some(700));
}

#[test]
fn missing_or_damaged_files_leave_the_default_in_place() {
    let store = Store::new("damaged", &[700]);
    assert!(store.open().is_none(), "the regular face is required");
    std::fs::write(store.face(400), b"not a font").expect("face");
    assert!(store.open().is_none());
    assert!(open_downloaded(INTER_FAMILY, None, &store.0).is_none());
}

#[test]
fn unchanged_files_are_reused_and_changed_files_are_loaded_again() {
    let store = Store::new("refresh", &[400]);
    let open =
        |current: Option<&SelectedFamily>| match open_downloaded(INTER_FAMILY, current, &store.0)
            .expect("downloaded family")
        {
            SelectedFamily::Downloaded(font) => font,
            SelectedFamily::Installed(name) => panic!("unexpected system family {name}"),
        };
    let first = open(None);
    let selected = SelectedFamily::Downloaded(Arc::clone(&first));
    assert!(Arc::ptr_eq(&first, &open(Some(&selected))));

    std::fs::write(store.face(700), FONT_BOLD).expect("face");
    let second = open(Some(&selected));
    assert!(!Arc::ptr_eq(&first, &second));
    assert_eq!(weight_of(&first, 700), Some(400));
    assert_eq!(weight_of(&second, 700), Some(700));
}

/// A dock that is already running keeps text formats by family name. Repairing one
/// of the other weights leaves that name alone, so the revision has to change.
#[test]
fn a_repaired_weight_changes_the_revision_but_a_reload_does_not() {
    let store = Store::new("revision", &[400, 700]);
    std::fs::write(store.face(500), b"damaged").expect("face");
    let first = open_downloaded(INTER_FAMILY, None, &store.0).expect("downloaded family");
    let reloaded = open_downloaded(INTER_FAMILY, Some(&first), &store.0).expect("same files");
    assert_ne!(revision_of(Some(&first)), 0);
    assert_eq!(revision_of(Some(&first)), revision_of(Some(&reloaded)));

    std::fs::write(store.face(500), FONT_MEDIUM).expect("face");
    let repaired = open_downloaded(INTER_FAMILY, Some(&first), &store.0).expect("repaired family");
    assert_eq!(first.name(), repaired.name());
    assert_ne!(revision_of(Some(&first)), revision_of(Some(&repaired)));
}

#[test]
fn system_fonts_share_one_revision() {
    assert_eq!(revision_of(None), 0);
    let installed = SelectedFamily::Installed("Arial".to_owned());
    assert_eq!(revision_of(Some(&installed)), 0);
}

#[test]
fn unknown_families_do_not_reach_the_store() {
    let store = Store::new("unknown", &INTER_WEIGHTS);
    for family in ["", "   ", "No Such Family 7f3a", "../inter"] {
        assert!(
            resolve_selection(family, None, &store.0).is_none(),
            "{family}"
        );
    }
}

#[test]
fn installed_families_are_not_offered_for_download() {
    assert_eq!(downloadable_family("No Such Family 7f3a"), None);
    for family in opentaskbar_core::google_fonts::CATALOG.iter().take(8) {
        assert_eq!(
            downloadable_family(family).is_some(),
            !font_family_installed(family),
            "{family}"
        );
    }
}
