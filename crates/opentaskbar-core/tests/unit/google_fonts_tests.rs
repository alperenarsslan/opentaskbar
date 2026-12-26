use super::*;

use std::cell::{Cell, RefCell};

const FAMILY: &str = "Inter";

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "opentaskbar-google-fonts-{tag}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("temp dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The bundled faces double as fixtures: static fonts with a typographic family.
fn fixture(weight: u16) -> Vec<u8> {
    let style = match weight {
        400 => "Regular",
        500 => "Medium",
        600 => "SemiBold",
        _ => "Bold",
    };
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../resources/fonts")
        .join(format!("{FAMILY}-{style}.ttf"));
    fs::read(path).expect("bundled font")
}

fn face_css(family: &str, weight: u16, url: &str) -> String {
    format!(
        "@font-face {{\n  font-family: '{family}';\n  font-style: normal;\n  font-weight: {weight};\n  src: url({url}) format('truetype');\n}}\n"
    )
}

fn file_url(weight: u16) -> String {
    format!("https://fonts.gstatic.com/s/inter/v1/{weight}.ttf")
}

fn family_css(weights: &[u16]) -> Vec<u8> {
    weights
        .iter()
        .map(|weight| face_css(FAMILY, *weight, &file_url(*weight)))
        .collect::<String>()
        .into_bytes()
}

/// Serves the stylesheet and the bundled faces without any network access.
fn serve(url: &AllowedUrl, weights: &[u16]) -> Vec<u8> {
    match url.resource() {
        Resource::Css => family_css(weights),
        Resource::File => {
            let name = url.path().rsplit('/').next().expect("file name");
            fixture(name.trim_end_matches(".ttf").parse().expect("weight"))
        }
    }
}

fn install_fixture(root: &Path, weights: &[u16]) -> Result<(), FontError> {
    install(root, FAMILY, &|| false, &mut |url| Ok(serve(url, weights)))
}

fn stored_weights(root: &Path) -> Vec<u16> {
    read_family(root, FAMILY)
        .map(|stored| stored.faces.iter().map(|face| face.weight).collect())
        .unwrap_or_default()
}

fn table_record(font: &[u8], tag: [u8; 4]) -> usize {
    let count = usize::from(u16::from_be_bytes([font[4], font[5]]));
    (0..count)
        .map(|index| 12 + index * 16)
        .find(|record| font[*record..*record + 4] == tag)
        .expect("table record")
}

#[test]
fn catalog_is_sorted_unique_and_maps_to_safe_folders() {
    let lower: Vec<String> = CATALOG.iter().map(|name| name.to_lowercase()).collect();
    assert!(lower.windows(2).all(|pair| pair[0] < pair[1]));
    let mut folders = std::collections::HashSet::new();
    for family in CATALOG {
        assert!(
            family
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == ' '),
            "{family}"
        );
        assert!(folders.insert(folder_name(family)), "{family}");
        let css = format!("https://{CSS_HOST}{}", AllowedUrl::css(family).path());
        assert_eq!(
            AllowedUrl::parse(&css, Resource::Css),
            Some(AllowedUrl::css(family))
        );
    }
}

#[test]
fn catalog_lookup_ignores_case_and_rejects_unknown_names() {
    assert_eq!(catalog_family(" open sans "), Some("Open Sans"));
    assert_eq!(catalog_family(""), None);
    assert_eq!(catalog_family("../Open Sans"), None);
}

#[test]
fn css_request_asks_for_the_interface_weights() {
    let url = AllowedUrl::css("Roboto Slab");
    assert_eq!(url.host(), "fonts.googleapis.com");
    assert_eq!(url.path(), "/css2?family=Roboto+Slab:wght@400;500;600;700");
}

