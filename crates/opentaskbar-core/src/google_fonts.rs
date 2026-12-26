//! Google Fonts support that needs no network access: the bundled family
//! catalog, the request and URL policy, response parsing, font validation and
//! the on-disk store.
//!
//! Everything a server returns is untrusted. URLs are accepted only for the two
//! service hosts, fonts are checked structurally before they are written, and no
//! file name or path is ever derived from a response.

use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

mod catalog;
mod sfnt;

pub use catalog::CATALOG;
pub use sfnt::validate_font;

/// Service name shown next to families that still have to be downloaded. A
/// proper name, so it is not localized.
pub const SOURCE_NAME: &str = "Google Fonts";

/// Host that serves the stylesheet describing a family.
pub const CSS_HOST: &str = "fonts.googleapis.com";
/// Host that serves the font files.
pub const FILE_HOST: &str = "fonts.gstatic.com";

/// Weights the interface uses. A family may offer only some of them; the text
/// stack then picks the nearest one.
pub const WEIGHTS: [u16; 4] = [400, 500, 600, 700];
/// The weight a family cannot do without.
const REQUIRED_WEIGHT: u16 = 400;

pub const MAX_CSS_BYTES: usize = 16 * 1024;
pub const MAX_FONT_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_FAMILY_BYTES: usize = 8 * 1024 * 1024;
const MAX_URL_BYTES: usize = 2048;
const ABANDONED_FILE_AGE: Duration = Duration::from_hours(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontError {
    /// The family is not part of the bundled catalog.
    UnknownFamily,
    /// A newer selection replaced this one.
    Cancelled,
    /// The request failed, timed out or returned an unexpected status.
    Network(&'static str),
    /// A URL or redirect pointed outside the allowed hosts.
    BlockedUrl,
    /// A response exceeded its size limit.
    TooLarge,
    /// The stylesheet did not describe the requested family.
    InvalidCss,
    /// A downloaded or stored file is not the expected font.
    InvalidFont(&'static str),
    /// The validated files could not be written.
    Storage(String),
}

impl fmt::Display for FontError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownFamily => f.write_str("family is not in the catalog"),
            Self::Cancelled => f.write_str("cancelled"),
            Self::Network(reason) => write!(f, "network: {reason}"),
            Self::BlockedUrl => f.write_str("URL outside the allowed hosts"),
            Self::TooLarge => f.write_str("response exceeded the size limit"),
            Self::InvalidCss => f.write_str("unexpected stylesheet"),
            Self::InvalidFont(reason) => write!(f, "invalid font: {reason}"),
            Self::Storage(reason) => write!(f, "storage: {reason}"),
        }
    }
}

impl std::error::Error for FontError {}

/// Canonical catalog name for `family`, compared case-insensitively.
pub fn catalog_family(family: &str) -> Option<&'static str> {
    let family = family.trim();
    CATALOG
        .iter()
        .copied()
        .find(|name| name.eq_ignore_ascii_case(family))
}

/// Which kind of resource a URL is requested for. Each kind has one host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resource {
    Css,
    File,
}

impl Resource {
    const fn host(self) -> &'static str {
        match self {
            Self::Css => CSS_HOST,
            Self::File => FILE_HOST,
        }
    }

    pub const fn max_bytes(self) -> usize {
        match self {
            Self::Css => MAX_CSS_BYTES,
            Self::File => MAX_FONT_BYTES,
        }
    }
}

/// An HTTPS location on the host allowed for its [`Resource`]. The host is a
/// constant, so a response can only influence the path sent to that host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllowedUrl {
    resource: Resource,
    path: String,
}

impl AllowedUrl {
    /// Stylesheet request for a catalog family.
    fn css(family: &str) -> Self {
        Self {
            resource: Resource::Css,
            path: format!(
                "/css2?family={}:wght@400;500;600;700",
                family.replace(' ', "+")
            ),
        }
    }

