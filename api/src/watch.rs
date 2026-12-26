//! Watching followed contract files and directories, for `GET /events`.
//!
//! Each `/events` connection subscribes with a [`FollowSet`]. The
//! [`WatchManager`] turns that into OS watches - the parent directory
//! (non-recursive) of a followed file, the directory itself (recursive) for a
//! followed directory - shared and reference-counted across subscribers. One
//! debounced watcher feeds a dispatch task that keeps the storage path map
//! current and hands each subscriber a [`ChangeBatch`] filtered to its set.
//!
//! No link is followed. A watch is taken only where the store says a real
//! directory is, a follow set with a link at a path or on the way to one is
//! refused, and what an event names is asked of the store before anything is
//! done with it. The OS watcher is told not to follow links either.

use futures_util::Stream;
use notify::{EventKind, RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{
    new_debouncer_opt, DebounceEventResult, Debouncer, RecommendedCache,
};
use promise_tracker::contract_path::{ContractPath, DirPath, NameMode};
use promise_tracker_store::{Refused, Store, There};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::{mpsc, RwLock};
use tracing::warn;

use crate::storage::Storage;

/// How long the debouncer waits for a burst of events (an editor's
/// temp-file-and-rename save, a `git checkout`) to settle.
const DEBOUNCE: Duration = Duration::from_millis(200);

/// What one client follows: single contract files and whole directories,
/// each a path the name rule accepts. The empty directory path is the base
/// directory itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FollowSet {
    pub files: BTreeSet<ContractPath>,
    pub dirs: BTreeSet<DirPath>,
}

/// Why a follow query was not taken. Its `Display` is what the client is
/// answered.
#[derive(Debug)]
pub enum BadQuery {
    /// A `file` or `dir` was refused.
    Refused(Refused),
    /// A key that is neither `file` nor `dir`. Holds the key.
    UnknownParameter(String),
}

impl fmt::Display for BadQuery {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            BadQuery::Refused(refused) => write!(f, "{}", refused),
            BadQuery::UnknownParameter(key) => write!(f, "Unknown parameter: '{}'", key),
        }
    }
}

impl FollowSet {
    /// Parse `file=<path>&dir=<path>` from a raw query string. Both keys may
    /// repeat; unknown keys are an error so a typo is not silently ignored.
    ///
    /// Each `file` is asked the name rule as a contract path and each `dir`
    /// as a directory path, so `dir=` alone is the base directory and a
    /// trailing `/` is refused.
    pub fn from_query(query: &str, mode: NameMode) -> Result<Self, BadQuery> {
        let refused = |reason| BadQuery::Refused(Refused::NotAPath(reason));
        let mut follow = FollowSet::default();
        for (key, value) in form_urlencoded::parse(query.as_bytes()) {
            match key.as_ref() {
                "file" => {
                    let file = ContractPath::parse(&value, mode).map_err(refused)?;
                    follow.files.insert(file);
                }
                "dir" => {
                    let dir = DirPath::parse(&value, mode).map_err(refused)?;
                    follow.dirs.insert(dir);
                }
                other => return Err(BadQuery::UnknownParameter(other.to_string())),
            }
        }
        Ok(follow)
    }

    fn contains(&self, path: &ContractPath) -> bool {
        self.files.contains(path) || self.dirs.iter().any(|dir| dir.is_above(path))
    }
}

/// One debounced batch of changes, as sent in an SSE `data:` line.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ChangeBatch {
    pub added: BTreeSet<String>,
    pub changed: BTreeSet<String>,
    pub removed: BTreeSet<String>,
}

impl ChangeBatch {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.changed.is_empty() && self.removed.is_empty()
    }
}

/// What the watcher saw happen to one contract path in a batch.
#[derive(Debug, Clone, Copy)]
struct Observed {
    exists: bool,
    /// Whether the path map had it before this batch.
    was_known: bool,
}

/// One watched directory: a real directory with no link on the way to it.
/// It may be followed under several relative names, each with its own
/// counts: where the file system does not tell case apart, `sub` and `SUB`
/// are the one directory, and both are taken until the store's guard refuses
/// all but one spelling. The operating system is given one watch for it,
/// since it would not tell two apart either.
struct Root {
    names: HashMap<DirPath, Counts>,
    /// The mode the OS watch is currently registered with.
    mode: RecursiveMode,
}

/// How many subscribers hold a directory under one name: for a followed
/// directory (`recursive`), and for a followed file in it (`flat`).
#[derive(Default)]
struct Counts {
    recursive: usize,
    flat: usize,
}

impl Counts {
    /// The count a hold of this kind is in.
    fn of(&mut self, recursive: bool) -> &mut usize {
        if recursive {
            &mut self.recursive
        } else {
            &mut self.flat
        }
    }

    fn is_held(&self) -> bool {
        self.recursive > 0 || self.flat > 0
    }
}

impl Root {
    fn wanted_mode(&self) -> RecursiveMode {
        if self.names.values().any(|counts| counts.recursive > 0) {
            RecursiveMode::Recursive
        } else {
            RecursiveMode::NonRecursive
        }
    }
}

/// A watch one subscriber holds: the directory as the disk spells it, the
/// relative name it was followed under, and whether recursive.
type Hold = (PathBuf, DirPath, bool);

struct Subscriber {
    follow: FollowSet,
    holds: Vec<Hold>,
    tx: mpsc::UnboundedSender<ChangeBatch>,
}

struct Inner {
    debouncer: Debouncer<RecommendedWatcher, RecommendedCache>,
    /// Watched directory, as the store says the disk spells it -> its watch.
    roots: HashMap<PathBuf, Root>,
    subscribers: HashMap<u64, Subscriber>,
    next_id: u64,
}

struct Shared {
    storage: Arc<RwLock<Storage>>,
    /// The store the storage is over: asked where a directory is, which
    /// needs no lock.
    store: Store,
    inner: Mutex<Inner>,
}