#[test]
fn urls_outside_the_allowed_hosts_are_rejected() {
    assert!(AllowedUrl::parse(&file_url(400), Resource::File).is_some());
    let too_long = format!("https://fonts.gstatic.com/{}", "a".repeat(MAX_URL_BYTES));
    for url in [
        "http://fonts.gstatic.com/s/a.ttf",
        "https://fonts.gstatic.com",
        "https://fonts.gstatic.com:8443/s/a.ttf",
        "https://fonts.gstatic.com.example.com/s/a.ttf",
        "https://user@fonts.gstatic.com/s/a.ttf",
        "https://fonts.gstatic.com@example.com/s/a.ttf",
        "https://example.com/fonts.gstatic.com/a.ttf",
        "https://fonts.googleapis.com/s/a.ttf",
        "https://fonts.gstatic.com\\@example.com/a.ttf",
        "https://fonts.gstatic.com/s/../../a.ttf",
        "https://fonts.gstatic.com/s/a b.ttf",
        "https://fonts.gstatic.com/s/a\r\nHost: example.com",
        "//fonts.gstatic.com/s/a.ttf",
        "/s/a.ttf",
        "file:///C:/a.ttf",
        too_long.as_str(),
    ] {
        assert_eq!(AllowedUrl::parse(url, Resource::File), None, "{url}");
    }
    assert_eq!(AllowedUrl::parse(&file_url(400), Resource::Css), None);
}

#[test]
fn css_faces_are_parsed_and_sorted() {
    let faces = parse_css(&family_css(&[700, 400]), FAMILY).expect("faces");
    assert_eq!(
        faces.iter().map(|face| face.weight).collect::<Vec<_>>(),
        [400, 700]
    );
    assert_eq!(faces[0].url.host(), "fonts.gstatic.com");
    assert_eq!(faces[0].url.path(), "/s/inter/v1/400.ttf");
}

#[test]
fn unexpected_css_is_rejected() {
    let ok = face_css(FAMILY, 400, &file_url(400));
    let cases = [
        String::new(),
        "<!DOCTYPE html><title>Sign in</title>".to_owned(),
        // The regular weight is required.
        face_css(FAMILY, 700, &file_url(700)),
        face_css("Other", 400, &file_url(400)),
        face_css(FAMILY, 450, &file_url(450)),
        ok.replace("truetype", "woff2"),
        ok.replace("normal", "italic"),
        ok.replace("font-weight", "unicode-range: U+0-FF;\n font-weight"),
        ok.trim_end().trim_end_matches('}').to_owned(),
        format!("{ok}{ok}"),
        format!("{ok}@font-face"),
    ];
    for css in cases {
        assert_eq!(
            parse_css(css.as_bytes(), FAMILY),
            Err(FontError::InvalidCss),
            "{css}"
        );
    }
    assert_eq!(parse_css(&[0xFF, 0xFE], FAMILY), Err(FontError::InvalidCss));
}

#[test]
fn css_cannot_point_at_another_host() {
    let css = format!(
        "{}{}",
        face_css(FAMILY, 400, &file_url(400)),
        face_css(FAMILY, 700, "https://example.com/a.ttf")
    );
    assert_eq!(
        parse_css(css.as_bytes(), FAMILY),
        Err(FontError::BlockedUrl)
    );
}

#[test]
fn bundled_faces_pass_validation_for_their_own_weight_only() {
    for weight in WEIGHTS {
        let font = fixture(weight);
        assert_eq!(validate_font(&font, FAMILY, weight), Ok(()), "{weight}");
        assert_eq!(
            validate_font(&font, "Roboto", weight),
            Err(FontError::InvalidFont("unexpected family name"))
        );
    }
    assert_eq!(
        validate_font(&fixture(400), FAMILY, 700),
        Err(FontError::InvalidFont("unexpected weight"))
    );
}

#[test]
fn damaged_fonts_are_rejected() {
    let good = fixture(400);
    let edited = |edit: &dyn Fn(&mut Vec<u8>)| {
        let mut font = good.clone();
        edit(&mut font);
        validate_font(&font, FAMILY, 400)
    };
    let head = table_record(&good, *b"head");
    let glyf = table_record(&good, *b"glyf");

    assert!(validate_font(&[], FAMILY, 400).is_err());
    assert!(validate_font(b"<html></html>", FAMILY, 400).is_err());
    assert!(edited(&|font| font.truncate(11)).is_err());
    assert!(edited(&|font| font.truncate(40)).is_err());
    assert!(edited(&|font| font.truncate(font.len() / 2)).is_err());
    assert!(edited(&|font| font[..4].copy_from_slice(b"wOF2")).is_err());
    assert!(edited(&|font| font[4..6].copy_from_slice(&u16::MAX.to_be_bytes())).is_err());
    // Offset and length that overflow or leave the file.
    assert!(edited(&|font| font[head + 8..head + 16].fill(0xFF)).is_err());
    assert!(edited(&|font| font[head + 8..head + 12].fill(0)).is_err());
    // A second table laid over an existing one.
    assert!(
        edited(&|font| {
            let source = font[glyf + 4..glyf + 16].to_vec();
            font[head + 4..head + 16].copy_from_slice(&source);
        })
        .is_err()
    );
    // One flipped bit in the outlines.
    assert!(
        edited(&|font| {
            let start = u32::from_be_bytes(font[glyf + 8..glyf + 12].try_into().expect("offset"));
            font[start as usize + 100] ^= 1;
        })
        .is_err()
    );
}

