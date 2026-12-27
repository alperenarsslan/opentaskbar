use super::*;

const NEVER: &(dyn Fn() -> bool + Sync) = &|| false;

/// A folder of its own per test, removed when the test ends.
struct Tree(PathBuf);

impl Tree {
    fn new(test: &str, files: &[&str]) -> Self {
        let root = std::env::temp_dir().join(format!(
            "opentaskbar-file-index-{test}-{}",
            std::process::id()
        ));
        for file in files {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("create folder");
            std::fs::write(path, b"").expect("create file");
        }
        Self(root)
    }

    fn index(&self) -> FileIndex {
        let mut index = FileIndex::default();
        index.add_root(&self.0, SYSTEM_FOLDERS, NEVER);
        index
    }

    /// Matches as paths inside the tree, with `/` between the names.
    fn search(&self, query: &str) -> Vec<String> {
        self.index()
            .search(query, 20, NEVER)
            .expect("not cancelled")
            .into_iter()
            .map(|found| {
                let inside = found.path.strip_prefix(&self.0).expect("inside the tree");
                inside.to_string_lossy().replace('\\', "/")
            })
            .collect()
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn the_closest_name_comes_first_and_letters_are_folded() {
    let tree = Tree::new(
        "rank",
        &[
            "work/my report.docx",
            "work/oldreports.txt",
            "work/Report 2026.docx",
            "okul/Öğrenci Listesi.xlsx",
        ],
    );
    assert_eq!(
        tree.search("REPORT"),
        [
            "work/Report 2026.docx",
            "work/my report.docx",
            "work/oldreports.txt"
        ]
    );
    assert_eq!(tree.search("ogrenci lis"), ["okul/Öğrenci Listesi.xlsx"]);
    assert_eq!(tree.search("missing"), [""; 0]);
}

#[test]
fn other_words_may_name_a_folder_around_the_match() {
    let tree = Tree::new(
        "folders",
        &[
            "alpha/docs/readme.md",
            "beta/docs/readme.md",
            "beta/notes.md",
        ],
    );
    assert_eq!(tree.search("beta readme"), ["beta/docs/readme.md"]);
    assert_eq!(tree.search("readme alpha"), ["alpha/docs/readme.md"]);
    // The folder itself, not everything in it.
    assert_eq!(tree.search("beta"), ["beta"]);
}

#[test]
fn generated_and_system_folders_are_left_out() {
    let tree = Tree::new(
        "skipped",
        &[
            "Program Files/tool/match.txt",
            "app/node_modules/pkg/match.txt",
            "app/.git/match.txt",
            "app/target/CACHEDIR.TAG",
            "app/target/debug/match.txt",
            "app/Program Files/match.txt",
            "app/src/match.txt",
        ],
    );
    let mut found = tree.search("match");
    found.sort();
    assert_eq!(found, ["app/Program Files/match.txt", "app/src/match.txt"]);
}

#[test]
fn a_short_query_a_limit_and_a_cancelled_search_stay_bounded() {
    let tree = Tree::new("bounds", &["one/aa1.txt", "one/aa2.txt", "one/aa3.txt"]);
    assert_eq!(tree.search("a"), [""; 0]);
    assert_eq!(tree.search("\u{a8}\u{a8}"), [""; 0]);
    let index = tree.index();
    assert_eq!(index.search("aa", 2, NEVER).expect("result").len(), 2);
    assert_eq!(index.search("aa", 2, &|| true), None);
}