/// Shared, reference-counted file watching for every `/events` client.
#[derive(Clone)]
pub struct WatchManager {
    shared: Arc<Shared>,
}

impl WatchManager {
    /// Start the (idle) watcher and its dispatch task, over `storage` and
    /// the store it is over. Must be called inside a Tokio runtime.
    pub fn new(storage: Arc<RwLock<Storage>>, store: Store) -> anyhow::Result<Self> {
        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<PathBuf>>();

        let handler = move |result: DebounceEventResult| {
            match result {
                Ok(events) => {
                    let paths: Vec<PathBuf> = events
                        .into_iter()
                        // Reads (inotify open/close) say nothing about content.
                        .filter(|event| !matches!(event.kind, EventKind::Access(_)))
                        .flat_map(|event| event.event.paths)
                        .collect();
                    if !paths.is_empty() {
                        let _ = tx.send(paths);
                    }
                }
                Err(errors) => {
                    for error in errors {
                        warn!("File watch error: {}", error);
                    }
                }
            }
        };
        // The debouncer's defaults, but that a recursive watch goes into no
        // linked directory. Where the backend walks the tree itself (inotify,
        // kqueue) it would by default, and take watches outside the base
        // directory.
        let debouncer = new_debouncer_opt::<_, RecommendedWatcher, RecommendedCache>(
            DEBOUNCE,
            None,
            handler,
            RecommendedCache::new(),
            notify::Config::default().with_follow_symlinks(false),
        )?;

        let shared = Arc::new(Shared {
            storage,
            store,
            inner: Mutex::new(Inner {
                debouncer,
                roots: HashMap::new(),
                subscribers: HashMap::new(),
                next_id: 0,
            }),
        });

        // The task holds only a weak reference; dropping the last manager
        // drops the debouncer, which closes the channel and ends the task.
        let weak = Arc::downgrade(&shared);
        tokio::spawn(async move {
            while let Some(paths) = rx.recv().await {
                let Some(shared) = weak.upgrade() else {
                    break;
                };
                shared.dispatch(paths).await;
            }
        });

        Ok(Self { shared })
    }

    /// Start watching everything in `follow`. Watches are in place when this
    /// returns; they are released when the returned stream is dropped.
    ///
    /// Each followed path is looked at through the store first, and each
    /// directory to watch is found there. A link at one, or on the way to
    /// it, refuses the whole set, and so does a failure of the disk; no watch
    /// is taken. A followed file or directory whose directory is not there,
    /// or has a file on the way, is accepted and not watched; the rest of the
    /// set still is.
    ///
    /// The path map only tracks the disk while a watch covers it, so once the
    /// watches are in place the followed paths are reconciled with the disk:
    /// contracts that appeared or vanished while unwatched are picked up or
    /// dropped, and later events report them against an accurate map.
    pub async fn subscribe(&self, follow: FollowSet) -> Result<Subscription, Refused> {
        let wanted = self.shared.directories_to_watch(&follow)?;
        let subscription = self.watch(follow.clone(), wanted);
        self.shared.reconcile(&follow).await;
        Ok(subscription)
    }

    fn watch(&self, follow: FollowSet, wanted: Vec<Hold>) -> Subscription {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut inner = self.shared.lock();

        let mut holds = Vec::new();
        for hold in wanted {
            if self.shared.acquire(&mut inner, &hold) {
                holds.push(hold);
            }
        }

        let id = inner.next_id;
        inner.next_id += 1;
        inner.subscribers.insert(id, Subscriber { follow, holds, tx });

        Subscription {
            id,
            shared: self.shared.clone(),
            rx,
        }
    }

