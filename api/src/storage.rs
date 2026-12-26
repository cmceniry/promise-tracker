use anyhow::Result;
use promise_tracker::contract_path::{ContractPath, DirPath, NameMode};
use promise_tracker_store::{Asking, DirectoryEntry, Found, Refused, Store};
use std::collections::BTreeSet;
use std::path::Path;
use tracing::warn;

/// The contracts the server serves: the contract store, and over it the set
/// of contract paths known to be there.
///
/// The store reads and writes the disk, and follows no link
/// (`promise_tracker_store`). What is a contract path is the core's one rule
/// (`contract_path`): every call takes a path that has been through it.
///
/// The set is what the startup walk found, kept in step with the disk by the
/// watcher, by `GET` and by `PUT`. Each of them asks the store what is at a
/// path (`Store::get`, or an `Asking` for a run of questions) and puts the
/// answer here: nothing in this file asks the disk about one contract.
pub struct Storage {
    store: Store,
    contracts: BTreeSet<ContractPath>,
}

/// A refusal as an error, for the calls that give one.
fn error(refused: Refused) -> anyhow::Error {
    match refused {
        Refused::Disk(error) => error,
        refused => anyhow::anyhow!("{}", refused),
    }
}

impl Storage {
    /// Open the store on the given base directory, with names taken in
    /// `names`, and walk it for contracts. The mode is given, not found out
    /// here: the server's start settles it.
    ///
    /// Logs, once each, what the walk passed by: a link, a name the rule
    /// refuses, a directory nested too deep.
    pub fn new(base_dir: impl AsRef<Path>, names: NameMode) -> Result<Self> {
        let store = Store::open(base_dir, names)?;
        let walked = store.walk(&DirPath::root()).map_err(error)?;
        for passed in &walked.passed_by {
            warn!("Passing by '{}': {}", passed.path, passed.reason);
        }
        Ok(Storage {
            store,
            contracts: walked.contracts.into_iter().collect(),
        })
    }

    /// The store underneath.
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// The name mode every path given to this storage is parsed in.
    pub fn name_mode(&self) -> NameMode {
        self.store.name_mode()
    }

    /// List contents of a directory (non-recursive)
    /// Returns a list of directory entries with their types
    ///
    /// An entry that is a link, or whose name the rule refuses, is left out,
    /// and nothing is said of it: every listing would say it again.
    pub fn list_directory(&self, dir: &DirPath) -> Result<Vec<DirectoryEntry>> {
        match self.store.list(dir).map_err(error)? {
            Some(entries) => Ok(entries),
            None => anyhow::bail!("Path is not a directory: '{}'", dir),
        }
    }

    /// Get all contract paths, sorted - kept for backward compatibility
    pub fn list_contracts(&self) -> Vec<ContractPath> {
        self.contracts.iter().cloned().collect()
    }

    /// Load a contract by its path, when it is in the path map. It is one
    /// question of the run `asking`: reading many contracts of one directory
    /// through one of them reads the directory's listing once (the start
    /// reads every contract the walk found).
    pub fn load_contract(
        &self,
        asking: &mut Asking<'_>,
        contract: &ContractPath,
    ) -> Result<String> {
        if !self.contracts.contains(contract) {
            anyhow::bail!("Contract not found: {}", contract);
        }
        match asking.get(&contract.as_dir()).map_err(error)? {
            Found::Contract(text) => Ok(text),
            _ => anyhow::bail!("Contract not found: {}", contract),
        }
    }

    /// Save a contract to the file system
    /// Creates directories as needed, and never goes through a link
    pub fn save_contract(&mut self, contract: &ContractPath, content: &str) -> Result<(), Refused> {
        self.store.write(contract, content)?;
        self.contracts.insert(contract.clone());
        Ok(())
    }

    /// True when `contract` is in the path map.
    pub fn knows_contract(&self, contract: &ContractPath) -> bool {
        self.contracts.contains(contract)
    }

    /// Add `contract` to the path map. Returns false if already there.
    ///
    /// For a caller the store has just told that a file is reached at
    /// `contract`: every segment spelled as its directory lists it, and no
    /// link at it or on the way. The map only follows the disk while
    /// something watches the file's directory, so `GET` puts in a contract it
    /// found that was made at any other time.
    pub fn register_contract(&mut self, contract: &ContractPath) -> bool {
        self.contracts.insert(contract.clone())
    }

