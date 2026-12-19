use super::super::{PinnedApp, pins_share_identity, spec_matches_pin};
use super::*;

const EDGE: &str = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe";

fn edge_pin(shortcut: &str, aumid: Option<&str>) -> PinnedApp {
    PinnedApp {
        name: shortcut.to_owned(),
        launch_path: format!(r"C:\Users\Test\{shortcut}.lnk"),
        target_exe: Some(EDGE.to_owned()),
        aumid: aumid.map(str::to_owned),
        icon_source: EDGE.to_owned(),
    }
}

#[test]
fn browser_profiles_sharing_an_executable_stay_separate_pins() {
    let browser = edge_pin("Edge", Some("MSEdge"));
    let first = edge_pin("Work", Some("MSEdge.UserData.Profile1"));
    let second = edge_pin("Home", Some("MSEdge.UserData.Profile2"));
    let web_app = edge_pin("App", Some("MSEdge._crx_abc"));
    assert!(!pins_share_identity(&first, &second));
    assert!(!pins_share_identity(&browser, &first));
    assert!(!pins_share_identity(&browser, &web_app));
    assert!(!spec_matches_pin(EDGE, &first));

    // The browser's own shortcut and a bare executable pin are still one app.
    assert!(pins_share_identity(&browser, &edge_pin("Copy", None)));
    assert!(spec_matches_pin(EDGE, &browser));
}

#[test]
fn profile_argument_resolves_to_the_window_identity() {
    let edge = |arguments| profile_aumid_from_arguments(EDGE, arguments);
    let expected = Some("MSEdge.UserData.Profile1".to_owned());
    assert_eq!(edge(r#"--profile-directory="Profile 1""#), expected);
    assert_eq!(edge(r#"--flag "--profile-directory=Profile 1""#), expected);
    assert_eq!(edge("--Profile-Directory=Profile1 --flag"), expected);

    assert_eq!(edge("--profile-directory=Default"), None);
    assert_eq!(edge("--profile-directory="), None);
    assert_eq!(edge("--flag"), None);
    assert_eq!(
        edge(r#"--profile-directory="Profile 1" --app-id=abc"#),
        None
    );
    assert_eq!(
        edge(r#"--user-data-dir=D:\x --profile-directory="Profile 1""#),
        None
    );
    assert_eq!(
        profile_aumid_from_arguments(r"C:\Tools\tool.exe", "--profile-directory=Work"),
        None
    );
}

#[test]
fn icon_resource_splits_only_a_numeric_index() {
    assert_eq!(split_icon_resource(r"C:\a\p.ico,0"), (r"C:\a\p.ico", 0));
    assert_eq!(
        split_icon_resource(r#""C:\a b\c.exe",-3"#),
        (r"C:\a b\c.exe", -3)
    );
    assert_eq!(split_icon_resource(r"C:\a,b\p.ico"), (r"C:\a,b\p.ico", 0));
}
