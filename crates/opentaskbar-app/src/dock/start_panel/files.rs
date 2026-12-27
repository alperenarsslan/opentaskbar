//! File search of the Start menu: keeps the name index and answers queries off the UI thread.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use opentaskbar_core::log;
use opentaskbar_platform::file_index::{FileIndex, FoundFile};
use opentaskbar_platform::icon_cache;
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_PRIORITY_BELOW_NORMAL,
};

use super::flyout_icon;
use crate::ui::flyout::{FlyoutIcon, LiveUpdateHandle};

/// Opening the menu walks the drives again once the index is this old.
const REFRESH_AFTER: Duration = Duration::from_secs(120);
const MAX_RESULTS: usize = 20;

#[derive(Clone)]
pub(super) struct FileHit {
    pub(super) name: String,
    pub(super) folder: String,
    pub(super) path: String,
    pub(super) icon: Option<FlyoutIcon>,
}

#[derive(Default)]
pub(super) struct FileHits {
    /// The query these hits answer; typing on keeps them until the next answer.
    pub(super) query: String,
    pub(super) hits: Vec<FileHit>,
}

/// What the menu shows about files.
#[derive(Clone)]
pub(super) enum Files {
    Off,
    /// The first walk of the drives has not finished.
    Indexing,
    Ready(Arc<FileHits>),
}

#[derive(Default)]
struct Search {
    index: Option<Arc<FileIndex>>,
    indexed_at: Option<Instant>,
    indexing: bool,
    wanted: String,
    /// The last query answered from the current `index`.
    answered: Option<String>,
    searching: bool,
    hits: Arc<FileHits>,
    /// The open menu to repaint.
    update: Option<LiveUpdateHandle>,
}

/// `None` while the setting is off: neither the index nor a worker stays behind.
static SEARCH: Mutex<Option<Search>> = Mutex::new(None);

fn lock() -> MutexGuard<'static, Option<Search>> {
    SEARCH.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A menu opened: turns file search on or off as the setting says and refreshes an old index.
pub(super) fn open(enabled: bool, update: LiveUpdateHandle) {
    let mut state = lock();
    if !enabled {
        *state = None;
        return;
    }
    let search = state.get_or_insert_default();
    search.update = Some(update);
    let fresh = search
        .indexed_at
        .is_some_and(|at| at.elapsed() < REFRESH_AFTER);
    if fresh || std::mem::replace(&mut search.indexing, true) {
        return;
    }
    let first = search.index.is_none();
    drop(state);
    spawn(
        "opentaskbar-file-index",
        move || refresh_index(first),
        |search| {
            search.indexing = false;
        },
    );
}

/// The menu closed: its query needs no answer any more.
pub(super) fn close() {
    if let Some(search) = lock().as_mut() {
        search.wanted.clear();
        search.answered = None;
        search.hits = Arc::default();
        search.update = None;
    }
}

pub(super) fn current() -> Files {
    lock().as_ref().map_or(Files::Off, |search| {
        if search.index.is_some() {
            Files::Ready(search.hits.clone())
        } else {
            Files::Indexing
        }
    })
}

/// Asks for the files that match `query`; the menu gets a live update when they are found.
pub(super) fn request(query: &str) {
    if let Some(search) = lock().as_mut() {
        query.trim().clone_into(&mut search.wanted);
    }
    start_search();
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static, undo: impl FnOnce(&mut Search)) {
    if let Err(error) = std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(work)
    {
        log::error(format!("Could not start the {name} worker: {error}"));
        if let Some(search) = lock().as_mut() {
            undo(search);
        }
    }
}

fn refresh_index(first: bool) {
    // Someone waits for the first index. Later ones also yield the disk to other programs.
    let priority = if first {
        THREAD_PRIORITY_BELOW_NORMAL
    } else {
        THREAD_MODE_BACKGROUND_BEGIN
    };
    // SAFETY: changes only this worker's own priority; it ends with the thread.
    unsafe {
        SetThreadPriority(GetCurrentThread(), priority);
    }
    let started = Instant::now();
    let index = FileIndex::build(&|| lock().is_none());
    if let (Some(search), Some(index)) = (lock().as_mut(), index) {
        log::info(format!(
            "File search: indexed {} names in {} ms.",
            index.len(),
            started.elapsed().as_millis()
        ));
        search.indexing = false;
        search.index = Some(Arc::new(index));
        search.indexed_at = Some(Instant::now());
        search.answered = None;
        if let Some(update) = &search.update {
            update.notify();
        }
    }
    start_search();
}

/// Answers `wanted` on a worker unless one already runs; that one picks up the newest query.
fn start_search() {
    let needed = lock().as_mut().is_some_and(|search| {
        next_query(search).is_some() && !std::mem::replace(&mut search.searching, true)
    });
    if !needed {
        return;
    }
    spawn("opentaskbar-file-search", answer_queries, |search| {
        search.searching = false;
    });
}

fn next_query(search: &Search) -> Option<(String, Arc<FileIndex>)> {
    let index = search.index.clone()?;
    let unanswered = !search.wanted.is_empty() && search.answered.as_ref() != Some(&search.wanted);
    unanswered.then(|| (search.wanted.clone(), index))
}

fn answer_queries() {
    loop {
        let next = lock().as_mut().and_then(|search| {
            let next = next_query(search);
            search.searching = next.is_some();
            next
        });
        let Some((query, index)) = next else {
            return;
        };
        let outdated = || lock().as_ref().is_none_or(|search| search.wanted != query);
        let Some(found) = index.search(&query, MAX_RESULTS, &outdated) else {
            continue;
        };
        let hits = found.into_iter().map(FileHit::from).collect();
        if let Some(search) = lock().as_mut()
            && search.wanted == query
        {
            search.answered = Some(query.clone());
            search.hits = Arc::new(FileHits { query, hits });
            if let Some(update) = &search.update {
                update.notify();
            }
        }
    }
}

impl From<FoundFile> for FileHit {
    fn from(found: FoundFile) -> Self {
        let text = |path: &Path| path.to_string_lossy().into_owned();
        Self {
            name: found
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            folder: found.path.parent().map(text).unwrap_or_default(),
            path: text(&found.path),
            // By file type, without opening the file or fetching it from the cloud.
            icon: icon_cache::instant_generic_icon_for_path(&found.path, found.is_folder)
                .as_ref()
                .map(flyout_icon),
        }
    }
}