    /// Accepts `url` only when it is plain HTTPS on the host for `resource`: no
    /// other scheme, port, credentials or host, and a printable ASCII path. The
    /// same check applies to redirect targets.
    pub fn parse(url: &str, resource: Resource) -> Option<Self> {
        if url.len() > MAX_URL_BYTES {
            return None;
        }
        let rest = url.strip_prefix("https://")?;
        let path = rest.strip_prefix(resource.host())?;
        let printable = path.bytes().all(|byte| {
            byte.is_ascii_graphic() && !matches!(byte, b'\\' | b'#' | b'"' | b'<' | b'>')
        });
        (path.starts_with('/') && printable && !path.contains("..")).then(|| Self {
            resource,
            path: path.to_owned(),
        })
    }

    pub const fn resource(&self) -> Resource {
        self.resource
    }

    pub const fn host(&self) -> &'static str {
        self.resource.host()
    }

    pub fn path(&self) -> &str {
        &self.path
    }
}

/// One downloadable face named by a stylesheet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CssFace {
    pub weight: u16,
    pub url: AllowedUrl,
}

/// Extracts the TrueType faces of `family` from a stylesheet.
///
/// Every block has to be well formed and point at the font file host; one
/// unexpected block rejects the whole response.
pub fn parse_css(css: &[u8], family: &str) -> Result<Vec<CssFace>, FontError> {
    let css = std::str::from_utf8(css).map_err(|_| FontError::InvalidCss)?;
    let mut faces: Vec<CssFace> = Vec::new();
    let mut rest = css;
    while let Some(start) = rest.find("@font-face") {
        let after = rest[start + "@font-face".len()..].trim_start();
        let body = after.strip_prefix('{').ok_or(FontError::InvalidCss)?;
        let end = body.find('}').ok_or(FontError::InvalidCss)?;
        let face = parse_face(&body[..end], family)?;
        if faces.iter().any(|known| known.weight == face.weight) {
            return Err(FontError::InvalidCss);
        }
        faces.push(face);
        rest = &body[end + 1..];
    }
    if faces.iter().any(|face| face.weight == REQUIRED_WEIGHT) {
        faces.sort_by_key(|face| face.weight);
        Ok(faces)
    } else {
        Err(FontError::InvalidCss)
    }
}

fn parse_face(block: &str, family: &str) -> Result<CssFace, FontError> {
    let mut named = false;
    let mut upright = false;
    let mut weight = None;
    let mut url = None;
    for declaration in block.split(';') {
        let Some((property, value)) = declaration.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match property.trim() {
            "font-family" => named = unquote(value) == family,
            "font-style" => upright = value == "normal",
            "font-weight" => {
                weight = value
                    .parse::<u16>()
                    .ok()
                    .filter(|weight| WEIGHTS.contains(weight));
            }
            "src" => url = Some(parse_src(value)?),
            // A subset would silently drop characters the interface needs.
            "unicode-range" => return Err(FontError::InvalidCss),
            _ => {}
        }
    }
    match (named && upright, weight, url) {
        (true, Some(weight), Some(url)) => Ok(CssFace { weight, url }),
        _ => Err(FontError::InvalidCss),
    }
}

fn parse_src(value: &str) -> Result<AllowedUrl, FontError> {
    let rest = value.strip_prefix("url(").ok_or(FontError::InvalidCss)?;
    let (url, format) = rest.split_once(')').ok_or(FontError::InvalidCss)?;
    if !matches!(
        format.trim(),
        "format('truetype')" | "format(\"truetype\")" | "format('opentype')"
    ) {
        return Err(FontError::InvalidCss);
    }
    AllowedUrl::parse(unquote(url.trim()), Resource::File).ok_or(FontError::BlockedUrl)
}

fn unquote(value: &str) -> &str {
    ['\'', '"']
        .into_iter()
        .find_map(|quote| value.strip_prefix(quote)?.strip_suffix(quote))
        .unwrap_or(value)
}