    /// Drop `contract` from the path map. Returns false if it was not there.
    pub fn forget_contract(&mut self, contract: &ContractPath) -> bool {
        self.contracts.remove(contract)
    }

    /// Drop every contract below directory `dir` (all of them for the base
    /// directory), returning their paths.
    pub fn forget_contracts_under(&mut self, dir: &DirPath) -> Vec<ContractPath> {
        self.forget_under(dir, |_| true)
    }

    /// Drop contracts below directory `dir` that are no longer on disk,
    /// returning their paths. One walk of `dir` says what is there: a
    /// contract it does not give is gone.
    pub fn forget_missing_under(&mut self, dir: &DirPath) -> Vec<ContractPath> {
        let Some(on_disk) = self.on_disk_under(dir) else {
            return Vec::new();
        };
        self.forget_under(dir, |contract| on_disk.binary_search(contract).is_err())
    }

    /// Drop the contracts below `dir` that `is_gone` holds for, returning
    /// their paths, sorted.
    fn forget_under(
        &mut self,
        dir: &DirPath,
        is_gone: impl Fn(&ContractPath) -> bool,
    ) -> Vec<ContractPath> {
        let gone: Vec<ContractPath> = self
            .contracts
            .iter()
            .filter(|contract| dir.is_above(contract) && is_gone(contract))
            .cloned()
            .collect();
        for contract in &gone {
            self.contracts.remove(contract);
        }
        gone
    }

    /// Walk directory `dir` the way startup does and add any contracts the
    /// path map does not have yet, returning their paths. What the walk
    /// passes by is not said here: this runs on every subscribe and for
    /// every directory the watcher sees change.
    ///
    /// A walk does not ask how `dir` itself is spelled: its caller has
    /// reached `dir` first, and so has `forget_missing_under`'s.
    pub fn scan_new_under(&mut self, dir: &DirPath) -> Vec<ContractPath> {
        let mut added = self.on_disk_under(dir).unwrap_or_default();
        added.retain(|contract| self.contracts.insert(contract.clone()));
        added
    }

    /// The contract paths one walk finds under `dir`, sorted: none of them
    /// when a link is on the way to `dir`, for nothing is there. `None`, with
    /// a warning, when the disk failed, so what is there is not known.
    fn on_disk_under(&self, dir: &DirPath) -> Option<Vec<ContractPath>> {
        match self.store.walk(dir) {
            Ok(walked) => Some(walked.contracts),
            Err(Refused::Disk(e)) => {
                warn!("Failed to scan '{}' for contracts: {}", dir, e);
                None
            }
            Err(_) => Some(Vec::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use promise_tracker::contract_path::NotAPath;
    use promise_tracker_store::{PassedBy, Reason, There};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// Scratch directory that removes itself when the test ends.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let unique = format!(
                "promise-tracker-storage-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::SeqCst)
            );
            let path = std::env::temp_dir().join(unique);
            std::fs::create_dir_all(&path).expect("create temp dir");
            TempDir(path)
        }

        fn write(&self, relative: &str, content: &str) {
            let target = self.0.join(relative);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).expect("create parent dir");
            }
            std::fs::write(target, content).expect("write file");
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn contract(path: &str) -> ContractPath {
        ContractPath::parse(path, NameMode::AsWritten).expect("a contract path")
    }

    fn directory(path: &str) -> DirPath {
        DirPath::parse(path, NameMode::AsWritten).expect("a directory path")
    }

    /// The path map's contracts, sorted.
    fn known(storage: &Storage) -> Vec<String> {
        let contracts = storage.list_contracts();
        contracts.iter().map(|path| path.to_string()).collect()
    }

    /// The names a listing of `dir` gives.
    fn listed(storage: &Storage, dir: &str) -> Vec<String> {
        let entries = storage.list_directory(&directory(dir)).expect("listing");
        entries.into_iter().map(|entry| entry.name).collect()
    }

    #[test]
    fn scan_skips_hidden_files_and_directories() {
        let dir = TempDir::new();
        dir.write("visible.yaml", "kind: Agent\n");
        dir.write("nested/also_visible.yaml", "kind: Agent\n");
        dir.write(".hidden.yaml", "kind: Agent\n");
        dir.write(".hiddendir/inside.yaml", "kind: Agent\n");
        dir.write("nested/.hidden_too.yaml", "kind: Agent\n");

        let storage = Storage::new(&dir.0, NameMode::AsWritten).expect("storage");

        assert_eq!(
            known(&storage),
            vec![
                "nested/also_visible.yaml".to_string(),
                "visible.yaml".to_string(),
            ]
        );
    }

