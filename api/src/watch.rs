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
//!
//! A followed path is reached as any request reaches one (the store's guard),
//! so one spelled another way on disk is refused when it is subscribed to.
//! A watched directory therefore has one name: the one the disk has for it.
//! What an event names is reached the same way, so a name the disk answers
//! to and no longer lists that way (after a rename in case alone) is not
//! there. A subscription and a batch of events are each one run of questions
//! (the store's `Asking`): a directory's listing is read once for it.

use futures_util::Stream;
use notify::{EventKind, RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{
    new_debouncer_opt, DebounceEventResult, Debouncer, RecommendedCache,
};
use promise_tracker::contract_path::{ContractPath, DirPath, NameMode};
use promise_tracker_store::{Asking, Refused, Store, There};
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
struct Root {
    /// Its path from the base directory. It has the one: a subscription
    /// reaches it under the spelling the disk has, or is refused.
    name: DirPath,
    counts: Counts,
    /// The mode the OS watch is currently registered with.
    mode: RecursiveMode,
}

/// How many subscribers hold a directory: for a followed directory
/// (`recursive`), and for a followed file in it (`flat`).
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
        if self.counts.recursive > 0 {
            RecursiveMode::Recursive
        } else {
            RecursiveMode::NonRecursive
        }
    }
}

/// A watch one subscriber holds: the directory on disk, and whether
/// recursive.
type Hold = (PathBuf, bool);

struct Subscriber {
    follow: FollowSet,
    holds: Vec<Hold>,
    tx: mpsc::UnboundedSender<ChangeBatch>,
}

struct Inner {
    debouncer: Debouncer<RecommendedWatcher, RecommendedCache>,
    /// Watched directory, where the store says it is on disk -> its watch.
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
    /// Each followed path is reached through the store first, and each
    /// directory to watch is found there. A link at one, or on the way to
    /// it, refuses the whole set, and so does a path spelled another way on
    /// disk, and a failure of the disk; no watch is taken. A followed file or
    /// directory whose directory is not there, or has a file on the way, is
    /// accepted and not watched; the rest of the set still is.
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

