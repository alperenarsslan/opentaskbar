use super::*;
use opentaskbar_core::google_fonts::Resource;

const START: &str = "https://fonts.gstatic.com/s/a/400.ttf";

fn file_url(url: &str) -> AllowedUrl {
    AllowedUrl::parse(url, Resource::File).expect("allowed URL")
}

fn redirect(to: &str) -> Response {
    Response {
        status: 302,
        location: Some(to.to_owned()),
        body: Vec::new(),
    }
}

fn ok(body: &[u8]) -> Response {
    Response {
        status: 200,
        location: None,
        body: body.to_vec(),
    }
}

#[test]
fn redirects_on_the_same_host_are_followed() {
    let mut paths = Vec::new();
    let body = fetch(&file_url(START), &mut |url| {
        paths.push(url.path().to_owned());
        Ok(if paths.len() == 1 {
            redirect("https://fonts.gstatic.com/s/b/400.ttf")
        } else {
            ok(b"font")
        })
    });
    assert_eq!(body, Ok(b"font".to_vec()));
    assert_eq!(paths, ["/s/a/400.ttf", "/s/b/400.ttf"]);
}

#[test]
fn redirects_to_another_host_or_scheme_are_blocked() {
    for target in [
        "http://fonts.gstatic.com/s/b/400.ttf",
        "https://example.com/400.ttf",
        "https://fonts.gstatic.com.example.com/400.ttf",
        "https://fonts.googleapis.com/400.ttf",
        "/s/b/400.ttf",
    ] {
        let mut requests = 0;
        let result = fetch(&file_url(START), &mut |_| {
            requests += 1;
            Ok(redirect(target))
        });
        assert_eq!(result, Err(FontError::BlockedUrl), "{target}");
        assert_eq!(requests, 1, "{target}");
    }
    let missing = fetch(&file_url(START), &mut |_| {
        Ok(Response {
            status: 302,
            location: None,
            body: Vec::new(),
        })
    });
    assert_eq!(missing, Err(FontError::BlockedUrl));
}

#[test]
fn redirect_loops_end() {
    let mut requests = 0;
    let result = fetch(&file_url(START), &mut |_| {
        requests += 1;
        Ok(redirect(START))
    });
    assert_eq!(result, Err(FontError::Network("too many redirects")));
    assert_eq!(requests, MAX_REDIRECTS + 1);
}

#[test]
fn error_statuses_are_failures() {
    for status in [204, 304, 400, 404, 429, 500] {
        let result = fetch(&file_url(START), &mut |_| {
            Ok(Response {
                status,
                location: None,
                body: b"error page".to_vec(),
            })
        });
        assert_eq!(
            result,
            Err(FontError::Network("unexpected status")),
            "{status}"
        );
    }
}

#[test]
fn body_stops_growing_at_the_limit() {
    let mut body = Vec::new();
    assert_eq!(append(&mut body, &[1; 6], 10), Ok(()));
    assert_eq!(append(&mut body, &[2; 4], 10), Ok(()));
    assert_eq!(append(&mut body, &[3; 1], 10), Err(FontError::TooLarge));
    assert_eq!(body.len(), 10);
}

#[test]
fn a_cancelled_download_sends_nothing() {
    let cancelled = AtomicBool::new(true);
    assert_eq!(download("Roboto", &cancelled), Err(FontError::Cancelled));
}

#[test]
fn unknown_families_send_nothing() {
    let cancelled = AtomicBool::new(false);
    assert_eq!(
        download("Not A Family", &cancelled),
        Err(FontError::UnknownFamily)
    );
}
