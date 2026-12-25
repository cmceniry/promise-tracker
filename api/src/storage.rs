use anyhow::{Context, Result};
use promise_tracker::contract_path::{ContractPath, DirPath, NameMode, NotAPath};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use tracing::warn;

/// Type of directory entry
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryType {
    Directory,
    Contract,
}

/// A directory entry (contract or subdirectory)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectoryEntry {
    pub name: String,
    #[serde(rename = "type")]
    pub entry_type: EntryType,
}

/// Storage manager for contracts stored in the file system
///
/// What is a contract path is the core's one rule (`contract_path`): every
/// call takes a path that has been through it, and every name on disk is
/// asked it before it is scanned or listed.
pub struct Storage {
    base_dir: PathBuf,
    /// The name mode, fixed when the storage is made.
    names: NameMode,
    contracts: HashMap<ContractPath, PathBuf>, // relative_path -> absolute_path
}

/// Write `content` to `path`, making the file if there is none. On Unix this
/// fails when `path` is a link, so one put there after it was looked at is not
/// written through.
fn write_no_follow(path: &Path, content: &str) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
    options.open(path)?.write_all(content.as_bytes())
}

/// Why a request was refused. Its `Display` is the reason alone; a handler
/// gives it a status and puts its own words before it.
#[derive(Debug)]
pub enum Refused {
    /// The name is not a contract path, or not a directory path.
    NotAPath(NotAPath),
    /// The path named is a link. Nothing was made or written.
    Link(String),
    /// The path named is on the way to the contract and is not a directory.
    /// Nothing was made or written.
    NotADirectory(String),
    /// The disk failed.
    Disk(anyhow::Error),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Refused::NotAPath(reason) => write!(f, "{}", reason),
            Refused::Link(path) => write!(f, "'{}' is a link", path),
            Refused::NotADirectory(path) => write!(f, "'{}' is not a directory", path),
            Refused::Disk(error) => write!(f, "{}", error),
        }
    }
}

impl From<anyhow::Error> for Refused {
    fn from(error: anyhow::Error) -> Self {
        Refused::Disk(error)
    }
}

/// Something on disk a scan did not take, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassedBy {
    /// Where it is, from the base directory, as the disk spells it.
    pub path: String,
    pub reason: NotAPath,
}

/// Whether passing by `name`, at `path` on disk, for `reason` is said. The
/// rule answers for a directory and for a file (`NotAPath::is_said_of`);
/// nothing is said of what is neither, or is not there.
pub(crate) fn is_said(reason: &NotAPath, name: &str, path: &Path) -> bool {
    // Asked first as of a directory, the most that is ever said, so that a
    // hidden name costs no look at the disk.
    if !reason.is_said_of(name, true) {
        return false;
    }
    let is_directory = path.is_dir();
    (is_directory || path.is_file()) && reason.is_said_of(name, is_directory)
}

/// Where `path` (relative) is on disk.
fn on_disk(base_dir: &Path, path: &str) -> PathBuf {
    if path.is_empty() {
        base_dir.to_path_buf()
    } else {
        base_dir.join(path)
    }
}

/// Where `path` really lives, or `None` when it does not resolve (a broken
/// symlink) or resolves outside the base directory.
///
/// `base_dir` must already be canonical, which `Storage::new` guarantees.
pub(crate) fn resolve_within(path: &Path, base_dir: &Path) -> Option<PathBuf> {
    let canonical = path.canonicalize().ok()?;
    canonical.starts_with(base_dir).then_some(canonical)
}

/// Canonical path of every directory passed through on the way to `relative`,
/// starting at the base directory and ending at `relative` itself.
///
/// Symlinks make a directory reachable in more than one shape - `sub/loop -> ..`,
/// or a pair of sibling directories linking to each other - so a loop is a path
/// whose target already appears earlier in this chain.
fn canonical_chain(base_dir: &Path, relative: &DirPath) -> Vec<PathBuf> {
    let mut chain = vec![base_dir.to_path_buf()];

    let mut current = base_dir.to_path_buf();
    for segment in relative.as_str().split('/').filter(|segment| !segment.is_empty()) {
        current.push(segment);
        match current.canonicalize() {
            Ok(canonical) => {
                chain.push(canonical.clone());
                current = canonical;
            }
            Err(_) => break,
        }
    }

    chain
}