    /// Currently watched directories and whether each is recursive.
    #[cfg(test)]
    pub(crate) fn watched(&self) -> Vec<(PathBuf, bool)> {
        let inner = self.shared.lock();
        let mut watched: Vec<_> = inner
            .roots
            .iter()
            .map(|(path, root)| (path.clone(), root.mode == RecursiveMode::Recursive))
            .collect();
        watched.sort();
        watched
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Bring the path map in line with the disk for everything `follow`
    /// names. Nothing is reported; the subscriber fetches what it follows.
    async fn reconcile(&self, follow: &FollowSet) {
        let mut storage = self.storage.write().await;
        for dir in &follow.dirs {
            storage.forget_missing_under(dir);
            storage.scan_new_under(dir);
        }
        for file in &follow.files {
            if storage.contract_exists(file) {
                storage.register_contract(file);
            } else {
                storage.forget_contract(file);
            }
        }
    }

    /// The watches `follow` asks for: each directory to watch, where the
    /// store says it is on disk. Refused when the store refuses a look at a
    /// path `follow` names: a link is there or on the way to it, or the disk
    /// failed. A directory that is not there is left out, and nothing is
    /// refused for it.
    fn directories_to_watch(&self, follow: &FollowSet) -> Result<Vec<Hold>, Refused> {
        // A followed file is looked at itself, for a link at it.
        for file in &follow.files {
            self.store.look(&file.as_dir())?;
        }
        let wanted = follow
            .files
            .iter()
            .map(|file| (file.dir(), false))
            .chain(follow.dirs.iter().map(|dir| (dir.clone(), true)));

        // Many followed files share a directory: each is found once.
        let mut found: HashMap<DirPath, Option<PathBuf>> = HashMap::new();
        let mut holds = Vec::new();
        for (name, recursive) in wanted {
            let on_disk = match found.get(&name) {
                Some(on_disk) => on_disk.clone(),
                None => {
                    let on_disk = self.store.directory_on_disk(&name)?;
                    if on_disk.is_none() {
                        warn!("Not watching '{}': no directory is there", name);
                    }
                    found.insert(name.clone(), on_disk.clone());
                    on_disk
                }
            };
            if let Some(on_disk) = on_disk {
                holds.push((on_disk, name, recursive));
            }
        }
        Ok(holds)
    }

    /// Whether a real directory is at `name` now, with no link on the way.
    fn is_there(&self, name: &DirPath) -> bool {
        matches!(self.store.look(name), Ok(There::Directory))
    }

    /// Take one reference on the watch for the directory at `on_disk`, under
    /// the name it was followed by: false when no watch could be taken.
    fn acquire(&self, inner: &mut Inner, (on_disk, name, recursive): &Hold) -> bool {
        let Inner {
            debouncer, roots, ..
        } = inner;
        let is_new = !roots.contains_key(on_disk);
        let root = roots.entry(on_disk.clone()).or_insert_with(|| Root {
            names: HashMap::new(),
            mode: RecursiveMode::NonRecursive,
        });
        *root.names.entry(name.clone()).or_default().of(*recursive) += 1;

        let wanted = root.wanted_mode();
        if is_new {
            if let Err(e) = debouncer.watch(on_disk, wanted) {
                warn!("Failed to watch {:?}: {}", on_disk, e);
                roots.remove(on_disk);
                return false;
            }
            root.mode = wanted;
        } else if wanted != root.mode {
            // Upgrading a shared watch to recursive. If that fails, give back
            // only this reference and put the existing watch back, so other
            // subscribers keep what they hold.
            let _ = unwatch(debouncer, on_disk);
            match debouncer.watch(on_disk, wanted) {
                Ok(()) => root.mode = wanted,
                Err(e) => {
                    warn!("Failed to watch {:?} recursively: {}", on_disk, e);
                    let counts = root.names.get_mut(name).expect("counts just taken");
                    *counts.of(*recursive) -= 1;
                    if !counts.is_held() {
                        root.names.remove(name);
                    }
                    let previous = root.mode;
                    if let Err(e) = debouncer.watch(on_disk, previous) {
                        warn!("Failed to restore the watch on {:?}: {}", on_disk, e);
                        roots.remove(on_disk);
                    }
                    return false;
                }
            }
        }

        true
    }

    /// Give back one reference taken by `acquire`.
    fn release(&self, inner: &mut Inner, (on_disk, name, recursive): &Hold) {
        let Inner {
            debouncer, roots, ..
        } = inner;
        let Some(root) = roots.get_mut(on_disk) else {
            return;
        };
        if let Some(counts) = root.names.get_mut(name) {
            let count = counts.of(*recursive);
            *count = count.saturating_sub(1);
            if !counts.is_held() {
                root.names.remove(name);
            }
        }

        if root.names.is_empty() {
            roots.remove(on_disk);
            let _ = unwatch(debouncer, on_disk);
            return;
        }

        let wanted = root.wanted_mode();
        if wanted != root.mode {
            let previous = root.mode;
            let _ = unwatch(debouncer, on_disk);
            match debouncer.watch(on_disk, wanted) {
                Ok(()) => root.mode = wanted,
                Err(e) => {
                    // A recursive watch still covers what a flat one would;
                    // dispatch filters by depth, so keep the old mode.
                    warn!("Failed to re-watch {:?} non-recursively: {}", on_disk, e);
                    if let Err(e) = debouncer.watch(on_disk, previous) {
                        warn!("Failed to restore the watch on {:?}: {}", on_disk, e);
                        roots.remove(on_disk);
                    }
                }
            }
        }
    }

    /// Route one debounced batch of absolute paths to subscribers.
    async fn dispatch(&self, paths: Vec<PathBuf>) {
        // Snapshot routing state; the lock is not held across the await below.
        let (candidates, subscribers) = {
            let inner = self.lock();
            let mut candidates: BTreeMap<String, bool> = BTreeMap::new();
            for path in &paths {
                for (on_disk, root) in &inner.roots {
                    let Ok(rest) = path.strip_prefix(on_disk) else {
                        continue;
                    };
                    let Some(rest) = relative_str(rest) else {
                        continue;
                    };
                    let depth = rest.split('/').filter(|s| !s.is_empty()).count();
                    // An event on a watched directory itself matters only when
                    // the directory is gone, or is a real directory no more.
                    // Removing a tree can arrive as just that one event (macOS
                    // collapses the children into it), so sweep everything
                    // under it, whatever the watch's mode: a followed file's
                    // parent going takes the file with it.
                    let root_gone =
                        depth == 0 && !root.names.keys().any(|name| self.is_there(name));
                    for (name, counts) in &root.names {
                        if root_gone {
                            *candidates.entry(name.to_string()).or_default() = true;
                            continue;
                        }
                        let recursive = counts.recursive > 0;
                        if depth == 0 || (!recursive && depth != 1) {
                            continue;
                        }
                        let relative = if name.is_root() {
                            rest.clone()
                        } else {
                            format!("{}/{}", name, rest)
                        };
                        *candidates.entry(relative).or_default() |= recursive;
                    }
                }
            }
            let subscribers: Vec<_> = inner
                .subscribers
                .values()
                .map(|sub| (sub.follow.clone(), sub.tx.clone()))
                .collect();
            (candidates, subscribers)
        };

        if candidates.is_empty() {
            return;
        }

        let observed = {
            let mut storage = self.storage.write().await;
            let mut observed: BTreeMap<ContractPath, Observed> = BTreeMap::new();
            for (relative, recursive) in &candidates {
                for (path, seen) in observe(&mut storage, relative, *recursive) {
                    // A path seen twice in one batch (via its directory and
                    // itself) keeps the first "known before" and the last state.
                    observed
                        .entry(path)
                        .and_modify(|first| first.exists = seen.exists)
                        .or_insert(seen);
                }
            }
            observed
        };

        for (follow, tx) in subscribers {
            let batch = classify(&follow, &observed);
            if !batch.is_empty() {
                let _ = tx.send(batch);
            }
        }
    }
}

/// Drop the OS watch on `path`.
///
/// Known gap: `Debouncer::unwatch` also forgets the file-ID cache roots of
/// every watched directory *below* `path` (it matches by prefix), so a
/// nested watch loses rename stitching and rescans until it is re-registered.
/// The debouncer cannot re-add a cache root without registering the OS watch
/// a second time (duplicate FSEvents paths, shared inotify descriptors), so
/// this is left alone: events from the nested directory still arrive, and
/// dispatch re-reads the disk for every path it is told about.
fn unwatch(
    debouncer: &mut Debouncer<RecommendedWatcher, RecommendedCache>,
    path: &Path,
) -> notify::Result<()> {
    debouncer.unwatch(path)
}

/// `/`-separated form of a relative path, or `None` for non-UTF-8 names.
fn relative_str(path: &Path) -> Option<String> {
    let parts: Option<Vec<&str>> = path.components().map(|c| c.as_os_str().to_str()).collect();
    parts.map(|parts| parts.join("/"))
}

/// Bring the path map in line with what is on disk at `relative`, and report
/// the contract paths affected. A directory under a recursive watch is
/// rescanned when present (new contracts) or swept from the map when gone.
///
/// `relative` is what the watcher saw, so the store is asked first what a
/// walk would say of it. A link there, or a name the rule refuses, is passed
/// by with the walk's warning. A refused name is then left alone, and a link
/// is as if nothing were there: the store gives nothing at it or below it.
fn observe(
    storage: &mut Storage,
    relative: &str,
    recursive: bool,
) -> Vec<(ContractPath, Observed)> {
    if let Some(passed) = storage.store().passed_by(relative) {
        warn!("Passing by '{}': {}", passed.path, passed.reason);
    }
    let Ok(dir) = DirPath::parse(relative, storage.name_mode()) else {
        return Vec::new();
    };

    if let Ok(file) = dir.as_contract() {
        let was_known = storage.knows_contract(&file);
        let exists = storage.contract_exists(&file);
        if exists && !was_known {
            storage.register_contract(&file);
        } else if !exists && was_known {
            storage.forget_contract(&file);
        }
        if !exists && !was_known {
            return Vec::new();
        }
        return vec![(file, Observed { exists, was_known })];
    }

    if !recursive {
        return Vec::new();
    }

    let is_there = matches!(storage.store().look(&dir), Ok(There::Directory));
    if is_there {
        storage
            .scan_new_under(&dir)
            .into_iter()
            .map(|path| (path, Observed { exists: true, was_known: false }))
            .collect()
    } else {
        storage
            .forget_contracts_under(&dir)
            .into_iter()
            .map(|path| (path, Observed { exists: false, was_known: true }))
            .collect()
    }
}

/// The part of a batch one subscriber follows.
fn classify(follow: &FollowSet, observed: &BTreeMap<ContractPath, Observed>) -> ChangeBatch {
    let mut batch = ChangeBatch::default();
    for (path, seen) in observed {
        if !follow.contains(path) {
            continue;
        }
        match (seen.exists, seen.was_known) {
            (true, true) => {
                batch.changed.insert(path.to_string());
            }
            // A directly followed file coming back is a change to it; only a
            // followed directory gains new files.
            (true, false) if follow.files.contains(path) => {
                batch.changed.insert(path.to_string());
            }
            (true, false) => {
                batch.added.insert(path.to_string());
            }
            (false, true) => {
                batch.removed.insert(path.to_string());
            }
            (false, false) => {}
        }
    }
    batch
}

/// The stream of batches for one `/events` connection. Dropping it (the
/// client disconnecting) releases its watches.
pub struct Subscription {
    id: u64,
    shared: Arc<Shared>,
    rx: mpsc::UnboundedReceiver<ChangeBatch>,
}

impl Stream for Subscription {
    type Item = ChangeBatch;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let mut inner = self.shared.lock();
        if let Some(subscriber) = inner.subscribers.remove(&self.id) {
            for hold in &subscriber.holds {
                self.shared.release(&mut inner, hold);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use std::time::Instant;

    /// Generous: FSEvents on macOS can take a while to deliver.
    const WAIT: Duration = Duration::from_secs(10);
    /// How long to listen when asserting nothing (more) arrives.
    const QUIET: Duration = Duration::from_millis(1500);

    struct Fixture {
        dir: tempfile::TempDir,
        storage: Arc<RwLock<Storage>>,
        manager: WatchManager,
    }

    impl Fixture {
        fn new(files: &[&str]) -> Self {
            let dir = tempfile::tempdir().expect("temp dir");
            for file in files {
                write(&dir.path().join(file), "kind: Agent\nname: a\n");
            }
            let storage = Storage::new(dir.path()).expect("storage");
            let store = storage.store().clone();
            let storage = Arc::new(RwLock::new(storage));
            let manager = WatchManager::new(storage.clone(), store).expect("manager");
            Fixture {
                dir,
                storage,
                manager,
            }
        }

        fn path(&self, relative: &str) -> PathBuf {
            self.dir.path().join(relative)
        }

        /// Where the store says the base directory is.
        fn base(&self) -> PathBuf {
            match self.manager.shared.store.directory_on_disk(&DirPath::root()) {
                Ok(Some(base)) => base,
                other => panic!("the base directory: {:?}", other),
            }
        }

        async fn subscribe(&self, query: &str) -> Subscription {
            let sub = self
                .manager
                .subscribe(FollowSet::from_query(query, NameMode::AsWritten).expect("query"))
                .await
                .expect("a subscription");
            // Let the native watcher settle so setup writes are not reported
            // and the first test write is.
            tokio::time::sleep(Duration::from_millis(300)).await;
            sub
        }
    }

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent");
        }
        std::fs::write(path, content).expect("write");
    }