/// Folder that holds every downloaded family, inside the app's own local data.
pub fn store_dir() -> PathBuf {
    crate::paths::shared_app_data_dir().join("google-fonts")
}

/// Folder name for a family. Built from the catalog name with everything except
/// ASCII letters and digits replaced, so it cannot contain a path component.
fn folder_name(family: &str) -> String {
    family
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

fn family_dir(root: &Path, family: &str) -> PathBuf {
    root.join(folder_name(family))
}

fn face_path(root: &Path, family: &str, weight: u16) -> PathBuf {
    family_dir(root, family).join(format!("{weight}.ttf"))
}

/// A validated face read from the store.
#[derive(Clone, Debug)]
pub struct StoredFace {
    pub weight: u16,
    pub path: PathBuf,
    pub bytes: Vec<u8>,
}

/// The usable faces of a stored family.
#[derive(Clone, Debug)]
pub struct StoredFamily {
    pub faces: Vec<StoredFace>,
    /// A face is present but unusable, so the family should be downloaded again.
    pub damaged: bool,
}

/// Size and modification time of each stored file. Lets callers skip reading and
/// validating files that did not change.
pub type FamilyStamp = Vec<(u16, u64, Option<SystemTime>)>;

pub fn family_stamp(root: &Path, family: &str) -> FamilyStamp {
    WEIGHTS
        .into_iter()
        .filter_map(|weight| {
            let metadata = fs::metadata(face_path(root, family, weight)).ok()?;
            metadata
                .is_file()
                .then(|| (weight, metadata.len(), metadata.modified().ok()))
        })
        .collect()
}

/// Reads and validates a stored family. `None` when its regular face is missing
/// or damaged; other damaged faces are left out.
pub fn read_family(root: &Path, family: &str) -> Option<StoredFamily> {
    let mut faces = Vec::new();
    let mut damaged = false;
    for weight in WEIGHTS {
        let path = face_path(root, family, weight);
        match read_face(&path, family, weight) {
            Ok(bytes) => faces.push(StoredFace {
                weight,
                path,
                bytes,
            }),
            Err(StoredFaceError::Missing) => {}
            Err(StoredFaceError::Damaged) => damaged = true,
        }
    }
    faces
        .iter()
        .any(|face| face.weight == REQUIRED_WEIGHT)
        .then_some(StoredFamily { faces, damaged })
}

enum StoredFaceError {
    Missing,
    Damaged,
}

fn read_face(path: &Path, family: &str, weight: u16) -> Result<Vec<u8>, StoredFaceError> {
    let file = fs::File::open(path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            StoredFaceError::Missing
        } else {
            StoredFaceError::Damaged
        }
    })?;
    let mut bytes = Vec::new();
    // One byte past the limit is enough to recognize an oversized file.
    file.take(MAX_FONT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| StoredFaceError::Damaged)?;
    validate_font(&bytes, family, weight).map_err(|_| StoredFaceError::Damaged)?;
    Ok(bytes)
}

/// `true` when a family has to be downloaded: nothing usable is stored, or a
/// stored face is damaged.
pub fn needs_download(root: &Path, family: &str) -> bool {
    read_family(root, family).is_none_or(|stored| stored.damaged)
}

/// Catalog families whose regular face is on disk. Only looks at the directory;
/// the files are validated when a family is used.
pub fn stored_families(root: &Path) -> Vec<&'static str> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let folders: std::collections::HashSet<String> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    CATALOG
        .iter()
        .copied()
        .filter(|family| {
            folders.contains(&folder_name(family))
                && face_path(root, family, REQUIRED_WEIGHT).is_file()
        })
        .collect()
}