/// One scan of a directory and everything below it.
struct Scan<'a> {
    base_dir: &'a Path,
    names: NameMode,
    /// The canonical path of every directory on the way down to the one
    /// being scanned. A symlink resolving to one of those closes a loop and
    /// is skipped; a symlink to a directory elsewhere in the tree is not a
    /// loop and is scanned under its own name, so listings and loads agree
    /// on it.
    visiting: HashSet<PathBuf>,
    found: HashMap<ContractPath, PathBuf>,
    passed_by: Vec<PassedBy>,
}

impl Scan<'_> {
    /// Recursively scan `dir` for contracts. Every name is asked the rule: one
    /// it refuses is neither taken nor gone into.
    fn directory(&mut self, dir: &DirPath) -> Result<()> {
        // Backstop for a chain of symlinked diamonds, which multiplies paths
        // without ever repeating one on the way down.
        const MAX_DEPTH: usize = 64;
        let current_dir = on_disk(self.base_dir, dir.as_str());
        if self.visiting.len() > MAX_DEPTH {
            warn!("Skipping directory nested deeper than {}: {:?}", MAX_DEPTH, current_dir);
            return Ok(());
        }

        let entries = std::fs::read_dir(&current_dir)
            .with_context(|| format!("Failed to read directory: {:?}", current_dir))?;

        for entry in entries {
            let entry = entry.context("Failed to read directory entry")?;
            let path = entry.path();

            // A name that is not text reads with a character the rule refuses.
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let child = match dir.child(&name, self.names) {
                Ok(child) => child,
                Err(reason) => {
                    if is_said(&reason, &name, &path) {
                        let path = if dir.is_root() {
                            name.to_string()
                        } else {
                            format!("{}/{}", dir, name)
                        };
                        self.passed_by.push(PassedBy { path, reason });
                    }
                    continue;
                }
            };

            let Some(canonical) = resolve_within(&path, self.base_dir) else {
                // Only symlinks can fail to resolve or land outside the base
                // directory, and either case is worth saying out loud once.
                if entry.file_type().is_ok_and(|kind| kind.is_symlink()) {
                    warn!(
                        "Skipping symlink that is broken or points outside the base directory: {:?}",
                        path
                    );
                }
                continue;
            };

            if path.is_dir() {
                if !self.visiting.insert(canonical.clone()) {
                    warn!("Skipping symlink that loops back on itself: {:?}", path);
                    continue;
                }
                self.directory(&child)?;
                self.visiting.remove(&canonical);
            } else if path.is_file() {
                if let Ok(contract) = child.as_contract() {
                    self.found.insert(contract, path);
                }
            }
        }

        Ok(())
    }
}

impl Storage {
    /// Create a new Storage instance with the given base directory
    ///
    /// Logs, once each, what the scan passed by for its name.
    pub fn new(base_dir: impl AsRef<Path>) -> Result<Self> {
        let base_dir = base_dir
            .as_ref()
            .canonicalize()
            .context("Failed to canonicalize base directory")?;

        if !base_dir.is_dir() {
            anyhow::bail!("Base directory is not a directory: {:?}", base_dir);
        }

        let mut storage = Storage {
            base_dir: base_dir.clone(),
            names: NameMode::AsWritten,
            contracts: HashMap::new(),
        };

        for passed in storage.scan_directory()? {
            warn!("Passing by '{}': {}", passed.path, passed.reason);
        }
        Ok(storage)
    }

    /// The name mode every path given to this storage is parsed in.
    pub fn name_mode(&self) -> NameMode {
        self.names
    }

    /// Scan the base directory recursively for contracts, and give back what
    /// was passed by for its name, in path order. Nothing of that is logged
    /// here; the caller says it.
    pub fn scan_directory(&mut self) -> Result<Vec<PassedBy>> {
        let mut scan = Scan {
            base_dir: &self.base_dir,
            names: self.names,
            visiting: HashSet::from([self.base_dir.clone()]),
            found: HashMap::new(),
            passed_by: Vec::new(),
        };
        let scanned = scan.directory(&DirPath::root());
        let Scan {
            found,
            mut passed_by,
            ..
        } = scan;
        self.contracts = found;
        scanned?;
        passed_by.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(passed_by)
    }