    /// Merge batches until `done` holds for the union, or fail after WAIT.
    async fn until(sub: &mut Subscription, done: impl Fn(&ChangeBatch) -> bool) -> ChangeBatch {
        let deadline = Instant::now() + WAIT;
        let mut all = ChangeBatch::default();
        while !done(&all) {
            let left = deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(left, sub.next()).await {
                Ok(Some(batch)) => {
                    all.added.extend(batch.added);
                    all.changed.extend(batch.changed);
                    all.removed.extend(batch.removed);
                }
                _ => panic!("timed out waiting; got so far: {:?}", all),
            }
        }
        all
    }

    /// Everything that arrives within QUIET.
    async fn drain(sub: &mut Subscription) -> ChangeBatch {
        let mut all = ChangeBatch::default();
        while let Ok(Some(batch)) = tokio::time::timeout(QUIET, sub.next()).await {
            all.added.extend(batch.added);
            all.changed.extend(batch.changed);
            all.removed.extend(batch.removed);
        }
        all
    }

    fn set(paths: &[&str]) -> BTreeSet<String> {
        paths.iter().map(|p| p.to_string()).collect()
    }

    /// Whether the path map has `path` and its file can be read.
    fn loads(storage: &Storage, path: &str) -> bool {
        let path = ContractPath::parse(path, NameMode::AsWritten).expect("a contract path");
        storage.load_contract(&path).is_ok()
    }