    #[test]
    fn list_directory_omits_hidden_entries() {
        let dir = TempDir::new();
        dir.write("visible.yaml", "kind: Agent\n");
        dir.write(".hidden.yaml", "kind: Agent\n");
        dir.write("plain/keep.yaml", "kind: Agent\n");
        dir.write(".hiddendir/inside.yaml", "kind: Agent\n");

        let storage = Storage::new(&dir.0, NameMode::AsWritten).expect("storage");
        let names = listed(&storage, "");

        assert_eq!(names, vec!["plain".to_string(), "visible.yaml".to_string()]);

        // Only a directory is listed.
        assert!(storage.list_directory(&directory("visible.yaml")).is_err());
        assert!(storage.list_directory(&directory("nope")).is_err());
    }

    #[cfg(unix)]
    fn symlink(original: impl AsRef<Path>, link: impl AsRef<Path>) {
        std::os::unix::fs::symlink(original, link).expect("create symlink");
    }

    /// One contract loaded, as one question of its own.
    fn load(storage: &Storage, contract: &ContractPath) -> Result<String> {
        storage.load_contract(&mut storage.store().asking(), contract)
    }

    /// Whether the store reaches a file at `contract`: what `GET` and the
    /// watcher ask before the path map takes it.
    fn is_reached(storage: &Storage, contract: &ContractPath) -> bool {
        matches!(storage.store().reach(&contract.as_dir()), Ok(There::File))
    }

    #[test]
    fn a_contract_created_after_the_scan_is_loaded_once_it_is_in_the_map() {
        let dir = TempDir::new();
        dir.write("old.yaml", "kind: Agent\n");
        let mut storage = Storage::new(&dir.0, NameMode::AsWritten).expect("storage");

        // Created while nothing watched: listed, but not in the path map.
        dir.write("sub/new.yaml", "kind: Agent\nname: new\n");
        let new = contract("sub/new.yaml");
        assert!(load(&storage, &new).is_err());
        assert!(is_reached(&storage, &new));
        assert!(storage.register_contract(&new));
        assert!(!storage.register_contract(&new));
        assert_eq!(load(&storage, &new).unwrap(), "kind: Agent\nname: new\n");

        // What is not there is not reached. A name the scanner passes by is
        // not a contract path, so it cannot be asked for.
        assert!(!is_reached(&storage, &contract("missing.yaml")));
    }

    #[test]
    fn a_name_the_rule_refuses_is_not_scanned_or_listed_and_startup_is_told() {
        let dir = TempDir::new();
        dir.write("ok.yaml", "kind: Agent\n");
        dir.write("a b.yaml", "kind: Agent\n");
        dir.write("my docs/inside.yaml", "kind: Agent\n");
        dir.write("sub/ok.yml", "kind: Agent\n");
        dir.write("sub/c+d.yml", "kind: Agent\n");
        // Passed by without a word: hidden names, and files that are not
        // contracts whatever their names.
        dir.write(".hidden.yaml", "kind: Agent\n");
        dir.write(".hidden dir/inside.yaml", "kind: Agent\n");
        dir.write("notes.txt", "x");
        dir.write("my notes.txt", "x");
        // A link is passed by too, and said.
        #[cfg(unix)]
        symlink("ok.yaml", dir.0.join("sub/linked.yaml"));

        let mut storage = Storage::new(&dir.0, NameMode::AsWritten).expect("storage");
        assert_eq!(known(&storage), vec!["ok.yaml", "sub/ok.yml"]);
        assert_eq!(listed(&storage, ""), vec!["ok.yaml", "sub"]);
        assert_eq!(listed(&storage, "sub"), vec!["ok.yml"]);

        // The walk gives back what it passed by; `Storage::new` logs it.
        let passed_by = |path: &str, reason| PassedBy {
            path: path.to_string(),
            reason,
        };
        let character = |c| Reason::Name(NotAPath::Character(c, NameMode::AsWritten));
        let walked = storage.store().walk(&DirPath::root()).expect("walk");
        assert_eq!(
            walked.passed_by,
            vec![
                passed_by("a b.yaml", character(' ')),
                passed_by("my docs", character(' ')),
                passed_by("sub/c+d.yml", character('+')),
                #[cfg(unix)]
                passed_by("sub/linked.yaml", Reason::Link),
            ]
        );
        assert_eq!(walked.contracts, storage.list_contracts());

        // A later scan for the watcher takes no more than startup did.
        assert!(storage.scan_new_under(&DirPath::root()).is_empty());
        assert!(storage.scan_new_under(&directory("sub")).is_empty());
    }