    /// List contents of a directory (non-recursive)
    /// Returns a list of directory entries with their types
    ///
    /// An entry whose name the rule refuses is left out, and nothing is said
    /// of it: every listing would say it again.
    pub fn list_directory(&self, dir: &DirPath) -> Result<Vec<DirectoryEntry>> {
        let target_dir = on_disk(&self.base_dir, dir.as_str());

        // Ensure the path is within base_dir for security
        let canonical_target = target_dir
            .canonicalize()
            .context("Failed to canonicalize target directory")?;

        if !canonical_target.starts_with(&self.base_dir) {
            anyhow::bail!("Path is outside base directory");
        }

        if !canonical_target.is_dir() {
            anyhow::bail!("Path is not a directory: {:?}", canonical_target);
        }

        // Everything walked through to get here. A client following listings
        // must never be handed an entry that leads back into this chain.
        let chain = canonical_chain(&self.base_dir, dir);

        if chain[..chain.len().saturating_sub(1)].contains(&canonical_target) {
            anyhow::bail!("Symlink loop detected at: {:?}", canonical_target);
        }

        let mut entries = Vec::new();
        let dir_entries = std::fs::read_dir(&canonical_target)
            .with_context(|| format!("Failed to read directory: {:?}", canonical_target))?;

        for entry in dir_entries {
            let entry = entry.context("Failed to read directory entry")?;
            let path = entry.path();

            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Ok(child) = dir.child(&name, self.names) else {
                continue;
            };

            // Resolve rather than lstat, so a symlinked contract or directory
            // is listed exactly as the scanner registers it. Broken links and
            // links out of the tree drop out here.
            let Some(canonical) = resolve_within(&path, &self.base_dir) else {
                continue;
            };

            // A link back into the chain closes a loop. Leaving it out beats
            // offering a directory that errors the moment it is opened.
            if chain.contains(&canonical) {
                continue;
            }

            let metadata = std::fs::metadata(&path).context("Failed to read entry metadata")?;

            if metadata.is_dir() {
                entries.push(DirectoryEntry {
                    name: name.to_string(),
                    entry_type: EntryType::Directory,
                });
            } else if metadata.is_file() && child.as_contract().is_ok() {
                entries.push(DirectoryEntry {
                    name: name.to_string(),
                    entry_type: EntryType::Contract,
                });
            }
        }

        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }

    /// Get all contract paths, sorted - kept for backward compatibility
    pub fn list_contracts(&self) -> Vec<ContractPath> {
        let mut contracts: Vec<ContractPath> = self.contracts.keys().cloned().collect();
        contracts.sort();
        contracts
    }

    /// Load a contract by its path
    pub fn load_contract(&self, contract: &ContractPath) -> Result<String> {
        let absolute_path = self
            .contracts
            .get(contract)
            .ok_or_else(|| anyhow::anyhow!("Contract not found: {}", contract))?;

        std::fs::read_to_string(absolute_path)
            .with_context(|| format!("Failed to read contract file: {:?}", absolute_path))
    }

    /// Save a contract to the file system
    /// Creates directories as needed, and never goes through a link
    pub fn save_contract(&mut self, contract: &ContractPath, content: &str) -> Result<(), Refused> {
        let look = |path: &Path| match std::fs::symlink_metadata(path) {
            Ok(found) => Ok(Some(found)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Refused::Disk(
                anyhow::Error::new(e).context(format!("Failed to look at: {:?}", path)),
            )),
        };

        // Look at each directory on the way, then the file, before making
        // anything: a refusal leaves nothing behind. One at a time, so a way
        // too long for the disk stops at the first name it will not take.
        let mut missing_dirs = Vec::new();
        for dir in contract.dir().way_down() {
            let path = on_disk(&self.base_dir, dir);
            match look(&path)? {
                Some(found) if found.is_symlink() => {
                    return Err(Refused::Link(dir.to_string()));
                }
                Some(found) if !found.is_dir() => {
                    return Err(Refused::NotADirectory(dir.to_string()));
                }
                Some(_) => {}
                None => missing_dirs.push(path),
            }
        }
        let target_path = on_disk(&self.base_dir, contract.as_str());
        if look(&target_path)?.is_some_and(|found| found.is_symlink()) {
            return Err(Refused::Link(contract.to_string()));
        }

        for dir in missing_dirs {
            std::fs::create_dir(&dir)
                .with_context(|| format!("Failed to create directory: {:?}", dir))?;
        }

        // Write the file
        write_no_follow(&target_path, content)
            .with_context(|| format!("Failed to write contract file: {:?}", target_path))?;

        // Update the contracts map
        self.contracts.insert(contract.clone(), target_path);

        Ok(())
    }