    /// The path map's contracts, sorted.
    fn known(storage: &Storage) -> Vec<String> {
        let contracts = storage.list_contracts();
        contracts.iter().map(|path| path.to_string()).collect()
    }

    /// The cases are the rule's own (`contract_path.rs`); the refused ones
    /// here show that the query asks it, of a `file` and of a `dir`.
    #[test]
    fn follow_query_parses_repeats_and_rejects_bad_paths() {
        let query = |query| FollowSet::from_query(query, NameMode::AsWritten);
        let texts = |follow: &FollowSet| -> (BTreeSet<String>, BTreeSet<String>) {
            (
                follow.files.iter().map(|file| file.to_string()).collect(),
                follow.dirs.iter().map(|dir| dir.to_string()).collect(),
            )
        };

        let follow = query("file=a.yaml&file=sub%2Fb.yml&dir=sub&dir=x&dir=a.yaml").unwrap();
        assert_eq!(
            texts(&follow),
            (set(&["a.yaml", "sub/b.yml"]), set(&["a.yaml", "sub", "x"]))
        );

        // `dir=` alone is the base directory.
        assert_eq!(texts(&query("dir=").unwrap()), (set(&[]), set(&[""])));
        assert_eq!(query("").unwrap(), FollowSet::default());

        for (bad, reason) in [
            ("file=notes.txt", "'notes.txt' does not end in .yaml or .yml"),
            // A trailing `/` is an empty segment.
            ("dir=sub/", "'sub/' has an empty path segment"),
            ("other=x", "Unknown parameter: 'other'"),
        ] {
            assert_eq!(query(bad).unwrap_err().to_string(), reason, "{}", bad);
        }
    }

    /// What the watcher saw is asked the rule before anything is done with it.
    #[test]
    fn a_name_the_rule_refuses_is_passed_by_when_it_is_seen() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut storage = Storage::new(dir.path()).expect("storage");
        for file in ["a b.yaml", "my docs/in.yaml", ".git/in.yaml", "sub/ok.yaml"] {
            write(&dir.path().join(file), "kind: Agent\nname: a\n");
        }

        for seen in ["a b.yaml", "my docs", "my docs/in.yaml", ".git", ".git/in.yaml"] {
            assert!(observe(&mut storage, seen, true).is_empty(), "{}", seen);
        }
        assert!(known(&storage).is_empty());

        let observed = observe(&mut storage, "sub", true);
        let paths: Vec<&str> = observed.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(paths, vec!["sub/ok.yaml"]);
        assert_eq!(known(&storage), vec!["sub/ok.yaml"]);
    }

    #[cfg(unix)]
    fn symlink(original: &str, link: PathBuf) {
        std::os::unix::fs::symlink(original, link).expect("create symlink");
    }

    /// What the watcher saw is asked of the store before anything is done
    /// with it, and the store gives nothing at a link or below one.
    #[test]
    #[cfg(unix)]
    fn a_link_that_is_seen_is_as_if_nothing_were_there() {
        let dir = tempfile::tempdir().expect("temp dir");
        for file in ["real/in.yaml", "a.yaml", "sub/b.yaml"] {
            write(&dir.path().join(file), "kind: Agent\nname: a\n");
        }
        let mut storage = Storage::new(dir.path()).expect("storage");
        let removed = |observed: Vec<(ContractPath, Observed)>| -> Vec<String> {
            let gone = |seen: &Observed| !seen.exists && seen.was_known;
            assert!(observed.iter().all(|(_, seen)| gone(seen)), "{:?}", observed);
            observed.iter().map(|(path, _)| path.to_string()).collect()
        };

        // New links, to a file and to a directory: nothing is taken.
        symlink("real/in.yaml", dir.path().join("new.yaml"));
        symlink("real", dir.path().join("linked"));
        for seen in ["new.yaml", "linked", "linked/in.yaml"] {
            assert!(observe(&mut storage, seen, true).is_empty(), "{}", seen);
        }

        // A known contract, and a known directory, that a link took the
        // place of: what was there is gone.
        std::fs::remove_file(dir.path().join("a.yaml")).unwrap();
        symlink("real/in.yaml", dir.path().join("a.yaml"));
        std::fs::remove_dir_all(dir.path().join("sub")).unwrap();
        symlink("real", dir.path().join("sub"));
        assert_eq!(removed(observe(&mut storage, "a.yaml", false)), ["a.yaml"]);
        assert_eq!(removed(observe(&mut storage, "sub", true)), ["sub/b.yaml"]);
        assert_eq!(known(&storage), vec!["real/in.yaml"]);
    }