#[test]
fn oversized_fonts_are_rejected() {
    let oversized = vec![0u8; MAX_FONT_BYTES + 1];
    assert_eq!(
        validate_font(&oversized, FAMILY, 400),
        Err(FontError::TooLarge)
    );
}

#[test]
fn installed_family_is_read_back_from_disk() {
    let root = TempDir::new("install");
    assert!(needs_download(&root.0, FAMILY));
    install_fixture(&root.0, &WEIGHTS).expect("install");

    assert!(!needs_download(&root.0, FAMILY));
    let stored = read_family(&root.0, FAMILY).expect("stored family");
    assert!(!stored.damaged);
    assert_eq!(stored.faces.len(), WEIGHTS.len());
    for face in &stored.faces {
        assert_eq!(face.bytes, fixture(face.weight));
        assert!(face.path.starts_with(&root.0));
    }
    // Only the final names remain: no temporary file is left behind.
    let mut names: Vec<String> = fs::read_dir(family_dir(&root.0, FAMILY))
        .expect("family folder")
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();
    assert_eq!(names, ["400.ttf", "500.ttf", "600.ttf", "700.ttf"]);
}

#[test]
fn families_without_every_weight_are_usable() {
    let root = TempDir::new("partial");
    install_fixture(&root.0, &[400, 700]).expect("install");
    assert_eq!(stored_weights(&root.0), [400, 700]);
    assert!(!needs_download(&root.0, FAMILY));
}

#[test]
fn unknown_families_are_never_requested() {
    let root = TempDir::new("unknown");
    for family in ["Not A Family", "../../escape", "C:\\escape", ""] {
        let result = install_family(&root.0, family, &|| false, &mut |_| {
            panic!("no request expected")
        });
        assert_eq!(result, Err(FontError::UnknownFamily));
    }
}

#[test]
fn folder_names_cannot_leave_the_store() {
    let root = Path::new("store");
    for family in [
        "../../escape",
        "..\\escape",
        "C:\\escape",
        "a/b",
        "\\\\host",
    ] {
        let folder = folder_name(family);
        assert!(!folder.contains(['/', '\\', ':', '.']), "{folder}");
        assert_eq!(family_dir(root, family).parent(), Some(root));
    }
}

#[test]
fn oversized_responses_are_rejected_before_storage() {
    let root = TempDir::new("oversized");
    let css = install(&root.0, FAMILY, &|| false, &mut |url| {
        Ok(vec![b' '; url.resource().max_bytes() + 1])
    });
    assert_eq!(css, Err(FontError::TooLarge));
    let file = install(&root.0, FAMILY, &|| false, &mut |url| {
        Ok(match url.resource() {
            Resource::Css => family_css(&[400]),
            Resource::File => vec![0; MAX_FONT_BYTES + 1],
        })
    });
    assert_eq!(file, Err(FontError::TooLarge));
    assert!(!family_dir(&root.0, FAMILY).exists());
}

#[test]
fn failed_download_keeps_the_stored_family() {
    let root = TempDir::new("failure");
    install_fixture(&root.0, &WEIGHTS).expect("install");
    let before = family_stamp(&root.0, FAMILY);

    // The last face fails after the others were already downloaded.
    let interrupted = install(&root.0, FAMILY, &|| false, &mut |url| {
        if url.path().ends_with("700.ttf") {
            Err(FontError::Network("timeout"))
        } else {
            Ok(serve(url, &WEIGHTS))
        }
    });
    assert_eq!(interrupted, Err(FontError::Network("timeout")));
    // A face that is not the promised font fails the whole family.
    let swapped = install(&root.0, FAMILY, &|| false, &mut |url| {
        Ok(match url.resource() {
            Resource::Css => family_css(&[400, 700]),
            Resource::File => fixture(400),
        })
    });
    assert_eq!(swapped, Err(FontError::InvalidFont("unexpected weight")));

    assert_eq!(family_stamp(&root.0, FAMILY), before);
    assert_eq!(stored_weights(&root.0), WEIGHTS);
}