    /// The canonical base directory every contract path is relative to.
    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    /// True when `contract` is in the path map.
    pub fn knows_contract(&self, contract: &ContractPath) -> bool {
        self.contracts.contains_key(contract)
    }

    /// True when `contract` is a file on disk the scanner would accept:
    /// it resolves inside the base directory (so a symlink out is refused).
    pub fn contract_exists(&self, contract: &ContractPath) -> bool {
        let path = on_disk(&self.base_dir, contract.as_str());
        path.is_file() && resolve_within(&path, &self.base_dir).is_some()
    }

    /// Add `contract` to the path map. Returns false if already there.
    pub fn register_contract(&mut self, contract: &ContractPath) -> bool {
        if self.contracts.contains_key(contract) {
            return false;
        }
        let path = on_disk(&self.base_dir, contract.as_str());
        self.contracts.insert(contract.clone(), path);
        true
    }

    /// Drop `contract` from the path map. Returns false if it was not there.
    pub fn forget_contract(&mut self, contract: &ContractPath) -> bool {
        self.contracts.remove(contract).is_some()
    }

    /// True when `contract` names a contract the startup scan would have
    /// registered had it existed then: a file on disk that resolves inside
    /// the base directory and is not reached through a symlink loop.
    pub fn is_scannable_contract(&self, contract: &ContractPath) -> bool {
        if !self.contract_exists(contract) {
            return false;
        }
        let dir = contract.dir();
        if dir.is_root() {
            return true;
        }
        // The scanner never walks through a directory twice on one way down.
        let chain = canonical_chain(&self.base_dir, &dir);
        let mut seen = HashSet::new();
        chain.len() == dir.way_down().count() + 1 && chain.into_iter().all(|c| seen.insert(c))
    }

    /// Add `contract` to the path map if the scanner would have found it.
    /// The map only follows the disk while something watches the file's
    /// directory, so a file created at any other time is picked up here.
    /// Returns whether the contract is now in the map.
    pub fn adopt_contract(&mut self, contract: &ContractPath) -> bool {
        if self.knows_contract(contract) {
            return true;
        }
        if !self.is_scannable_contract(contract) {
            return false;
        }
        self.register_contract(contract)
    }

    /// Drop every contract below directory `dir` (all of them for the base
    /// directory), returning their paths.
    pub fn forget_contracts_under(&mut self, dir: &DirPath) -> Vec<ContractPath> {
        let gone: Vec<ContractPath> = self
            .contracts
            .keys()
            .filter(|contract| dir.is_above(contract))
            .cloned()
            .collect();
        for contract in &gone {
            self.contracts.remove(contract);
        }
        gone
    }

    /// Drop contracts below directory `dir` that are no longer on disk,
    /// returning their paths.
    pub fn forget_missing_under(&mut self, dir: &DirPath) -> Vec<ContractPath> {
        let gone: Vec<ContractPath> = self
            .contracts
            .keys()
            .filter(|contract| dir.is_above(contract) && !self.contract_exists(contract))
            .cloned()
            .collect();
        for contract in &gone {
            self.contracts.remove(contract);
        }
        gone
    }

    /// Scan directory `dir` the way startup does and add any contracts the
    /// path map does not have yet, returning their paths. What the scan
    /// passes by for its name is not said here: this runs on every subscribe
    /// and for every directory the watcher sees change.
    pub fn scan_new_under(&mut self, dir: &DirPath) -> Vec<ContractPath> {
        let path = on_disk(&self.base_dir, dir.as_str());
        let Some(canonical) = resolve_within(&path, &self.base_dir) else {
            return Vec::new();
        };
        if !canonical.is_dir() {
            return Vec::new();
        }

        // Seed the loop guard with the way down to `dir`, exactly as the full
        // scan would have arrived here; a `dir` that closes a loop is skipped.
        let chain = canonical_chain(&self.base_dir, dir);
        if chain[..chain.len().saturating_sub(1)].contains(&canonical) {
            return Vec::new();
        }

        let mut scan = Scan {
            base_dir: &self.base_dir,
            names: self.names,
            visiting: chain.into_iter().collect(),
            found: HashMap::new(),
            passed_by: Vec::new(),
        };
        if let Err(e) = scan.directory(dir) {
            warn!("Failed to scan {:?} for new contracts: {}", path, e);
        }
        let found = scan.found;

        let mut added = Vec::new();
        for (contract, path) in found {
            if !self.contracts.contains_key(&contract) {
                self.contracts.insert(contract.clone(), path);
                added.push(contract);
            }
        }
        added.sort();
        added
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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

        let storage = Storage::new(&dir.0).expect("storage");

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

        let storage = Storage::new(&dir.0).expect("storage");
        let names = listed(&storage, "");

        assert_eq!(names, vec!["plain".to_string(), "visible.yaml".to_string()]);
    }