    #[tokio::test]
    async fn edit_and_atomic_rename_save_are_changes() {
        let fx = Fixture::new(&["kube.yaml"]);
        let mut sub = fx.subscribe("file=kube.yaml").await;

        write(&fx.path("kube.yaml"), "kind: Agent\nname: b\n");
        let got = until(&mut sub, |b| b.changed.contains("kube.yaml")).await;
        assert!(got.added.is_empty() && got.removed.is_empty(), "{:?}", got);
        drain(&mut sub).await;

        // Editor-style save: write a temp file, rename it over the original.
        write(&fx.path("kube.yaml.tmp"), "kind: Agent\nname: c\n");
        std::fs::rename(fx.path("kube.yaml.tmp"), fx.path("kube.yaml")).unwrap();
        let got = until(&mut sub, |b| b.changed.contains("kube.yaml")).await;
        let rest = drain(&mut sub).await;
        assert_eq!(got.changed, set(&["kube.yaml"]));
        assert!(got.added.is_empty() && got.removed.is_empty(), "{:?}", got);
        assert!(rest.removed.is_empty() && rest.added.is_empty(), "{:?}", rest);
    }

    #[tokio::test]
    async fn followed_dir_reports_adds_changes_and_removes() {
        let fx = Fixture::new(&["sub/one.yaml", "other.yaml"]);
        let mut sub = fx.subscribe("dir=sub").await;

        write(&fx.path("sub/two.yaml"), "kind: Agent\nname: two\n");
        write(&fx.path("sub/deep/three.yml"), "kind: Agent\nname: three\n");
        let got = until(&mut sub, |b| b.added.len() == 2).await;
        assert_eq!(got.added, set(&["sub/deep/three.yml", "sub/two.yaml"]));

        // New files are in the path map, so GET would serve them.
        {
            let storage = fx.storage.read().await;
            assert!(loads(&storage, "sub/two.yaml"));
            assert!(loads(&storage, "sub/deep/three.yml"));
        }
        drain(&mut sub).await;

        write(&fx.path("sub/one.yaml"), "kind: Agent\nname: one-b\n");
        until(&mut sub, |b| b.changed.contains("sub/one.yaml")).await;
        drain(&mut sub).await;

        std::fs::remove_file(fx.path("sub/one.yaml")).unwrap();
        let got = until(&mut sub, |b| b.removed.contains("sub/one.yaml")).await;
        assert!(got.added.is_empty(), "{:?}", got);
        assert!(!loads(&*fx.storage.read().await, "sub/one.yaml"));
        drain(&mut sub).await;

        // Removing a whole directory removes everything under it.
        std::fs::remove_dir_all(fx.path("sub/deep")).unwrap();
        until(&mut sub, |b| b.removed.contains("sub/deep/three.yml")).await;

        // Hidden and non-contract files never show up.
        write(&fx.path("sub/.swap.yaml"), "x");
        write(&fx.path("sub/notes.txt"), "x");
        write(&fx.path("other.yaml"), "kind: Agent\nname: other-b\n");
        assert_eq!(drain(&mut sub).await, ChangeBatch::default());
    }

    #[tokio::test]
    async fn directly_followed_file_removed_then_recreated() {
        let fx = Fixture::new(&["kube.yaml"]);
        let mut sub = fx.subscribe("file=kube.yaml").await;

        std::fs::remove_file(fx.path("kube.yaml")).unwrap();
        until(&mut sub, |b| b.removed.contains("kube.yaml")).await;
        drain(&mut sub).await;

        write(&fx.path("kube.yaml"), "kind: Agent\nname: back\n");
        let got = until(&mut sub, |b| b.changed.contains("kube.yaml")).await;
        assert!(got.added.is_empty(), "{:?}", got);
        assert!(loads(&*fx.storage.read().await, "kube.yaml"));
    }

    #[tokio::test]
    async fn events_are_filtered_to_the_follow_set() {
        let fx = Fixture::new(&["followed.yaml", "sibling.yaml"]);
        let mut sub = fx.subscribe("file=followed.yaml").await;
        let mut sibling_sub = fx.subscribe("file=sibling.yaml").await;

        write(&fx.path("sibling.yaml"), "kind: Agent\nname: s\n");
        write(&fx.path("brand-new.yaml"), "kind: Agent\nname: n\n");
        until(&mut sibling_sub, |b| b.changed.contains("sibling.yaml")).await;

        // Positive control: the followed file still comes through.
        write(&fx.path("followed.yaml"), "kind: Agent\nname: f\n");
        let got = until(&mut sub, |b| b.changed.contains("followed.yaml")).await;
        let rest = drain(&mut sub).await;
        assert_eq!(got.changed, set(&["followed.yaml"]));
        assert!(got.added.is_empty() && got.removed.is_empty(), "{:?}", got);
        assert_eq!(rest, ChangeBatch::default());
    }

    #[tokio::test]
    async fn watches_are_shared_and_released_with_the_last_subscriber() {
        let fx = Fixture::new(&["a.yaml", "b.yaml", "sub/c.yaml"]);
        let base = fx.base();
        assert!(fx.manager.watched().is_empty());

        let first = fx.subscribe("file=a.yaml&file=b.yaml").await;
        let second = fx.subscribe("file=a.yaml").await;
        assert_eq!(fx.manager.watched(), vec![(base.clone(), false)]);

        // Following the same directory recursively upgrades the one watch.
        let third = fx.subscribe("dir=").await;
        assert_eq!(fx.manager.watched(), vec![(base.clone(), true)]);
        drop(third);
        assert_eq!(fx.manager.watched(), vec![(base.clone(), false)]);

        let fourth = fx.subscribe("file=sub/c.yaml&file=missing/x.yaml").await;
        assert_eq!(
            fx.manager.watched(),
            vec![(base.clone(), false), (base.join("sub"), false)]
        );
        drop(fourth);

        drop(first);
        assert_eq!(fx.manager.watched(), vec![(base.clone(), false)]);
        drop(second);
        assert!(fx.manager.watched().is_empty());
        assert!(fx.manager.shared.lock().subscribers.is_empty());
    }

