//! Downloads one Google Fonts family into the app's local store.
//!
//! Requests carry a generic User-Agent and nothing about the user, the machine
//! or the app. Host and redirect policy, parsing and validation live in
//! [`opentaskbar_core::google_fonts`]; this module only moves bytes.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use opentaskbar_core::google_fonts::{self, AllowedUrl, FontError};

use crate::http::{self, HttpCfg};

/// Generic on purpose. The service answers it with complete TrueType files.
const USER_AGENT: &str = "Mozilla/5.0";
/// Resolve, connect, send and receive timeouts in milliseconds.
const TIMEOUTS: [u32; 4] = [5_000, 5_000, 10_000, 10_000];
/// Budget for the stylesheet and all faces together.
const TOTAL_BUDGET: Duration = Duration::from_secs(60);
const MAX_REDIRECTS: usize = 3;

struct Response {
    status: u32,
    location: Option<String>,
    body: Vec<u8>,
}

/// Downloads, validates and stores `family`. Blocks the calling thread, so it
/// must not run on a UI thread. Setting `cancelled` stops it at the next chunk.
pub fn download(family: &str, cancelled: &AtomicBool) -> Result<(), FontError> {
    let deadline = Instant::now() + TOTAL_BUDGET;
    let mut cfg = HttpCfg::new(USER_AGENT);
    cfg.timeouts = TIMEOUTS;
    cfg.follow_redirects = false;
    let is_cancelled = || cancelled.load(Ordering::Acquire);
    google_fonts::install_family(
        &google_fonts::store_dir(),
        family,
        &is_cancelled,
        &mut |url| {
            fetch(url, &mut |url| {
                request(&cfg, url, &mut || {
                    if is_cancelled() {
                        Err(FontError::Cancelled)
                    } else if Instant::now() >= deadline {
                        Err(FontError::Network("time limit reached"))
                    } else {
                        Ok(())
                    }
                })
            })
        },
    )
}

/// Follows a bounded number of redirects. Every hop has to stay on the host that
/// is allowed for the resource.
fn fetch(
    url: &AllowedUrl,
    send: &mut dyn FnMut(&AllowedUrl) -> Result<Response, FontError>,
) -> Result<Vec<u8>, FontError> {
    let mut current = url.clone();
    for _ in 0..=MAX_REDIRECTS {
        let response = send(&current)?;
        match response.status {
            200 => return Ok(response.body),
            301 | 302 | 303 | 307 | 308 => {
                current = response
                    .location
                    .and_then(|location| AllowedUrl::parse(&location, url.resource()))
                    .ok_or(FontError::BlockedUrl)?;
            }
            _ => return Err(FontError::Network("unexpected status")),
        }
    }
    Err(FontError::Network("too many redirects"))
}

/// One request. `check` runs before it and for every received chunk.
fn request(
    cfg: &HttpCfg,
    url: &AllowedUrl,
    check: &mut dyn FnMut() -> Result<(), FontError>,
) -> Result<Response, FontError> {
    check()?;
    let limit = url.resource().max_bytes();
    let mut body = Vec::new();
    let mut stopped = None;
    let result = http::request_with_location(cfg, url.host(), url.path(), |chunk| {
        stopped = append(&mut body, chunk, limit).and_then(|()| check()).err();
        stopped.is_none()
    });
    // A stopped read still reports its status, so the reason has to win.
    if let Some(error) = stopped {
        return Err(error);
    }
    let (status, location) = result.ok_or(FontError::Network("request failed"))?;
    Ok(Response {
        status,
        location,
        body,
    })
}

fn append(body: &mut Vec<u8>, chunk: &[u8], limit: usize) -> Result<(), FontError> {
    if chunk.len() > limit.saturating_sub(body.len()) || body.try_reserve(chunk.len()).is_err() {
        return Err(FontError::TooLarge);
    }
    body.extend_from_slice(chunk);
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/google_fonts_tests.rs"]
mod tests;