    #[test]
    #[cfg(unix)]
    fn a_link_is_not_reached_or_scanned_of_any_kind() {
        let dir = TempDir::new();
        dir.write("base/sub/x.yaml", "kind: Agent\n");
        dir.write("outside/secret.yaml", "kind: Agent\n");
        let mut storage = Storage::new(dir.0.join("base"), NameMode::AsWritten).expect("storage");

        // To a file and to a directory inside the base directory, out of it,
        // one that loops and a broken one.
        symlink("sub/x.yaml", dir.0.join("base/inside.yaml"));
        symlink("sub", dir.0.join("base/linked"));
        symlink(dir.0.join("outside/secret.yaml"), dir.0.join("base/escape.yaml"));
        symlink(dir.0.join("outside"), dir.0.join("base/away"));
        symlink("..", dir.0.join("base/sub/loop"));
        symlink("nowhere.yaml", dir.0.join("base/broken.yaml"));
        dir.write("base/sub/y.yaml", "kind: Agent\n");

        for link in [
            "inside.yaml",
            "linked/x.yaml",
            "escape.yaml",
            "away/secret.yaml",
            "sub/loop/sub/y.yaml",
            "broken.yaml",
        ] {
            let link = contract(link);
            assert!(!is_reached(&storage, &link), "{}", link);
        }
        assert!(is_reached(&storage, &contract("sub/y.yaml")));

        // Nor does a later scan take one.
        assert_eq!(
            storage.scan_new_under(&DirPath::root()),
            vec![contract("sub/y.yaml")]
        );
        assert!(storage.scan_new_under(&directory("linked")).is_empty());
        assert_eq!(known(&storage), vec!["sub/x.yaml", "sub/y.yaml"]);
    }

    #[test]
    fn missing_contracts_are_forgotten_by_directory() {
        let dir = TempDir::new();
        dir.write("a.yaml", "kind: Agent\n");
        dir.write("sub/b.yaml", "kind: Agent\n");
        dir.write("sub/c.yaml", "kind: Agent\n");
        let mut storage = Storage::new(&dir.0, NameMode::AsWritten).expect("storage");

        std::fs::remove_file(dir.0.join("sub/b.yaml")).unwrap();
        std::fs::remove_file(dir.0.join("a.yaml")).unwrap();
        assert_eq!(
            storage.forget_missing_under(&directory("sub")),
            vec![contract("sub/b.yaml")]
        );
        assert_eq!(
            storage.forget_missing_under(&DirPath::root()),
            vec![contract("a.yaml")]
        );
        assert_eq!(known(&storage), vec!["sub/c.yaml".to_string()]);
        assert_eq!(
            storage.forget_contracts_under(&DirPath::root()),
            vec![contract("sub/c.yaml")]
        );
    }

    /// Whether the file system `dir` is on tells `probe` from `PROBE`: found
    /// out by making one and looking for the other, following nothing.
    fn tells_case_apart(dir: &Path) -> bool {
        std::fs::write(dir.join("probe"), "").expect("probe");
        let other = std::fs::symlink_metadata(dir.join("PROBE")).is_ok();
        std::fs::remove_file(dir.join("probe")).expect("remove probe");
        !other
    }