    #[cfg(unix)]
    fn symlink(original: impl AsRef<Path>, link: impl AsRef<Path>) {
        std::os::unix::fs::symlink(original, link).expect("create symlink");
    }

    #[test]
    #[cfg(unix)]
    fn symlinks_are_scanned_and_listed_alike() {
        let dir = TempDir::new();
        dir.write("real/inside.yaml", "kind: Agent\n");
        dir.write("plain.yaml", "kind: Agent\n");
        symlink("real", dir.0.join("linkdir"));
        symlink("plain.yaml", dir.0.join("linkfile.yaml"));

        let storage = Storage::new(&dir.0).expect("storage");

        // The scanner reaches contracts through both links...
        assert_eq!(
            known(&storage),
            vec![
                "linkdir/inside.yaml".to_string(),
                "linkfile.yaml".to_string(),
                "plain.yaml".to_string(),
                "real/inside.yaml".to_string(),
            ]
        );

        // ...and the listing shows the same links, rather than hiding entries
        // that are nonetheless loadable.
        let names = listed(&storage, "");
        assert_eq!(
            names,
            vec![
                "linkdir".to_string(),
                "linkfile.yaml".to_string(),
                "plain.yaml".to_string(),
                "real".to_string(),
            ]
        );
    }

    #[test]
    #[cfg(unix)]
    fn symlink_loop_is_walked_once_and_refused_by_listings() {
        let dir = TempDir::new();
        dir.write("sub/x.yaml", "kind: Agent\n");
        symlink("..", dir.0.join("sub/loop"));

        let storage = Storage::new(&dir.0).expect("storage");

        // Without the visited set this registers the same file once per level
        // the platform is willing to resolve.
        assert_eq!(known(&storage), vec!["sub/x.yaml".to_string()]);

        // The loop entry is left out of the listing, so a client walking the
        // tree is never offered the way back in...
        let names = listed(&storage, "sub");
        assert_eq!(names, vec!["x.yaml".to_string()]);

        // ...and asking for it directly is refused too.
        assert!(storage.list_directory(&directory("sub/loop")).is_err());
        assert!(storage.list_directory(&directory("sub/loop/sub")).is_err());
    }

    #[test]
    #[cfg(unix)]
    fn mutually_linked_directories_terminate() {
        // Neither link points at an ancestor of itself, so only tracking the
        // descent path catches this: a/to_b/to_a/to_b/... is walkable forever.
        let dir = TempDir::new();
        dir.write("a/x.yaml", "kind: Agent\n");
        dir.write("b/y.yaml", "kind: Agent\n");
        symlink(dir.0.join("b"), dir.0.join("a/to_b"));
        symlink(dir.0.join("a"), dir.0.join("b/to_a"));

        let storage = Storage::new(&dir.0).expect("storage");

        assert_eq!(
            known(&storage),
            vec![
                "a/to_b/y.yaml".to_string(),
                "a/x.yaml".to_string(),
                "b/to_a/x.yaml".to_string(),
                "b/y.yaml".to_string(),
            ]
        );

        // The second hop back is where the loop closes, so it is neither
        // listed nor reachable.
        let names = listed(&storage, "a/to_b");
        assert_eq!(names, vec!["y.yaml".to_string()]);
        assert!(storage.list_directory(&directory("a/to_b/to_a")).is_err());
    }

    #[test]
    #[cfg(unix)]
    fn symlinks_out_of_the_tree_and_broken_links_are_skipped() {
        let dir = TempDir::new();
        dir.write("base/ok.yaml", "kind: Agent\n");
        dir.write("outside/secret.yaml", "kind: Agent\n");
        symlink(dir.0.join("outside/secret.yaml"), dir.0.join("base/escape.yaml"));
        symlink(dir.0.join("outside"), dir.0.join("base/escapedir"));
        symlink("nowhere.yaml", dir.0.join("base/broken.yaml"));

        let storage = Storage::new(dir.0.join("base")).expect("storage");

        assert_eq!(known(&storage), vec!["ok.yaml".to_string()]);

        let names = listed(&storage, "");
        assert_eq!(names, vec!["ok.yaml".to_string()]);
    }