    fn watch(&self, follow: FollowSet, wanted: Vec<(DirPath, Hold)>) -> Subscription {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut inner = self.shared.lock();

        let mut holds = Vec::new();
        for (name, hold) in wanted {
            if self.shared.acquire(&mut inner, &name, &hold) {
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
    ///
    /// The followed files are one run of questions, asked now that the
    /// watches are in place: however many are followed in one directory, its
    /// listing is read once.
    async fn reconcile(&self, follow: &FollowSet) {
        let mut storage = self.storage.write().await;
        for dir in &follow.dirs {
            storage.forget_missing_under(dir);
            storage.scan_new_under(dir);
        }
        let mut asking = self.store.asking();
        for file in &follow.files {
            if is_reached(&mut asking, file) {
                storage.register_contract(file);
            } else {
                storage.forget_contract(file);
            }
        }
    }

    /// The watches `follow` asks for: each directory to watch, by its path
    /// from the base directory, and where the store says it is on disk.
    /// Refused when the store refuses to reach a path `follow` names: a link
    /// is there or on the way to it, it is spelled another way on disk, or
    /// the disk failed. A directory that is not there is left out, and
    /// nothing is refused for it.
    ///
    /// The whole set is one run of questions: a directory's listing is read
    /// once, however many of the followed files are in it.
    fn directories_to_watch(&self, follow: &FollowSet) -> Result<Vec<(DirPath, Hold)>, Refused> {
        let mut asking = self.store.asking();
        // A followed file is reached itself, for a link at it and for its
        // own spelling.
        for file in &follow.files {
            asking.reach(&file.as_dir())?;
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
                    let on_disk = asking.directory_on_disk(&name)?;
                    if on_disk.is_none() {
                        warn!("Not watching '{}': no directory is there", name);
                    }
                    found.insert(name.clone(), on_disk.clone());
                    on_disk
                }
            };
            if let Some(on_disk) = on_disk {
                holds.push((name, (on_disk, recursive)));
            }
        }
        Ok(holds)
    }

    /// Take one reference on the watch for the directory `name`, which is
    /// at `on_disk`: false when no watch could be taken.
    fn acquire(&self, inner: &mut Inner, name: &DirPath, (on_disk, recursive): &Hold) -> bool {
        let Inner {
            debouncer, roots, ..
        } = inner;
        let is_new = !roots.contains_key(on_disk);
        let root = roots.entry(on_disk.clone()).or_insert_with(|| Root {
            name: name.clone(),
            counts: Counts::default(),
            mode: RecursiveMode::NonRecursive,
        });
        *root.counts.of(*recursive) += 1;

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
                    *root.counts.of(*recursive) -= 1;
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
    fn release(&self, inner: &mut Inner, (on_disk, recursive): &Hold) {
        let Inner {
            debouncer, roots, ..
        } = inner;
        let Some(root) = roots.get_mut(on_disk) else {
            return;
        };
        let count = root.counts.of(*recursive);
        *count = count.saturating_sub(1);

        if !root.counts.is_held() {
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
    ///
    /// The batch is one run of questions to the store (`Asking`): what the
    /// disk named is reached as a request reaches a path, so a name the disk
    /// answers to and no longer lists that way (a rename that changed only
    /// its case, where the file system does not tell case apart) is not
    /// there under it. Each directory's listing is read once for the batch,
    /// however many of the paths are in it.
    async fn dispatch(&self, paths: Vec<PathBuf>) {
        let mut asking = self.store.asking();
        // Snapshot routing state; the lock is not held across the await below,
        // nor while the disk is asked anything.
        let (mut candidates, roots_named, subscribers) = {
            let inner = self.lock();
            let mut candidates: BTreeMap<String, bool> = BTreeMap::new();
            let mut roots_named: BTreeSet<DirPath> = BTreeSet::new();
            for path in &paths {
                for (on_disk, root) in &inner.roots {
                    let Ok(rest) = path.strip_prefix(on_disk) else {
                        continue;
                    };
                    let Some(rest) = relative_str(rest) else {
                        continue;
                    };
                    let depth = rest.split('/').filter(|s| !s.is_empty()).count();
                    // An event on a watched directory itself: looked at
                    // below.
                    if depth == 0 {
                        roots_named.insert(root.name.clone());
                        continue;
                    }
                    let recursive = root.counts.recursive > 0;
                    if !recursive && depth != 1 {
                        continue;
                    }
                    let relative = if root.name.is_root() {
                        rest
                    } else {
                        format!("{}/{}", root.name, rest)
                    };
                    *candidates.entry(relative).or_default() |= recursive;
                }
            }
            let subscribers: Vec<_> = inner
                .subscribers
                .values()
                .map(|sub| (sub.follow.clone(), sub.tx.clone()))
                .collect();
            (candidates, roots_named, subscribers)
        };

        // An event on a watched directory itself matters only when the
        // directory is gone, is a real directory no more, or is no longer
        // spelled as it was followed. Removing a tree can arrive as just that
        // one event (macOS collapses the children into it), so sweep
        // everything under it, whatever the watch's mode: a followed file's
        // parent going takes the file with it.
        for name in roots_named {
            if !matches!(asking.reach(&name), Ok(There::Directory)) {
                *candidates.entry(name.to_string()).or_default() = true;
            }
        }

        if candidates.is_empty() {
            return;
        }

        let observed = {
            let mut storage = self.storage.write().await;
            let mut observed: BTreeMap<ContractPath, Observed> = BTreeMap::new();
            for (relative, recursive) in &candidates {
                for (path, seen) in observe(&mut storage, &mut asking, relative, *recursive) {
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

/// Whether a file is reached at `file`: every segment of the path spelled as
/// its directory lists it, and no link at it or on the way. Any refusal is
/// "not there under that name". Nothing is read, so a contract that is not
/// text is there.
fn is_reached(asking: &mut Asking<'_>, file: &ContractPath) -> bool {
    matches!(asking.reach(&file.as_dir()), Ok(There::File))
}

/// Bring the path map in line with what is on disk at `relative`, and report
/// the contract paths affected. A directory under a recursive watch is
/// rescanned when present (new contracts) or swept from the map when gone.
///
/// `relative` is what the watcher saw, so the store is asked first what a
/// walk would say of it. A link there, or a name the rule refuses, is passed
/// by with the walk's warning. A refused name is then left alone, and a link
/// is as if nothing were there: the store gives nothing at it or below it.
///
/// What is there is asked of `asking`, the batch's run of questions, as a
/// request asks: the disk may name a path it no longer lists that way (after
/// a rename that changed only the case, it names the old spelling). Such a
/// path is not there: a contract known under it is removed, one not known is
/// nothing, and a directory is swept. The new spelling is taken when the
/// disk names it, and not before: nothing is put in a name's place.
fn observe(
    storage: &mut Storage,
    asking: &mut Asking<'_>,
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
        let exists = is_reached(asking, &file);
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

    let is_there = matches!(asking.reach(&dir), Ok(There::Directory));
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
            Fixture::in_mode(files, NameMode::AsWritten)
        }

        /// The same, with names taken in `mode`.
        fn in_mode(files: &[&str], mode: NameMode) -> Self {
            let dir = tempfile::tempdir().expect("temp dir");
            for file in files {
                write(&dir.path().join(file), "kind: Agent\nname: a\n");
            }
            let storage = Storage::new(dir.path(), mode).expect("storage");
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

        /// The follow set `query` asks for, in the mode of the fixture.
        fn follow(&self, query: &str) -> FollowSet {
            FollowSet::from_query(query, self.manager.shared.store.name_mode()).expect("query")
        }

        async fn subscribe(&self, query: &str) -> Subscription {
            let sub = self
                .manager
                .subscribe(self.follow(query))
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
        storage
            .load_contract(&mut storage.store().asking(), &path)
            .is_ok()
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

    /// One path seen, as a batch of its own.
    fn observe_alone(
        storage: &mut Storage,
        relative: &str,
        recursive: bool,
    ) -> Vec<(ContractPath, Observed)> {
        let store = storage.store().clone();
        observe(storage, &mut store.asking(), relative, recursive)
    }

    /// What the watcher saw is asked the rule before anything is done with it.
    #[test]
    fn a_name_the_rule_refuses_is_passed_by_when_it_is_seen() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut storage = Storage::new(dir.path(), NameMode::AsWritten).expect("storage");
        for file in ["a b.yaml", "my docs/in.yaml", ".git/in.yaml", "sub/ok.yaml"] {
            write(&dir.path().join(file), "kind: Agent\nname: a\n");
        }

        for seen in ["a b.yaml", "my docs", "my docs/in.yaml", ".git", ".git/in.yaml"] {
            assert!(
                observe_alone(&mut storage, seen, true).is_empty(),
                "{}",
                seen
            );
        }
        assert!(known(&storage).is_empty());

        let observed = observe_alone(&mut storage, "sub", true);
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
        let mut storage = Storage::new(dir.path(), NameMode::AsWritten).expect("storage");
        let removed = |observed: Vec<(ContractPath, Observed)>| -> Vec<String> {
            let gone = |seen: &Observed| !seen.exists && seen.was_known;
            assert!(observed.iter().all(|(_, seen)| gone(seen)), "{:?}", observed);
            observed.iter().map(|(path, _)| path.to_string()).collect()
        };

        // New links, to a file and to a directory: nothing is taken.
        symlink("real/in.yaml", dir.path().join("new.yaml"));
        symlink("real", dir.path().join("linked"));
        for seen in ["new.yaml", "linked", "linked/in.yaml"] {
            assert!(
                observe_alone(&mut storage, seen, true).is_empty(),
                "{}",
                seen
            );
        }

        // A known contract, and a known directory, that a link took the
        // place of: what was there is gone.
        std::fs::remove_file(dir.path().join("a.yaml")).unwrap();
        symlink("real/in.yaml", dir.path().join("a.yaml"));
        std::fs::remove_dir_all(dir.path().join("sub")).unwrap();
        symlink("real", dir.path().join("sub"));
        let seen = observe_alone(&mut storage, "a.yaml", false);
        assert_eq!(removed(seen), ["a.yaml"]);
        let seen = observe_alone(&mut storage, "sub", true);
        assert_eq!(removed(seen), ["sub/b.yaml"]);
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

    /// The guard, at subscribe: where the file system does not tell case
    /// apart, a file or a directory followed under another spelling than the
    /// disk's is refused, and no watch is taken for any of the set. So a
    /// watched directory has one name.
    #[tokio::test]
    async fn a_subscription_under_another_spelling_is_refused_and_takes_no_watch() {
        let fx = Fixture::new(&["sub/one.yaml", "sub/deep/two.yaml", "b.yaml"]);
        if tells_case_apart(fx.dir.path()) {
            println!("this file system tells case apart: the test does not apply");
            return;
        }
        for (query, sentence) in [
            ("dir=SUB", "'SUB' is spelled 'sub' on disk"),
            ("dir=sub/Deep", "'sub/Deep' is spelled 'sub/deep' on disk"),
            (
                "file=SUB/one.yaml",
                "'SUB/one.yaml' is spelled 'sub/one.yaml' on disk",
            ),
            (
                "file=sub/One.yaml",
                "'sub/One.yaml' is spelled 'sub/one.yaml' on disk",
            ),
            // A path with nothing at its end, through another spelling.
            (
                "file=SUB/new.yaml",
                "'SUB/new.yaml' is spelled 'sub/new.yaml' on disk",
            ),
            // The rest of the set is not watched either.
            (
                "file=b.yaml&dir=sub&dir=SUB",
                "'SUB' is spelled 'sub' on disk",
            ),
        ] {
            match fx.manager.subscribe(fx.follow(query)).await {
                Err(refused @ Refused::Spelling { .. }) => {
                    assert_eq!(refused.to_string(), sentence, "{}", query)
                }
                Err(other) => panic!("{}: refused, but for: {}", query, other),
                Ok(_) => panic!("{}: taken", query),
            }
            assert!(fx.manager.watched().is_empty(), "{}", query);
            assert!(fx.manager.shared.lock().subscribers.is_empty());
        }
        // Nothing was adopted under another spelling.
        assert_eq!(
            known(&*fx.storage.read().await),
            vec!["b.yaml", "sub/deep/two.yaml", "sub/one.yaml"]
        );

        // As the disk spells it, the directory is followed, under its one
        // name.
        let mut whole = fx.subscribe("dir=sub").await;
        let mut file = fx.subscribe("file=sub/one.yaml").await;
        assert_eq!(fx.manager.watched(), vec![(fx.base().join("sub"), true)]);
        write(&fx.path("sub/one.yaml"), EDITED);
        write(&fx.path("sub/deep/two.yaml"), EDITED);
        let got = until(&mut whole, |b| b.changed.len() == 2).await;
        assert_eq!(got.changed, set(&["sub/deep/two.yaml", "sub/one.yaml"]));
        let got = until(&mut file, |b| !b.changed.is_empty()).await;
        assert_eq!(got.changed, set(&["sub/one.yaml"]));
    }

    /// In lowercase mode a file or a directory with a capital in its name is
    /// not followed: it cannot be asked for, and a change at it or below it
    /// reaches no follower of the directory above. On any file system.
    #[tokio::test]
    async fn in_lowercase_mode_a_capital_on_disk_is_not_followed() {
        let files = ["Caps/a.yaml", "Upper.yaml", "low/b.yaml", "low/Deep/c.yaml"];
        let fx = Fixture::in_mode(&files, NameMode::Lowercase);
        assert_eq!(known(&*fx.storage.read().await), vec!["low/b.yaml"]);

        let capital = "has a capital letter, and this server takes lowercase names";
        for (query, path) in [
            ("dir=Caps", "Caps"),
            ("file=Caps/a.yaml", "Caps/a.yaml"),
            ("file=Upper.yaml", "Upper.yaml"),
            ("dir=low/Deep", "low/Deep"),
        ] {
            let refused = FollowSet::from_query(query, NameMode::Lowercase).unwrap_err();
            assert_eq!(refused.to_string(), format!("'{}' {}", path, capital));
        }

        let mut sub = fx.subscribe("dir=").await;
        write(&fx.path("Caps/a.yaml"), EDITED);
        write(&fx.path("Caps/new.yaml"), EDITED);
        write(&fx.path("Upper.yaml"), EDITED);
        write(&fx.path("low/Deep/c.yaml"), EDITED);
        write(&fx.path("New.yaml"), EDITED);
        // The file edited beside them shows the watch is heard.
        write(&fx.path("low/b.yaml"), EDITED);
        // The one write may be heard more than once: what is asserted is
        // that nothing else is heard, and nothing added or removed.
        let got = heard(&mut sub, |b| b.changed.contains("low/b.yaml")).await;
        assert_eq!(got.changed, set(&["low/b.yaml"]));
        assert!(got.added.is_empty() && got.removed.is_empty(), "{:?}", got);
        assert_eq!(known(&*fx.storage.read().await), vec!["low/b.yaml"]);

        // A directory with a capital that goes away takes nothing with it.
        std::fs::remove_dir_all(fx.path("Caps")).unwrap();
        std::fs::remove_file(fx.path("low/b.yaml")).unwrap();
        let got = heard(&mut sub, |b| !b.removed.is_empty()).await;
        assert_eq!(got.removed, set(&["low/b.yaml"]));
        assert!(got.added.is_empty(), "{:?}", got);
        assert!(got.changed.is_subset(&set(&["low/b.yaml"])), "{:?}", got);
    }

    /// The whole of what a subscriber hears: until `done` holds, and then
    /// whatever follows within QUIET.
    async fn heard(sub: &mut Subscription, done: impl Fn(&ChangeBatch) -> bool) -> ChangeBatch {
        let mut all = until(sub, done).await;
        let rest = drain(sub).await;
        all.added.extend(rest.added);
        all.changed.extend(rest.changed);
        all.removed.extend(rest.removed);
        all
    }

    /// The path map holds no spelling the disk does not have: every contract
    /// in it is one a request reaches.
    async fn assert_the_map_is_spelled_as_the_disk(fx: &Fixture) {
        let storage = fx.storage.read().await;
        for contract in storage.list_contracts() {
            let reached = storage.store().reach(&contract.as_dir());
            assert!(
                matches!(reached, Ok(There::File)),
                "{}: {:?}",
                contract,
                reached
            );
        }
    }

    /// Nothing `batch` says was added or changed is under `old`, a spelling
    /// the disk no longer has.
    fn assert_nothing_new_under(batch: &ChangeBatch, old: &str) {
        let new = batch.added.iter().chain(&batch.changed);
        let under: Vec<&String> = new.filter(|path| path.starts_with(old)).collect();
        assert!(under.is_empty(), "under '{}': {:?}", old, batch);
    }

    /// `mv ok.yaml OK.yaml`, where the file system does not tell case apart:
    /// the disk still answers to `ok.yaml`, and no longer lists it. Whoever
    /// follows it hears that it was removed, and never that it changed. The
    /// new spelling is heard of only when the disk names it.
    async fn a_file_renamed_in_case_alone_is_removed(mode: NameMode) {
        let fx = Fixture::in_mode(&["ok.yaml", "other.yaml"], mode);
        if tells_case_apart(fx.dir.path()) {
            println!("this file system tells case apart: the test does not apply");
            return;
        }
        let mut whole = fx.subscribe("dir=").await;
        let mut file = fx.subscribe("file=ok.yaml").await;

        std::fs::rename(fx.path("ok.yaml"), fx.path("OK.yaml")).unwrap();
        let to_whole = heard(&mut whole, |b| b.removed.contains("ok.yaml")).await;
        let to_file = heard(&mut file, |b| b.removed.contains("ok.yaml")).await;

        assert_eq!(to_file.removed, set(&["ok.yaml"]));
        assert!(
            to_file.added.is_empty() && to_file.changed.is_empty(),
            "{:?}",
            to_file
        );
        assert_eq!(to_whole.removed, set(&["ok.yaml"]));
        assert!(to_whole.changed.is_empty(), "{:?}", to_whole);
        // In lowercase mode the new name is passed by. As written, it is
        // added when the disk names it, and that is not made up here.
        let renamed = match mode {
            NameMode::Lowercase => set(&[]),
            NameMode::AsWritten => set(&["OK.yaml"]),
        };
        assert!(to_whole.added.is_subset(&renamed), "{:?}", to_whole);
        println!(
            "{}: after the rename, added: {:?}",
            mode.as_str(),
            to_whole.added
        );

        let mut expected: Vec<String> = to_whole.added.iter().cloned().collect();
        expected.push("other.yaml".to_string());
        assert_eq!(known(&*fx.storage.read().await), expected);
        assert_the_map_is_spelled_as_the_disk(&fx).await;
        assert!(!loads(&*fx.storage.read().await, "ok.yaml"));

        // A later write to it is not heard under the old spelling either.
        write(&fx.path("OK.yaml"), EDITED);
        write(&fx.path("other.yaml"), EDITED);
        for sub in [&mut whole, &mut file] {
            let got = drain(sub).await;
            assert_nothing_new_under(&got, "ok.yaml");
            assert!(got.removed.is_empty(), "{:?}", got);
        }
        assert_the_map_is_spelled_as_the_disk(&fx).await;
    }

    #[tokio::test]
    async fn a_file_renamed_in_case_alone_is_removed_as_written() {
        a_file_renamed_in_case_alone_is_removed(NameMode::AsWritten).await;
    }

    #[tokio::test]
    async fn a_file_renamed_in_case_alone_is_removed_in_lowercase_mode() {
        a_file_renamed_in_case_alone_is_removed(NameMode::Lowercase).await;
    }

    /// `mv low Low`: every contract known under `low/` is removed, for
    /// whoever follows the directory above it, the directory itself, or a
    /// file in it.
    #[tokio::test]
    async fn a_directory_renamed_in_case_alone_takes_its_contracts_with_it() {
        let fx = Fixture::new(&["low/b.yaml", "low/c.yaml", "other.yaml"]);
        if tells_case_apart(fx.dir.path()) {
            println!("this file system tells case apart: the test does not apply");
            return;
        }
        let both = set(&["low/b.yaml", "low/c.yaml"]);
        let mut whole = fx.subscribe("dir=").await;
        let mut under = fx.subscribe("dir=low").await;
        let mut file = fx.subscribe("file=low/b.yaml").await;

        std::fs::rename(fx.path("low"), fx.path("Low")).unwrap();
        let to_whole = heard(&mut whole, |b| b.removed.is_superset(&both)).await;
        let to_under = heard(&mut under, |b| b.removed.is_superset(&both)).await;
        let to_file = heard(&mut file, |b| b.removed.contains("low/b.yaml")).await;

        assert_eq!(to_whole.removed, both);
        assert_eq!(to_under.removed, both);
        assert_eq!(to_file.removed, set(&["low/b.yaml"]));
        for got in [&to_whole, &to_under, &to_file] {
            assert_nothing_new_under(got, "low/");
        }
        // The new spelling, when the disk names it, is under the base
        // directory alone.
        assert!(to_under.added.is_empty() && to_file.added.is_empty());
        assert!(
            to_whole
                .added
                .is_subset(&set(&["Low/b.yaml", "Low/c.yaml"])),
            "{:?}",
            to_whole
        );
        println!("after the rename, added: {:?}", to_whole.added);
        assert_the_map_is_spelled_as_the_disk(&fx).await;
        let known = known(&*fx.storage.read().await);
        assert!(
            !known.iter().any(|path| path.starts_with("low/")),
            "{:?}",
            known
        );
    }

    /// The same with nobody following the directory above: the watch is on
    /// the renamed directory itself.
    #[tokio::test]
    async fn a_followed_files_directory_renamed_in_case_alone_takes_the_file() {
        let fx = Fixture::new(&["low/b.yaml", "low/c.yaml"]);
        if tells_case_apart(fx.dir.path()) {
            println!("this file system tells case apart: the test does not apply");
            return;
        }
        let mut file = fx.subscribe("file=low/b.yaml").await;
        std::fs::rename(fx.path("low"), fx.path("Low")).unwrap();
        let got = heard(&mut file, |b| b.removed.contains("low/b.yaml")).await;
        assert_eq!(got.removed, set(&["low/b.yaml"]));
        assert!(got.added.is_empty() && got.changed.is_empty(), "{:?}", got);
        assert_the_map_is_spelled_as_the_disk(&fx).await;
    }

    /// A file made in a directory after it was renamed in case alone is
    /// never reported under the old spelling.
    #[tokio::test]
    async fn a_new_file_in_a_renamed_directory_is_not_under_the_old_spelling() {
        let fx = Fixture::new(&["sub/a.yaml"]);
        if tells_case_apart(fx.dir.path()) {
            println!("this file system tells case apart: the test does not apply");
            return;
        }
        let mut whole = fx.subscribe("dir=").await;
        let mut under = fx.subscribe("dir=sub").await;

        std::fs::rename(fx.path("sub"), fx.path("Sub")).unwrap();
        let to_whole = heard(&mut whole, |b| b.removed.contains("sub/a.yaml")).await;
        let to_under = heard(&mut under, |b| b.removed.contains("sub/a.yaml")).await;
        assert_nothing_new_under(&to_whole, "sub/");
        assert_nothing_new_under(&to_under, "sub/");

        write(&fx.path("Sub/new.yaml"), EDITED);
        // A file made beside it shows the watch is heard.
        write(&fx.path("beside.yaml"), EDITED);
        let to_whole = heard(&mut whole, |b| b.added.contains("beside.yaml")).await;
        let to_under = drain(&mut under).await;
        assert_nothing_new_under(&to_whole, "sub/");
        assert!(to_whole.removed.is_empty(), "{:?}", to_whole);
        assert_eq!(to_under, ChangeBatch::default());
        println!("after the new file, added: {:?}", to_whole.added);

        assert_the_map_is_spelled_as_the_disk(&fx).await;
        let known = known(&*fx.storage.read().await);
        assert!(
            !known.iter().any(|path| path.starts_with("sub/")),
            "{:?}",
            known
        );
        assert!(known.contains(&"beside.yaml".to_string()), "{:?}", known);
    }

    /// What `dispatch` does with a batch, without the operating system: the
    /// paths a rename in case alone may name, old spelling and new, asked of
    /// one run of questions.
    #[test]
    fn a_path_seen_under_a_spelling_the_disk_no_longer_lists_is_not_there() {
        let dir = tempfile::tempdir().expect("temp dir");
        for file in ["ok.yaml", "low/b.yaml", "low/c.yaml", "sub/a.yaml"] {
            write(&dir.path().join(file), "kind: Agent\nname: a\n");
        }
        if tells_case_apart(dir.path()) {
            println!("this file system tells case apart: the test does not apply");
            return;
        }
        let paths = |observed: &[(ContractPath, Observed)], exists: bool, was_known: bool| {
            let is_so = |seen: &Observed| seen.exists == exists && seen.was_known == was_known;
            assert!(
                observed.iter().all(|(_, seen)| is_so(seen)),
                "{:?}",
                observed
            );
            let paths: Vec<String> = observed.iter().map(|(path, _)| path.to_string()).collect();
            paths
        };
        for mode in [NameMode::AsWritten, NameMode::Lowercase] {
            let mut storage = Storage::new(dir.path(), mode).expect("storage");
            for (from, to) in [("ok.yaml", "OK.yaml"), ("low", "Low"), ("sub", "Sub")] {
                std::fs::rename(dir.path().join(from), dir.path().join(to)).unwrap();
            }
            write(&dir.path().join("Sub/new.yaml"), EDITED);

            let store = storage.store().clone();
            let mut asking = store.asking();
            let mut see = |relative: &str, recursive: bool| {
                observe(&mut storage, &mut asking, relative, recursive)
            };
            // The old spellings: what was known is removed, and what was not
            // is nothing.
            assert_eq!(paths(&see("ok.yaml", false), false, true), ["ok.yaml"]);
            assert_eq!(
                paths(&see("low", true), false, true),
                ["low/b.yaml", "low/c.yaml"]
            );
            assert!(see("sub/new.yaml", true).is_empty());
            assert_eq!(paths(&see("sub/a.yaml", true), false, true), ["sub/a.yaml"]);
            assert!(see("sub", true).is_empty());
            // The new ones: taken as written, passed by in lowercase mode.
            let renamed = paths(&see("OK.yaml", true), true, false);
            let moved = paths(&see("Sub", true), true, false);
            match mode {
                NameMode::AsWritten => {
                    assert_eq!(renamed, ["OK.yaml"]);
                    assert_eq!(moved, ["Sub/a.yaml", "Sub/new.yaml"]);
                }
                NameMode::Lowercase => {
                    assert!(renamed.is_empty() && moved.is_empty());
                    assert!(known(&storage).is_empty());
                }
            }

            // Back as it was, for the next mode.
            std::fs::remove_file(dir.path().join("Sub/new.yaml")).unwrap();
            for (from, to) in [("OK.yaml", "ok.yaml"), ("Low", "low"), ("Sub", "sub")] {
                std::fs::rename(dir.path().join(from), dir.path().join(to)).unwrap();
            }
        }
    }

    /// A batch of many events in one directory reads that directory's
    /// listing once.
    #[test]
    fn a_batch_reads_a_directorys_listing_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let names: Vec<String> = (0..200).map(|i| format!("d/{:03}.yaml", i)).collect();
        for name in &names {
            write(&dir.path().join(name), "kind: Agent\nname: a\n");
        }
        let mut storage = Storage::new(dir.path(), NameMode::AsWritten).expect("storage");
        for name in &names[100..] {
            std::fs::remove_file(dir.path().join(name)).unwrap();
        }
        write(&dir.path().join("d/new.yaml"), EDITED);
        write(&dir.path().join("d/deep/in.yaml"), EDITED);

        let store = storage.store().clone();
        let mut asking = store.asking();
        let mut seen = 0;
        for name in names
            .iter()
            .map(String::as_str)
            .chain(["d/new.yaml", "d/deep"])
        {
            seen += observe(&mut storage, &mut asking, name, true).len();
        }
        assert_eq!(seen, 202);
        // The base directory's, for `d`, and `d`'s, for all that is in it.
        // (A scan of `d/deep` lists it for itself: that is the walk, not the
        // guard.)
        assert_eq!(asking.listings_read(), 2);
        assert_eq!(known(&storage).len(), 102);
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