/// Downloads a catalog family through `fetch` and stores it.
///
/// Every face is downloaded and validated before the first one is written, so a
/// failure leaves whatever was stored before untouched. The regular face is
/// written last: without it a family does not count as stored, which makes an
/// interrupted write harmless.
pub fn install_family(
    root: &Path,
    family: &str,
    cancelled: &dyn Fn() -> bool,
    fetch: &mut dyn FnMut(&AllowedUrl) -> Result<Vec<u8>, FontError>,
) -> Result<(), FontError> {
    let family = catalog_family(family).ok_or(FontError::UnknownFamily)?;
    install(root, family, cancelled, fetch)
}

fn install(
    root: &Path,
    family: &str,
    cancelled: &dyn Fn() -> bool,
    fetch: &mut dyn FnMut(&AllowedUrl) -> Result<Vec<u8>, FontError>,
) -> Result<(), FontError> {
    let mut get = |url: &AllowedUrl| {
        if cancelled() {
            return Err(FontError::Cancelled);
        }
        let body = fetch(url)?;
        if body.len() > url.resource().max_bytes() {
            return Err(FontError::TooLarge);
        }
        Ok(body)
    };
    let css = get(&AllowedUrl::css(family))?;
    let mut faces = Vec::new();
    let mut total = 0usize;
    for face in parse_css(&css, family)? {
        let bytes = get(&face.url)?;
        total += bytes.len();
        if total > MAX_FAMILY_BYTES {
            return Err(FontError::TooLarge);
        }
        validate_font(&bytes, family, face.weight)?;
        faces.push((face.weight, bytes));
    }
    if cancelled() {
        return Err(FontError::Cancelled);
    }
    store(root, family, &faces).map_err(|error| FontError::Storage(error.to_string()))
}

fn store(root: &Path, family: &str, faces: &[(u16, Vec<u8>)]) -> io::Result<()> {
    let folder = family_dir(root, family);
    fs::create_dir_all(&folder)?;
    remove_abandoned_files(&folder);
    // Drop damaged leftovers of weights the family does not offer. A healthy
    // file is kept: another process may be drawing with it.
    for weight in WEIGHTS {
        let path = face_path(root, family, weight);
        if !faces.iter().any(|(known, _)| *known == weight)
            && matches!(
                read_face(&path, family, weight),
                Err(StoredFaceError::Damaged)
            )
        {
            fs::remove_file(&path)?;
        }
    }
    let regular_last = faces
        .iter()
        .filter(|(weight, _)| *weight != REQUIRED_WEIGHT)
        .chain(
            faces
                .iter()
                .filter(|(weight, _)| *weight == REQUIRED_WEIGHT),
        );
    for (weight, bytes) in regular_last {
        let path = face_path(root, family, *weight);
        // Identical files stay in place, since a mapped file cannot be replaced.
        if read_face(&path, family, *weight).is_ok_and(|stored| stored == *bytes) {
            continue;
        }
        write_atomically(&path, bytes)?;
    }
    Ok(())
}

/// Removes temporary files an interrupted write left behind long ago.
fn remove_abandoned_files(folder: &Path) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let abandoned = path.extension().is_some_and(|extension| extension == "tmp")
            && entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .is_ok_and(|modified| modified.elapsed().is_ok_and(|age| age > ABANDONED_FILE_AGE));
        if abandoned {
            drop(fs::remove_file(path));
        }
    }
}

/// Writes next to `target` under a unique name and moves the finished file over
/// it, so readers see either the old file or the complete new one.
fn write_atomically(target: &Path, bytes: &[u8]) -> io::Result<()> {
    static SEQUENCE: AtomicU32 = AtomicU32::new(0);
    let temporary = target.with_extension(format!(
        "{}-{}.tmp",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        });
    let moved = written.and_then(|()| crate::settings::replace_file_with_retry(&temporary, target));
    if moved.is_err() {
        drop(fs::remove_file(&temporary));
    }
    moved
}

#[cfg(test)]
#[path = "../tests/unit/google_fonts_tests.rs"]
mod tests;
