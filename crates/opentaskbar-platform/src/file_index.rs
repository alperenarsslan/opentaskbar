//! Names of the files and folders on this PC, for the Start menu's file search.
//!
//! Reads names only, never file contents, and lives in memory: nothing is written to disk.

use std::collections::VecDeque;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use opentaskbar_core::text::fold_search_text;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, GetDriveTypeW, GetLogicalDrives,
};

use crate::win32_helpers::wide;

const NO_PARENT: u32 = u32::MAX;
/// Caps one top-level folder, so a huge toolchain cannot crowd out the user's own files.
const MAX_TREE_ENTRIES: usize = 100_000;
const MAX_ENTRIES: usize = 600_000;
/// One letter matches nearly every name.
const MIN_QUERY_CHARS: usize = 2;
/// One bit per word in a `u16`.
const MAX_QUERY_WORDS: usize = 15;
const CANCEL_CHECK_INTERVAL: usize = 8192;
const MAX_SEARCH_WORKERS: usize = 8;
/// `DRIVE_FIXED` in `winbase.h`.
const DRIVE_FIXED: u32 = 3;
/// Folders at the top of a drive that hold Windows and installed programs. `Users` is covered
/// by the profile folder.
const SYSTEM_FOLDERS: &[&str] = &[
    "Windows",
    "Windows.old",
    "Program Files",
    "Program Files (x86)",
    "ProgramData",
    "PerfLogs",
    "Users",
];
/// Downloaded or generated content nobody looks for by name.
const GENERATED_FOLDERS: &[&str] = &["node_modules", "__pycache__"];
/// Marks a folder as a cache (<https://bford.info/cachedir/>), such as Cargo's `target`.
const CACHE_MARKER: &str = "CACHEDIR.TAG";

/// A parent always comes before its children.
struct Entry {
    parent: u32,
    /// The name ends where the next entry's name starts.
    name_start: u32,
    is_folder: bool,
}

#[derive(Default)]
pub struct FileIndex {
    names: String,
    entries: Vec<Entry>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct FoundFile {
    pub path: PathBuf,
    pub is_folder: bool,
}

impl FileIndex {
    /// Walks the user's profile, then the fixed drives. Blocking, for a worker thread. `None`
    /// when `cancelled` ended it early.
    pub fn build(cancelled: &dyn Fn() -> bool) -> Option<Self> {
        let mut index = Self::default();
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            index.add_root(Path::new(&profile), &[], cancelled);
        }
        for drive in fixed_drives() {
            index.add_root(Path::new(&drive), SYSTEM_FOLDERS, cancelled);
        }
        index.names.shrink_to_fit();
        index.entries.shrink_to_fit();
        (!cancelled()).then_some(index)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn add_root(&mut self, root: &Path, skipped: &[&str], cancelled: &dyn Fn() -> bool) {
        let Some(name) = root.to_str() else {
            return;
        };
        let id = self.push(NO_PARENT, name, true);
        for (folder, path) in self.add_folder(id, root, skipped) {
            self.add_tree(folder, path, cancelled);
        }
    }

    /// Breadth first, so the cap drops the deepest entries.
    fn add_tree(&mut self, folder: u32, path: PathBuf, cancelled: &dyn Fn() -> bool) {
        let limit = (self.entries.len() + MAX_TREE_ENTRIES).min(MAX_ENTRIES);
        let mut pending = VecDeque::from([(folder, path)]);
        while let Some((folder, path)) = pending.pop_front() {
            if self.entries.len() >= limit || cancelled() {
                return;
            }
            pending.extend(self.add_folder(folder, &path, &[]));
        }
    }

    /// Adds what `path` holds and returns the folders to descend into. Folders that cannot be
    /// read stay without content.
    fn add_folder(&mut self, folder: u32, path: &Path, skipped: &[&str]) -> Vec<(u32, PathBuf)> {
        let Ok(listing) = std::fs::read_dir(path) else {
            return Vec::new();
        };
        let items: Vec<(String, bool)> = listing
            .flatten()
            .filter_map(|item| {
                // Both come with the listing; neither opens the file.
                let kind = item.file_type().ok()?;
                let attributes = item.metadata().ok()?.file_attributes();
                let shown = attributes & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) == 0;
                // Links lead to files that are listed where they really are.
                (shown && !kind.is_symlink())
                    .then(|| item.file_name().into_string().ok())
                    .flatten()
                    .map(|name| (name, kind.is_dir()))
            })
            .collect();
        if items.iter().any(|(name, _)| name == CACHE_MARKER) {
            return Vec::new();
        }
        let mut folders = Vec::new();
        for (name, is_folder) in items {
            let is_listed =
                |list: &[&str]| list.iter().any(|entry| name.eq_ignore_ascii_case(entry));
            if is_folder
                && (name.starts_with('.') || is_listed(skipped) || is_listed(GENERATED_FOLDERS))
            {
                continue;
            }
            let id = self.push(folder, &name, is_folder);
            if is_folder {
                folders.push((id, path.join(&name)));
            }
        }
        folders
    }

    fn push(&mut self, parent: u32, name: &str, is_folder: bool) -> u32 {
        // `MAX_ENTRIES` names of at most 255 UTF-16 units stay far below 4 GiB.
        let id = self.entries.len() as u32;
        self.entries.push(Entry {
            parent,
            name_start: self.names.len() as u32,
            is_folder,
        });
        self.names.push_str(name);
        id
    }

