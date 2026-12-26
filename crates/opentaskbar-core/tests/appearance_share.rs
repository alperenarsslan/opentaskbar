// Tests exercise failure paths by design.
#![allow(clippy::expect_used)]
use opentaskbar_core::settings::{
    AppearanceShareError, DockGlassMaterial, DockSettings, IconEffect, SharedAppearance,
    SurfaceBackground,
};
use serde_json::{Value, json};

fn styled() -> DockSettings {
    let mut settings = DockSettings {
        dock_background: SurfaceBackground::Solid,
        dock_glass_material: DockGlassMaterial::LensEdge,
        dock_opacity: 0.4,
        dock_border_color: Some("#80FF8800".to_owned()),
        dock_corner_radius: Some(20),
        smart_glass: true,
        micro_animations: true,
        ..DockSettings::default()
    };
    settings.icon_animations.launch.effect = IconEffect::Jelly;
    settings
}

fn file() -> Value {
    let text = SharedAppearance::capture(&styled())
        .encode()
        .expect("encode");
    serde_json::from_str(&text).expect("own output is JSON")
}

fn decode(value: &Value) -> Result<SharedAppearance, AppearanceShareError> {
    SharedAppearance::decode(value.to_string().as_bytes())
}

#[test]
fn a_look_survives_the_file_and_lands_in_other_settings() {
    let look = decode(&file()).expect("decode own file");
    assert_eq!(look, SharedAppearance::capture(&styled()));

    let mut target = DockSettings::default();
    look.apply_to(&mut target);
    assert_eq!(SharedAppearance::capture(&target), look);
    assert!(target.validate().is_empty(), "{:?}", target.validate());
}

#[test]
fn applying_and_undoing_touches_only_the_visual_preferences() {
    let mut settings = DockSettings {
        app_volume_control: true,
        genie_effect: true,
        animation_fps: Some(48),
        ..DockSettings::default()
    };
    let original = serde_json::to_value(&settings).expect("settings");
    let before = SharedAppearance::capture(&settings);

    SharedAppearance::capture(&styled()).apply_to(&mut settings);
    assert!(settings.app_volume_control);
    assert!(settings.genie_effect);
    assert_eq!(settings.animation_fps, Some(48));

    before.apply_to(&mut settings);
    assert_eq!(serde_json::to_value(&settings).expect("settings"), original);
}

#[test]
fn the_file_carries_no_personal_settings() {
    let mut settings = styled();
    settings.theme_pack = "private-pack".to_owned();
    settings
        .extra
        .insert("AccountToken".to_owned(), json!("private-token"));
    settings.dock_border_color = Some(r"C:\private\path".to_owned());
    let text = SharedAppearance::capture(&settings)
        .encode()
        .expect("encode");
    assert!(!text.contains("private"), "{text}");

    // Nothing that is left could spell a path, a command or an address.
    let body: Value = serde_json::from_str(&text).expect("JSON");
    for text in strings(&body) {
        assert!(!text.contains(['\\', '/', ':', '.']), "{text}");
    }
}

fn strings(value: &Value) -> Vec<&str> {
    match value {
        Value::String(text) => vec![text],
        Value::Object(fields) => fields.values().flat_map(strings).collect(),
        _ => Vec::new(),
    }
}

#[test]
fn foreign_damaged_and_oversized_files_are_refused() {
    let invalid = Err(AppearanceShareError::Invalid);
    assert_eq!(SharedAppearance::decode(b""), invalid);
    assert_eq!(SharedAppearance::decode(b"{}"), invalid);
    // A settings file must not be accepted as a look.
    let settings = serde_json::to_vec(&styled()).expect("settings");
    assert_eq!(SharedAppearance::decode(&settings), invalid);

    let mut padded = file().to_string().into_bytes();
    padded.resize(64 * 1024 + 1, b' ');
    assert_eq!(SharedAppearance::decode(&padded), invalid);
    padded.truncate(64 * 1024);
    assert!(SharedAppearance::decode(&padded).is_ok());

    for (name, value) in [("Format", json!("Other")), ("Version", json!(0))] {
        let mut changed = file();
        changed[name] = value;
        assert_eq!(decode(&changed), invalid, "{name}");
    }
}

#[test]
fn a_later_version_is_named_even_when_its_body_is_unreadable() {
    let mut later = file();
    later["Version"] = json!(2);
    later["Appearance"] = json!({ "SomethingNew": [1, 2, 3] });
    later["Extra"] = json!(true);
    assert_eq!(decode(&later), Err(AppearanceShareError::NewerVersion));
}

#[test]
fn unlisted_fields_and_unknown_choices_are_refused() {
    for (name, value) in [
        ("PinnedApps", json!([{ "LaunchPath": "tool.exe" }])),
        ("ThemePack", json!("pack")),
        ("DockBackground", json!("Hologram")),
        ("DockBorderColor", json!("https://example.invalid/a.png")),
        ("DynamicIslandBackgroundColor", json!("#80112233")),
        ("DockOpacity", json!("1.0")),
    ] {
        let mut changed = file();
        changed["Appearance"][name] = value;
        assert_eq!(
            decode(&changed),
            Err(AppearanceShareError::Invalid),
            "{name}"
        );
    }
    let mut changed = file();
    changed["Appearance"]["IconAnimations"]["Launch"]["Effect"] = json!("Explode");
    assert_eq!(decode(&changed), Err(AppearanceShareError::Invalid));

    let mut incomplete = file();
    incomplete["Appearance"]
        .as_object_mut()
        .expect("body")
        .remove("DockOpacity");
    assert_eq!(decode(&incomplete), Err(AppearanceShareError::Invalid));
}

#[test]
fn numbers_are_clamped_like_the_settings_file() {
    let mut extreme = file();
    let body = &mut extreme["Appearance"];
    body["DockOpacity"] = json!(9.0);
    body["DynamicIslandOpacity"] = json!(0.0);
    body["GlassBlurSigma"] = json!(1.0e9);
    body["DockCornerRadius"] = json!(-5);
    body["DockBorderThickness"] = json!(500.0);
    body["IconAnimations"]["Launch"]["DurationMs"] = json!(900_000);
    let look = decode(&extreme).expect("numbers never reject a file");
    assert_eq!(look.dock_opacity, 1.0);
    assert_eq!(look.dynamic_island_opacity, 0.1);
    assert_eq!(look.glass_blur_sigma, 36.0);
    assert_eq!(look.dock_corner_radius, Some(0));

    let mut settings = DockSettings::default();
    look.apply_to(&mut settings);
    assert!(settings.validate().is_empty(), "{:?}", settings.validate());
}

#[test]
fn a_missing_file_is_an_io_error() {
    let path = std::env::temp_dir().join("opentaskbar-no-such-look.otlook");
    assert_eq!(SharedAppearance::load(&path), Err(AppearanceShareError::Io));
}