    #[test]
    fn a_contract_created_after_the_scan_is_adopted() {
        let dir = TempDir::new();
        dir.write("old.yaml", "kind: Agent\n");
        let mut storage = Storage::new(&dir.0).expect("storage");

        // Created while nothing watched: listed, but not in the path map.
        dir.write("sub/new.yaml", "kind: Agent\nname: new\n");
        let new = contract("sub/new.yaml");
        assert!(storage.load_contract(&new).is_err());
        assert!(storage.adopt_contract(&new));
        assert_eq!(
            storage.load_contract(&new).unwrap(),
            "kind: Agent\nname: new\n"
        );

        // What is not there is not adopted. A name the scanner passes by is
        // not a contract path, so it cannot be asked for.
        assert!(!storage.adopt_contract(&contract("missing.yaml")));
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

        let mut storage = Storage::new(&dir.0).expect("storage");
        assert_eq!(known(&storage), vec!["ok.yaml", "sub/ok.yml"]);
        assert_eq!(listed(&storage, ""), vec!["ok.yaml", "sub"]);
        assert_eq!(listed(&storage, "sub"), vec!["ok.yml"]);

        // The scan gives back what it passed by; `Storage::new` logs it.
        let character = |c| NotAPath::Character(c);
        let passed_by = storage.scan_directory().expect("scan");
        assert_eq!(
            passed_by,
            vec![
                PassedBy {
                    path: "a b.yaml".to_string(),
                    reason: character(' '),
                },
                PassedBy {
                    path: "my docs".to_string(),
                    reason: character(' '),
                },
                PassedBy {
                    path: "sub/c+d.yml".to_string(),
                    reason: character('+'),
                },
            ]
        );
        assert_eq!(known(&storage), vec!["ok.yaml", "sub/ok.yml"]);

        // A later scan for the watcher takes no more than startup did.
        assert!(storage.scan_new_under(&DirPath::root()).is_empty());
        assert!(storage.scan_new_under(&directory("sub")).is_empty());
    }

    #[test]
    #[cfg(unix)]
    fn adoption_refuses_symlinks_out_and_loops() {
        let dir = TempDir::new();
        dir.write("base/sub/x.yaml", "kind: Agent\n");
        dir.write("outside/secret.yaml", "kind: Agent\n");
        let mut storage = Storage::new(dir.0.join("base")).expect("storage");

        symlink(dir.0.join("outside/secret.yaml"), dir.0.join("base/escape.yaml"));
        symlink("..", dir.0.join("base/sub/loop"));
        dir.write("base/sub/y.yaml", "kind: Agent\n");

        assert!(!storage.adopt_contract(&contract("escape.yaml")));
        assert!(!storage.adopt_contract(&contract("sub/loop/sub/y.yaml")));
        assert!(storage.adopt_contract(&contract("sub/y.yaml")));
    }

    #[test]
    fn missing_contracts_are_forgotten_by_directory() {
        let dir = TempDir::new();
        dir.write("a.yaml", "kind: Agent\n");
        dir.write("sub/b.yaml", "kind: Agent\n");
        dir.write("sub/c.yaml", "kind: Agent\n");
        let mut storage = Storage::new(&dir.0).expect("storage");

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

    #[test]
    #[cfg(unix)]
    fn a_write_does_not_follow_a_link() {
        let dir = TempDir::new();
        dir.write("real.yaml", "kept");
        symlink("real.yaml", dir.0.join("link.yaml"));
        symlink("nowhere.yaml", dir.0.join("dangling.yaml"));

        let read = |name| std::fs::read_to_string(dir.0.join(name)).unwrap();
        assert!(write_no_follow(&dir.0.join("link.yaml"), "new").is_err());
        assert!(write_no_follow(&dir.0.join("dangling.yaml"), "new").is_err());
        assert_eq!(read("real.yaml"), "kept");
        assert!(!dir.0.join("nowhere.yaml").exists());

        write_no_follow(&dir.0.join("real.yaml"), "new").unwrap();
        assert_eq!(read("real.yaml"), "new");
    }
}