#[test]
fn cancelled_download_stops_and_stores_nothing() {
    let root = TempDir::new("cancel");
    let cancelled = Cell::new(false);
    let requests = RefCell::new(Vec::new());
    let result = install(&root.0, FAMILY, &|| cancelled.get(), &mut |url| {
        requests.borrow_mut().push(url.resource());
        cancelled.set(url.resource() == Resource::File);
        Ok(serve(url, &WEIGHTS))
    });
    assert_eq!(result, Err(FontError::Cancelled));
    assert_eq!(*requests.borrow(), [Resource::Css, Resource::File]);
    assert!(!family_dir(&root.0, FAMILY).exists());
}

#[test]
fn damaged_files_are_detected_and_repaired() {
    let root = TempDir::new("repair");
    install_fixture(&root.0, &WEIGHTS).expect("install");
    let medium = face_path(&root.0, FAMILY, 500);
    fs::write(&medium, b"not a font").expect("damage");

    let stored = read_family(&root.0, FAMILY).expect("regular face still works");
    assert!(stored.damaged);
    assert_eq!(stored_weights(&root.0), [400, 600, 700]);
    assert!(needs_download(&root.0, FAMILY));

    let regular = face_path(&root.0, FAMILY, 400);
    let mut bytes = fixture(400);
    bytes.truncate(bytes.len() - 64);
    fs::write(&regular, bytes).expect("damage");
    assert!(read_family(&root.0, FAMILY).is_none());

    install_fixture(&root.0, &WEIGHTS).expect("repair");
    assert_eq!(stored_weights(&root.0), WEIGHTS);
    assert!(!needs_download(&root.0, FAMILY));
}

#[test]
fn damaged_weight_the_family_no_longer_offers_is_removed() {
    let root = TempDir::new("leftover");
    install_fixture(&root.0, &WEIGHTS).expect("install");
    fs::write(face_path(&root.0, FAMILY, 500), b"not a font").expect("damage");
    install_fixture(&root.0, &[400, 700]).expect("install");
    assert_eq!(stored_weights(&root.0), [400, 600, 700]);
    assert!(!needs_download(&root.0, FAMILY));
}

#[test]
fn atomic_write_replaces_the_file_and_leaves_no_temporary() {
    let root = TempDir::new("atomic");
    let target = root.0.join("400.ttf");
    write_atomically(&target, b"old").expect("first write");
    write_atomically(&target, b"new").expect("replacement");
    assert_eq!(fs::read(&target).expect("target"), b"new");
    assert_eq!(fs::read_dir(&root.0).expect("dir").count(), 1);

    // A target that cannot be replaced fails without leaving the new file.
    let blocked = root.0.join("500.ttf");
    fs::create_dir(&blocked).expect("directory in the way");
    assert!(write_atomically(&blocked, b"new").is_err());
    assert_eq!(fs::read_dir(&root.0).expect("dir").count(), 2);
}

#[test]
fn stamp_changes_with_the_stored_files() {
    let root = TempDir::new("stamp");
    assert_eq!(family_stamp(&root.0, FAMILY), []);
    install_fixture(&root.0, &[400]).expect("install");
    let first = family_stamp(&root.0, FAMILY);
    assert_eq!(first.len(), 1);
    // Installing identical files again must not touch them.
    install_fixture(&root.0, &[400]).expect("install");
    assert_eq!(family_stamp(&root.0, FAMILY), first);
    install_fixture(&root.0, &[400, 700]).expect("install");
    assert_ne!(family_stamp(&root.0, FAMILY), first);
}

#[test]
fn stored_families_lists_catalog_folders_only() {
    let root = TempDir::new("list");
    assert_eq!(stored_families(&root.0.join("missing")), [""; 0]);
    for folder in ["roboto", "unrelated"] {
        fs::create_dir_all(root.0.join(folder)).expect("folder");
        fs::write(root.0.join(folder).join("400.ttf"), b"x").expect("file");
    }
    fs::create_dir_all(root.0.join("open-sans")).expect("folder without a regular face");
    assert_eq!(stored_families(&root.0), ["Roboto"]);
}