    /// Whether the file system `dir` is on tells `probe` from `PROBE`: found
    /// out by making one and looking for the other, following nothing.
    fn tells_case_apart(dir: &Path) -> bool {
        std::fs::write(dir.join("probe"), "").expect("probe");
        let other = std::fs::symlink_metadata(dir.join("PROBE")).is_ok();
        std::fs::remove_file(dir.join("probe")).expect("remove probe");
        !other
    }

    const EDITED: &str = "kind: Agent\nname: edited\n";

    /// Where the file system does not tell case apart, `sub` and `SUB` are
    /// one directory, and the operating system takes one watch for it: each
    /// subscriber hears of it under the name it asked by, and one leaving
    /// takes nothing from the other.
    #[tokio::test]
    async fn a_directory_followed_under_two_spellings_has_one_watch() {
        let fx = Fixture::new(&["sub/one.yaml", "sub/deep/two.yaml"]);
        if tells_case_apart(fx.dir.path()) {
            println!("this file system tells case apart: the test does not apply");
            return;
        }
        let watch = vec![(fx.base().join("sub"), true)];

        let mut asked = fx.subscribe("dir=sub").await;
        let mut other = fx.subscribe("dir=SUB").await;
        assert_eq!(fx.manager.watched(), watch);

        write(&fx.path("sub/one.yaml"), EDITED);
        let got = until(&mut asked, |b| !b.changed.is_empty()).await;
        assert_eq!(got.changed, set(&["sub/one.yaml"]));
        let got = until(&mut other, |b| !b.changed.is_empty()).await;
        assert_eq!(got.changed, set(&["SUB/one.yaml"]));

        // The other spelling leaves, and the watch stays as it was.
        drop(other);
        assert_eq!(fx.manager.watched(), watch);
        drain(&mut asked).await;
        write(&fx.path("sub/one.yaml"), "kind: Agent\nname: again\n");
        write(&fx.path("sub/deep/two.yaml"), EDITED);
        let got = until(&mut asked, |b| b.changed.len() == 2).await;
        assert_eq!(got.changed, set(&["sub/deep/two.yaml", "sub/one.yaml"]));

        drop(asked);
        assert!(fx.manager.watched().is_empty());
    }

    /// A file followed under the other spelling asks for its directory alone,
    /// and takes nothing from whoever follows the whole directory.
    #[tokio::test]
    async fn a_file_followed_under_another_spelling_leaves_the_directory_followed_in_full() {
        let fx = Fixture::new(&["sub/one.yaml", "sub/deep/two.yaml"]);
        if tells_case_apart(fx.dir.path()) {
            println!("this file system tells case apart: the test does not apply");
            return;
        }
        let sub = fx.base().join("sub");

        let mut whole = fx.subscribe("dir=sub").await;
        let mut file = fx.subscribe("file=SUB/one.yaml").await;
        assert_eq!(fx.manager.watched(), vec![(sub.clone(), true)]);

        // Two levels down is still heard, and the file under its own name.
        write(&fx.path("sub/deep/two.yaml"), EDITED);
        write(&fx.path("sub/one.yaml"), EDITED);
        let got = until(&mut whole, |b| b.changed.len() == 2).await;
        assert_eq!(got.changed, set(&["sub/deep/two.yaml", "sub/one.yaml"]));
        let got = until(&mut file, |b| !b.changed.is_empty()).await;
        assert_eq!(got.changed, set(&["SUB/one.yaml"]));

        drop(file);
        assert_eq!(fx.manager.watched(), vec![(sub.clone(), true)]);
        drain(&mut whole).await;
        write(&fx.path("sub/deep/two.yaml"), "kind: Agent\nname: again\n");
        let got = until(&mut whole, |b| !b.changed.is_empty()).await;
        assert_eq!(got.changed, set(&["sub/deep/two.yaml"]));

        // The other way round: the whole directory leaves, and the file is
        // still heard, through a watch that looks no deeper than it.
        let mut file = fx.subscribe("file=SUB/one.yaml").await;
        drop(whole);
        assert_eq!(fx.manager.watched(), vec![(sub, false)]);
        tokio::time::sleep(Duration::from_millis(300)).await;
        write(&fx.path("sub/one.yaml"), "kind: Agent\nname: once more\n");
        let got = until(&mut file, |b| !b.changed.is_empty()).await;
        assert_eq!(got.changed, set(&["SUB/one.yaml"]));
    }