    /// The guard: a contract the disk finds under another spelling than its
    /// directory lists is not reached, so it never enters the path map.
    #[test]
    fn a_contract_is_not_reached_under_another_spelling() {
        let dir = TempDir::new();
        dir.write("sub/b.yaml", "kind: Agent\n");
        let mut storage = Storage::new(&dir.0, NameMode::AsWritten).expect("storage");
        dir.write("sub/late.yaml", "kind: Agent\n");
        if tells_case_apart(&dir.0) {
            println!("this file system tells case apart: the test does not apply");
            assert!(!is_reached(&storage, &contract("SUB/late.yaml")));
            return;
        }
        for other in [
            "SUB/late.yaml",
            "sub/Late.yaml",
            "Sub/LATE.yaml",
            "SUB/b.yaml",
        ] {
            let other = contract(other);
            // The disk answers to it, and it is not reached.
            assert!(std::fs::symlink_metadata(dir.0.join(other.as_str())).is_ok());
            assert!(!is_reached(&storage, &other), "{}", other);
            assert!(load(&storage, &other).is_err(), "{}", other);
        }
        // A scan takes it as its directory lists it.
        assert!(is_reached(&storage, &contract("sub/late.yaml")));
        assert_eq!(
            storage.scan_new_under(&DirPath::root()),
            vec![contract("sub/late.yaml")]
        );
        assert_eq!(known(&storage), vec!["sub/b.yaml", "sub/late.yaml"]);

        // The walk alone says what is gone.
        assert!(storage.forget_missing_under(&DirPath::root()).is_empty());
        std::fs::remove_file(dir.0.join("sub/b.yaml")).unwrap();
        assert_eq!(
            storage.forget_missing_under(&directory("sub")),
            vec![contract("sub/b.yaml")]
        );
    }

    /// In lowercase mode a file or a directory with a capital in its name is
    /// not scanned, listed or reached, and startup is told. On any file
    /// system: the mode is the one given.
    #[test]
    fn in_lowercase_mode_a_capital_on_disk_is_not_scanned_or_listed() {
        let dir = TempDir::new();
        dir.write("ok.yaml", "kind: Agent\n");
        dir.write("low/b.yaml", "kind: Agent\n");
        dir.write("Upper.yaml", "kind: Agent\n");
        dir.write("Caps/a.yaml", "kind: Agent\n");
        dir.write("low/Deep/c.yaml", "kind: Agent\n");
        // Passed by without a word: it is not meant as a contract.
        dir.write("Notes.txt", "x");

        let mut storage = Storage::new(&dir.0, NameMode::Lowercase).expect("storage");
        assert_eq!(storage.name_mode(), NameMode::Lowercase);
        assert_eq!(known(&storage), vec!["low/b.yaml", "ok.yaml"]);
        let lowercase = |path: &str| DirPath::parse(path, NameMode::Lowercase).unwrap();
        let names = |dir: &str| -> Vec<String> {
            let entries = storage.list_directory(&lowercase(dir)).expect("listing");
            entries.into_iter().map(|entry| entry.name).collect()
        };
        assert_eq!(names(""), vec!["low", "ok.yaml"]);
        assert_eq!(names("low"), vec!["b.yaml"]);

        let walked = storage.store().walk(&DirPath::root()).expect("walk");
        let said: Vec<String> = walked
            .passed_by
            .iter()
            .map(|passed| format!("{}: {}", passed.path, passed.reason))
            .collect();
        let capital = |path: &str| {
            format!(
                "{}: '{}' has a capital letter, and this server takes lowercase names",
                path, path
            )
        };
        assert_eq!(
            said,
            vec![capital("Caps"), capital("Upper.yaml"), capital("low/Deep")]
        );

        // The lowercase spelling of each is not reached: nothing answers to
        // it, or the guard refuses it.
        for other in ["upper.yaml", "caps/a.yaml", "low/deep/c.yaml"] {
            let other = lowercase(other).as_contract().unwrap();
            assert!(!is_reached(&storage, &other), "{}", other);
        }
        assert!(storage.scan_new_under(&DirPath::root()).is_empty());
        assert_eq!(known(&storage), vec!["low/b.yaml", "ok.yaml"]);
    }

    #[test]
    #[cfg(unix)]
    fn a_contract_or_a_directory_that_became_a_link_is_missing() {
        let dir = TempDir::new();
        dir.write("a.yaml", "kind: Agent\n");
        dir.write("b.yaml", "kind: Agent\n");
        dir.write("sub/c.yaml", "kind: Agent\n");
        dir.write("elsewhere/c.yaml", "kind: Agent\n");
        let mut storage = Storage::new(&dir.0, NameMode::AsWritten).expect("storage");

        std::fs::remove_file(dir.0.join("a.yaml")).unwrap();
        symlink("b.yaml", dir.0.join("a.yaml"));
        std::fs::remove_dir_all(dir.0.join("sub")).unwrap();
        symlink("elsewhere", dir.0.join("sub"));

        assert!(load(&storage, &contract("a.yaml")).is_err());
        assert!(load(&storage, &contract("sub/c.yaml")).is_err());
        assert_eq!(
            storage.forget_missing_under(&directory("sub")),
            vec![contract("sub/c.yaml")]
        );
        assert_eq!(
            storage.forget_missing_under(&DirPath::root()),
            vec![contract("a.yaml")]
        );
        assert_eq!(known(&storage), vec!["b.yaml", "elsewhere/c.yaml"]);
    }