    fn name(&self, id: usize) -> &str {
        let start = self.entries[id].name_start as usize;
        let end = self
            .entries
            .get(id + 1)
            .map_or(self.names.len(), |next| next.name_start as usize);
        &self.names[start..end]
    }

    fn path(&self, id: usize) -> PathBuf {
        let mut names = vec![self.name(id)];
        let mut parent = self.entries[id].parent;
        while parent != NO_PARENT {
            names.push(self.name(parent as usize));
            parent = self.entries[parent as usize].parent;
        }
        names.iter().rev().collect()
    }

    /// The best `limit` matches, closest name first. A name must hold a word of `query`; the
    /// other words may also be in the names of the folders around it. `None` when `cancelled`
    /// ended the search early.
    pub fn search(
        &self,
        query: &str,
        limit: usize,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Option<Vec<FoundFile>> {
        let query = Query::new(query);
        if query.text.chars().count() < MIN_QUERY_CHARS {
            return Some(Vec::new());
        }
        // Words found in each entry's name or in a folder around it.
        let mut found_words: Vec<u16> = Vec::with_capacity(self.entries.len());
        let mut matches: Vec<(u8, usize, usize)> = Vec::new();
        for (id, (own, rank)) in self.compare_names(&query, cancelled)?.enumerate() {
            let parent = self.entries[id].parent;
            let around = found_words
                .get(parent as usize)
                .copied()
                .unwrap_or_default();
            found_words.push(own | around);
            if own != 0 && own | around == query.every_word && parent != NO_PARENT {
                matches.push((rank, self.name(id).len(), id));
            }
        }
        matches.sort_unstable();
        matches.truncate(limit);
        Some(
            matches
                .into_iter()
                .map(|(_, _, id)| FoundFile {
                    path: self.path(id),
                    is_folder: self.entries[id].is_folder,
                })
                .collect(),
        )
    }

    /// [`Query::compare`] for every name, in order. This is nearly all the work of a search, so
    /// the processor's cores share it.
    fn compare_names(
        &self,
        query: &Query,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Option<impl Iterator<Item = (u16, u8)>> {
        let count = self.entries.len();
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let share = count.div_ceil(cores.min(MAX_SEARCH_WORKERS)).max(1);
        let compare = |start: usize| {
            let mut folded = String::new();
            (start..count.min(start + share))
                .map(|id| {
                    let stop = id % CANCEL_CHECK_INTERVAL == 0 && cancelled();
                    (!stop).then(|| query.compare(self.name(id), &mut folded))
                })
                .collect::<Option<Vec<_>>>()
        };
        let compare = &compare;
        let shares = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..count)
                .step_by(share)
                .map(|start| {
                    let worker =
                        std::thread::Builder::new().spawn_scoped(scope, move || compare(start));
                    (start, worker)
                })
                .collect();
            workers
                .into_iter()
                .map(|(start, worker)| match worker {
                    Ok(worker) => worker
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                    // No thread to spare: this one does the share.
                    Err(_) => compare(start),
                })
                .collect::<Option<Vec<_>>>()
        })?;
        Some(shares.into_iter().flatten())
    }
}

struct Query {
    text: String,
    words: Vec<String>,
    /// One bit per word.
    every_word: u16,
}

impl Query {
    fn new(text: &str) -> Self {
        // Folding can leave spaces behind, so it comes before trimming.
        let text = fold_search_text(text).trim().to_owned();
        let words: Vec<String> = text
            .split_whitespace()
            .take(MAX_QUERY_WORDS)
            .map(str::to_owned)
            .collect();
        Self {
            text,
            every_word: (1 << words.len()) - 1,
            words,
        }
    }

    /// The bits of the words in `name`, and how close the name is: lower is closer.
    /// `folded` is a buffer to reuse.
    fn compare(&self, name: &str, folded: &mut String) -> (u16, u8) {
        folded.clear();
        if name.is_ascii() {
            folded.push_str(name);
            folded.make_ascii_lowercase();
        } else {
            folded.push_str(&fold_search_text(name));
        }
        let found = self
            .words
            .iter()
            .enumerate()
            .filter(|(_, word)| folded.contains(word.as_str()))
            .fold(0, |found, (bit, _)| found | (1 << bit));
        let rank = if found != self.every_word {
            3
        } else if folded.starts_with(&self.text) {
            0
        } else if starts_a_word(folded, &self.words[0]) {
            1
        } else {
            2
        };
        (found, rank)
    }
}

fn starts_a_word(name: &str, word: &str) -> bool {
    name.match_indices(word).any(|(at, _)| {
        !name[..at]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
    })
}

fn fixed_drives() -> Vec<String> {
    // SAFETY: takes no arguments; 0 (failure) yields no drives.
    let mask = unsafe { GetLogicalDrives() };
    ('A'..='Z')
        .enumerate()
        .filter(|(bit, _)| mask & (1 << bit) != 0)
        .map(|(_, letter)| format!("{letter}:\\"))
        // SAFETY: `root` is a NUL-terminated drive root that outlives the call.
        .filter(|root| unsafe { GetDriveTypeW(wide(root).as_ptr()) } == DRIVE_FIXED)
        .collect()
}

#[cfg(test)]
#[path = "../tests/unit/file_index_tests.rs"]
mod tests;