    /// A subscribe walks what it follows, and the walk gives the disk's
    /// spelling alone. Someone following the directory above must not take
    /// from the path map what another follows under the other spelling: its
    /// removal would then go unheard.
    #[tokio::test]
    async fn a_follower_above_leaves_the_other_spelling_its_removals() {
        let fx = Fixture::new(&["sub/gone.yaml", "sub/keep.yaml"]);
        if tells_case_apart(fx.dir.path()) {
            println!("this file system tells case apart: the test does not apply");
            return;
        }
        let mut other = fx.subscribe("dir=SUB").await;
        let _above = fx.subscribe("dir=").await;
        let both = ["SUB/gone.yaml", "SUB/keep.yaml"];
        for path in both {
            assert!(loads(&*fx.storage.read().await, path), "{}", path);
        }

        // An edit is a change, not a contract newly there.
        write(&fx.path("sub/keep.yaml"), EDITED);
        let got = until(&mut other, |b| !b.changed.is_empty()).await;
        assert_eq!(got.changed, set(&["SUB/keep.yaml"]));
        assert!(got.added.is_empty(), "{:?}", got);

        std::fs::remove_file(fx.path("sub/gone.yaml")).unwrap();
        let got = until(&mut other, |b| !b.removed.is_empty()).await;
        assert_eq!(got.removed, set(&["SUB/gone.yaml"]));

        std::fs::remove_dir_all(fx.path("sub")).unwrap();
        let got = until(&mut other, |b| !b.removed.is_empty()).await;
        assert_eq!(got.removed, set(&["SUB/keep.yaml"]));
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn a_subscription_through_a_link_is_refused_and_takes_no_watch() {
        let fx = Fixture::new(&["real/a.yaml", "b.yaml"]);
        symlink("real", fx.path("linked"));
        symlink("b.yaml", fx.path("link.yaml"));

        for (query, link) in [
            ("dir=linked", "linked"),
            ("dir=linked/deeper", "linked"),
            ("file=linked/a.yaml", "linked"),
            ("file=link.yaml", "link.yaml"),
            // The rest of the set is not watched either.
            ("file=b.yaml&dir=real&file=linked/a.yaml", "linked"),
        ] {
            let follow = FollowSet::from_query(query, NameMode::AsWritten).expect("query");
            match fx.manager.subscribe(follow).await {
                Err(Refused::Link(path)) => assert_eq!(path, link, "{}", query),
                Err(other) => panic!("{}: refused, but for: {}", query, other),
                Ok(_) => panic!("{}: taken", query),
            }
            assert!(fx.manager.watched().is_empty(), "{}", query);
            assert!(fx.manager.shared.lock().subscribers.is_empty());
        }

        // A path that is not there, or has a file on the way, is taken and
        // not watched.
        let sub = fx
            .subscribe("file=nope/x.yaml&dir=gone&dir=b.yaml&file=b.yaml/x.yaml")
            .await;
        assert!(fx.manager.watched().is_empty());
        assert_eq!(fx.manager.shared.lock().subscribers.len(), 1);
        drop(sub);
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn a_link_under_a_followed_directory_is_passed_by() {
        let fx = Fixture::new(&["sub/one.yaml", "elsewhere/in.yaml", "target.yaml"]);
        let mut sub = fx.subscribe("dir=sub").await;

        // Links that appear, to a file and to a directory, report nothing.
        // The file made beside them shows the watch is heard.
        symlink("../target.yaml", fx.path("sub/link.yaml"));
        symlink("../elsewhere", fx.path("sub/linked"));
        write(&fx.path("sub/two.yaml"), "kind: Agent\nname: two\n");
        let got = until(&mut sub, |b| b.added.contains("sub/two.yaml")).await;
        let rest = drain(&mut sub).await;
        assert_eq!(got.added, set(&["sub/two.yaml"]));
        assert!(got.changed.is_empty() && got.removed.is_empty(), "{:?}", got);
        assert!(rest.added.is_empty() && rest.removed.is_empty(), "{:?}", rest);
        assert_eq!(
            known(&*fx.storage.read().await),
            vec!["elsewhere/in.yaml", "sub/one.yaml", "sub/two.yaml", "target.yaml"]
        );

        // A link that takes a contract's place: the contract is gone.
        std::fs::remove_file(fx.path("sub/one.yaml")).unwrap();
        symlink("../target.yaml", fx.path("sub/one.yaml"));
        let got = until(&mut sub, |b| b.removed.contains("sub/one.yaml")).await;
        assert!(got.added.is_empty(), "{:?}", got);
        assert!(!loads(&*fx.storage.read().await, "sub/one.yaml"));
    }

    #[tokio::test]
    async fn removing_a_followed_directory_removes_its_contracts() {
        let fx = Fixture::new(&["sub/one.yaml", "sub/deep/two.yaml", "other.yaml"]);
        let mut sub = fx.subscribe("dir=sub").await;

        std::fs::remove_dir_all(fx.path("sub")).unwrap();
        let got = until(&mut sub, |b| b.removed.len() == 2).await;
        assert_eq!(got.removed, set(&["sub/deep/two.yaml", "sub/one.yaml"]));
        assert!(got.added.is_empty() && got.changed.is_empty(), "{:?}", got);
        assert_eq!(
            known(&*fx.storage.read().await),
            vec!["other.yaml".to_string()]
        );
    }

    #[tokio::test]
    async fn removing_a_followed_files_directory_removes_the_file() {
        let fx = Fixture::new(&["sub/one.yaml", "sub/two.yaml"]);
        let mut sub = fx.subscribe("file=sub/one.yaml").await;

        std::fs::remove_dir_all(fx.path("sub")).unwrap();
        let got = until(&mut sub, |b| b.removed.contains("sub/one.yaml")).await;
        let rest = drain(&mut sub).await;
        assert_eq!(got.removed, set(&["sub/one.yaml"]));
        assert_eq!(rest, ChangeBatch::default());
        assert!(fx.storage.read().await.list_contracts().is_empty());
    }

    #[tokio::test]
    async fn subscribing_picks_up_what_changed_while_unwatched() {
        let fx = Fixture::new(&["sub/old.yaml", "gone.yaml"]);

        // Nobody watches yet, so the path map does not see these.
        write(&fx.path("sub/new.yaml"), "kind: Agent\nname: new\n");
        write(&fx.path("lone.yaml"), "kind: Agent\nname: lone\n");
        std::fs::remove_file(fx.path("sub/old.yaml")).unwrap();
        std::fs::remove_file(fx.path("gone.yaml")).unwrap();
        assert!(!loads(&*fx.storage.read().await, "sub/new.yaml"));

        let mut sub = fx.subscribe("dir=sub&file=lone.yaml&file=gone.yaml").await;
        assert_eq!(
            known(&*fx.storage.read().await),
            vec!["lone.yaml".to_string(), "sub/new.yaml".to_string()]
        );

        // Their later removal is reported, since the map now knows them.
        std::fs::remove_file(fx.path("sub/new.yaml")).unwrap();
        std::fs::remove_file(fx.path("lone.yaml")).unwrap();
        let got = until(&mut sub, |b| b.removed.len() == 2).await;
        assert_eq!(got.removed, set(&["lone.yaml", "sub/new.yaml"]));
    }
}