    #[test]
    fn a_contract_that_is_not_text_is_there() {
        let dir = TempDir::new();
        dir.write("sub/ok.yaml", "kind: Agent\n");
        let mut storage = Storage::new(&dir.0, NameMode::AsWritten).expect("storage");
        std::fs::write(dir.0.join("sub/bad.yaml"), [0xff, 0xfe]).unwrap();

        let bad = contract("sub/bad.yaml");
        assert!(is_reached(&storage, &bad));
        assert!(storage.register_contract(&bad));
        // It is there, and it does not read.
        assert!(load(&storage, &bad).is_err());
        assert!(storage.forget_missing_under(&directory("sub")).is_empty());

        // A directory at a contract path, and a file on the way, are not.
        dir.write("sub/dir.yaml/in.yaml", "kind: Agent\n");
        assert!(!is_reached(&storage, &contract("sub/dir.yaml")));
        assert!(!is_reached(&storage, &contract("sub/ok.yaml/in.yaml")));
        assert!(!is_reached(&storage, &contract("sub/nope.yaml")));
    }

    /// A directory closed to whoever is not root, and opened again when this
    /// is dropped: an assertion that fails meanwhile leaves nothing behind
    /// that cannot be deleted.
    #[cfg(unix)]
    struct Closed(PathBuf);

    #[cfg(unix)]
    impl Closed {
        /// `None` for whoever may read it all the same (root): the test has
        /// nothing to show there.
        fn new(path: PathBuf) -> Option<Closed> {
            let closed = Closed(path);
            closed.set(0o000);
            std::fs::read_dir(&closed.0).is_err().then_some(closed)
        }

        fn set(&self, mode: u32) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(mode));
        }
    }

    #[cfg(unix)]
    impl Drop for Closed {
        fn drop(&mut self) {
            self.set(0o755);
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_rescan_that_cannot_read_a_directory_changes_nothing() {
        let dir = TempDir::new();
        dir.write("sub/a.yaml", "kind: Agent\n");
        dir.write("sub/closed/b.yaml", "kind: Agent\n");
        let mut storage = Storage::new(&dir.0, NameMode::AsWritten).expect("storage");

        dir.write("sub/new.yaml", "kind: Agent\n");
        std::fs::remove_file(dir.0.join("sub/a.yaml")).unwrap();
        let Some(closed) = Closed::new(dir.0.join("sub/closed")) else {
            return;
        };

        // The walk fails whole: what is there is not known, so nothing is
        // taken and nothing forgotten.
        for under in [directory("sub"), DirPath::root(), directory("sub/closed")] {
            assert!(storage.scan_new_under(&under).is_empty(), "{}", under);
            assert!(storage.forget_missing_under(&under).is_empty(), "{}", under);
        }
        assert_eq!(known(&storage), vec!["sub/a.yaml", "sub/closed/b.yaml"]);

        // Once it can be read, a rescan catches up.
        drop(closed);
        assert_eq!(
            storage.scan_new_under(&directory("sub")),
            vec![contract("sub/new.yaml")]
        );
        assert_eq!(
            storage.forget_missing_under(&directory("sub")),
            vec![contract("sub/a.yaml")]
        );
    }

    #[test]
    fn a_scan_adds_what_the_map_does_not_have() {
        let dir = TempDir::new();
        dir.write("a.yaml", "kind: Agent\n");
        dir.write("sub/b.yaml", "kind: Agent\n");
        let mut storage = Storage::new(&dir.0, NameMode::AsWritten).expect("storage");

        dir.write("sub/deep/d.yaml", "kind: Agent\n");
        dir.write("sub/c.yaml", "kind: Agent\n");
        dir.write("e.yaml", "kind: Agent\n");
        assert_eq!(
            storage.scan_new_under(&directory("sub")),
            vec![contract("sub/c.yaml"), contract("sub/deep/d.yaml")]
        );
        assert!(storage.scan_new_under(&directory("sub")).is_empty());
        assert!(storage.scan_new_under(&directory("nope")).is_empty());
        assert!(storage.scan_new_under(&directory("a.yaml")).is_empty());
        assert_eq!(
            storage.scan_new_under(&DirPath::root()),
            vec![contract("e.yaml")]
        );
    }
}
