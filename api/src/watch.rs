//! Watching followed contract files and directories, for `GET /events`.
//!
//! Each `/events` connection subscribes with a [`FollowSet`]. The
//! [`WatchManager`] turns that into OS watches - the parent directory
//! (non-recursive) of a followed file, the directory itself (recursive) for a
//! followed directory - shared and reference-counted across subscribers. One
//! debounced watcher feeds a dispatch task that compares the disk with what
//! the watcher remembers and hands each subscriber a [`ChangeBatch`] filtered
//! to its set.
//!
//! **The watcher remembers what it watches**
//! (`docs/design/contract-store.md`, "Who remembers what was there"). The
//! store keeps nothing between questions, and the disk cannot say which
//! contracts were under a directory that has just gone. So each watched
//! directory ([`Root`]) holds the contract paths last seen under its watch:
//! those directly in the one directory for a watch that is not recursive,
//! every one under it for a recursive one. They are taken from the disk
//! after the watch is registered, brought up to date by each batch, and
//! dropped with the watch. Where the disk fails at a path, what is there is
//! not known: what is remembered there stays, and nothing is reported. The
//! watch marks it as what may have changed unseen, and the next look that
//! finds it there reports it as changed.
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
//!
//! Two locks. `Shared::inner` (a plain mutex) guards the watches, what they
//! remember and the subscribers; it is never held while the watcher asks the
//! store anything, or across an `.await`. (Registering an OS watch is done
//! under it, and there the debouncer may walk the watched tree for its
//! file-id cache, as on a Mac.) `Shared::turn` (an async mutex) makes
//! taking what a watch remembers and applying a batch take turns: a
//! subscription holds it from registering its watches until what they
//! remember is stored, and a batch from its first question of the disk until
//! what it found is applied. A subscription that is dropped takes only the
//! first.

use futures_util::Stream;
use notify::{EventKind, RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{
    new_debouncer_opt, DebounceEventResult, DebouncedEvent, Debouncer, RecommendedCache,
};
use promise_tracker::contract_path::{ContractPath, DirPath, NameMode};
use promise_tracker_store::{Asking, EntryType, Found, Refused, Store, There};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::warn;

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
        let refused = |reason| BadQuery::Refused(Refused::from(reason));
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Observed {
    exists: bool,
    /// Whether a watch that covers it remembered it before this batch.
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
    /// The contract paths last seen under this watch: those directly in the
    /// directory while only followed files hold it, and every one under it
    /// while a followed directory does (`covers`). Taken from the disk after
    /// the watch was registered, brought up to date by each batch, and
    /// dropped with the root.
    seen: BTreeSet<ContractPath>,
    /// Those of `seen` that may have changed unseen: the disk failed where
    /// an event was to be looked into. Each is reported as changed by the
    /// next look that finds it there, and is then no longer in here.
    unsure: BTreeSet<ContractPath>,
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
    /// Whether a followed directory holds this watch: it then covers the
    /// whole tree below the directory, and otherwise the one directory.
    fn is_recursive(&self) -> bool {
        self.counts.recursive > 0
    }

    fn wanted_mode(&self) -> RecursiveMode {
        if self.is_recursive() {
            RecursiveMode::Recursive
        } else {
            RecursiveMode::NonRecursive
        }
    }

    /// How far this watch looks into its own directory.
    fn looks_into(&self) -> LookInto {
        if self.is_recursive() {
            LookInto::Tree
        } else {
            LookInto::Directory
        }
    }

    /// Whether `path` is one this watch remembers when it is there: directly
    /// in the directory, or anywhere under it for a recursive watch.
    fn covers(&self, path: &ContractPath) -> bool {
        if self.is_recursive() {
            self.name.is_above(path)
        } else {
            path.dir() == self.name
        }
    }

    /// Forget what a watch that is recursive no more does not cover: all but
    /// the contracts directly in the directory.
    fn forget_what_is_not_covered(&mut self) {
        let Root {
            name, seen, unsure, ..
        } = self;
        seen.retain(|path| path.dir() == *name);
        unsure.retain(|path| path.dir() == *name);
    }

    /// Forget one contract. Whether it was remembered.
    fn forget(&mut self, path: &ContractPath) -> bool {
        self.unsure.remove(path);
        self.seen.remove(path)
    }

    /// The disk failed at `path`, or in it: what is remembered at it and
    /// under it may have changed unseen.
    fn mark_unsure(&mut self, path: &DirPath) {
        let at = path.as_contract().ok().filter(|at| self.seen.contains(at));
        self.unsure.extend(at);
        self.unsure.extend(remembered_under(&self.seen, path));
    }
}

/// A watch one subscriber holds: the directory on disk, and whether
/// recursive.
type Hold = (PathBuf, bool);

/// What taking a hold left to learn from the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Taken {
    /// Nothing: the watch was there and covers no more than it did.
    Shared,
    /// Everything it covers: the watch is new.
    New,
    /// The tree below its directory: the watch covered the one directory,
    /// and now covers the tree.
    Widened,
}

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
    /// Asked what is on disk. It has no lock and needs none.
    store: Store,
    /// The watches, what each remembers, and the subscribers. Never held
    /// while the store is asked anything, or across an `.await`.
    inner: Mutex<Inner>,
    /// Whose turn it is to bring what the watches remember in line with the
    /// disk: one subscription, from registering its watches until what they
    /// remember is taken and stored, or one batch of events, from its first
    /// question of the disk until what it found is applied. So the two never
    /// overlap, and what was read from the disk before an event was handled
    /// is never stored after it. Dropping a subscription does not take it.
    turn: tokio::sync::Mutex<()>,
}

/// What one debounced batch from the operating system says.
#[derive(Debug, Default, PartialEq, Eq)]
struct Heard {
    /// The paths its events named.
    paths: Vec<PathBuf>,
    /// Whether it says events were lost (`notify`'s `Rescan` flag): what was
    /// heard can no longer be taken for all that happened, under any watch.
    lost: bool,
}

impl Heard {
    /// What a batch of the debouncer's events says: the paths they name,
    /// and whether one of them says events were lost. Nothing else of an
    /// event is kept: what happened at a path is asked of the disk.
    fn from_events(events: Vec<DebouncedEvent>) -> Heard {
        let mut heard = Heard::default();
        for event in events {
            let event = event.event;
            // The operating system lost events (`Flag::Rescan`). Where is
            // not kept. FSEvents names a directory and inotify names none,
            // but the debouncer holds one such event for a batch and gives
            // only the last: two directories that lose events together come
            // as one event that names one of them. So it says no more than
            // that events were lost, and every watch is looked at again.
            if event.need_rescan() {
                heard.lost = true;
                continue;
            }
            // Reads (inotify open/close) say nothing about content.
            if !matches!(event.kind, EventKind::Access(_)) {
                heard.paths.extend(event.paths);
            }
        }
        heard
    }
}

/// How far the watcher looks into a directory it heard of, when one is
/// there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum LookInto {
    /// Not at all: a directory in a directory watched for its files.
    #[default]
    Nothing,
    /// The contracts directly in it: the directory of a watch that is not
    /// recursive.
    Directory,
    /// Every contract under it: a directory under a recursive watch.
    Tree,
}

/// How one path a batch names is to be looked at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Look {
    into: LookInto,
    /// An event named the path itself, and not only a directory above it: if
    /// the disk fails there, what is there may have changed unseen.
    is_named: bool,
    /// Events were lost: a contract that is still there may have changed
    /// unseen, and is reported as changed.
    lost: bool,
}

/// Shared, reference-counted file watching for every `/events` client.
#[derive(Clone)]
pub struct WatchManager {
    shared: Arc<Shared>,
}

impl WatchManager {
    /// Start the (idle) watcher and its dispatch task, over `store`. Must be
    /// called inside a Tokio runtime.
    pub fn new(store: Store) -> anyhow::Result<Self> {
        let (tx, mut rx) = mpsc::unbounded_channel::<Heard>();

        let handler = move |result: DebounceEventResult| {
            match result {
                Ok(events) => {
                    let heard = Heard::from_events(events);
                    if !heard.paths.is_empty() || heard.lost {
                        let _ = tx.send(heard);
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
            store,
            inner: Mutex::new(Inner {
                debouncer,
                roots: HashMap::new(),
                subscribers: HashMap::new(),
                next_id: 0,
            }),
            turn: tokio::sync::Mutex::new(()),
        });

        // The task holds only a weak reference; dropping the last manager
        // drops the debouncer, which closes the channel and ends the task.
        let weak = Arc::downgrade(&shared);
        tokio::spawn(async move {
            while let Some(heard) = rx.recv().await {
                let Some(shared) = weak.upgrade() else {
                    break;
                };
                shared.hear(heard).await;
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
    /// Then, in one turn (`Shared::turn`): the watches are registered, and
    /// after that each new one takes from the disk what it remembers, so that
    /// nothing falls between the two. A watch that was there already is up
    /// to date and takes nothing, but for one that covered a directory and
    /// now covers the tree below it: it takes the rest of the tree. No batch
    /// of events is applied meanwhile.
    pub async fn subscribe(&self, follow: FollowSet) -> Result<Subscription, Refused> {
        let wanted = self.shared.directories_to_watch(&follow)?;
        let _turn = self.shared.turn.lock().await;
        let (subscription, to_take) = self.watch(follow, wanted);
        self.shared.take(to_take);
        Ok(subscription)
    }

    /// Register the watches and the subscriber. Beside the subscription,
    /// each watch that has something to take from the disk, by where it is:
    /// true for a new one, false for one that only came to cover more.
    fn watch(
        &self,
        follow: FollowSet,
        wanted: Vec<(DirPath, Hold)>,
    ) -> (Subscription, BTreeMap<PathBuf, bool>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut inner = self.shared.lock();

        let mut holds = Vec::new();
        let mut to_take: BTreeMap<PathBuf, bool> = BTreeMap::new();
        for (name, hold) in wanted {
            let Some(taken) = self.shared.acquire(&mut inner, &name, &hold) else {
                continue;
            };
            if taken != Taken::Shared {
                *to_take.entry(hold.0.clone()).or_default() |= taken == Taken::New;
            }
            holds.push(hold);
        }

        let id = inner.next_id;
        inner.next_id += 1;
        inner.subscribers.insert(id, Subscriber { follow, holds, tx });

        let subscription = Subscription {
            id,
            shared: self.shared.clone(),
            rx,
        };
        (subscription, to_take)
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
    /// at `on_disk`: `None` when no watch could be taken, and otherwise what
    /// the watch has yet to take from the disk.
    fn acquire(
        &self,
        inner: &mut Inner,
        name: &DirPath,
        (on_disk, recursive): &Hold,
    ) -> Option<Taken> {
        let Inner {
            debouncer, roots, ..
        } = inner;
        let is_new = !roots.contains_key(on_disk);
        let root = roots.entry(on_disk.clone()).or_insert_with(|| Root {
            name: name.clone(),
            counts: Counts::default(),
            mode: RecursiveMode::NonRecursive,
            seen: BTreeSet::new(),
            unsure: BTreeSet::new(),
        });
        let was_recursive = root.is_recursive();
        *root.counts.of(*recursive) += 1;

        let wanted = root.wanted_mode();
        if is_new {
            if let Err(e) = debouncer.watch(on_disk, wanted) {
                warn!("Failed to watch {:?}: {}", on_disk, e);
                roots.remove(on_disk);
                return None;
            }
            root.mode = wanted;
            return Some(Taken::New);
        }
        if wanted != root.mode {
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
                    return None;
                }
            }
        }

        Some(if root.is_recursive() && !was_recursive {
            Taken::Widened
        } else {
            Taken::Shared
        })
    }

    /// Give back one reference taken by `acquire`. The last one drops the
    /// watch and what it remembers. The last of a followed directory, with
    /// followed files still holding it, leaves it the one directory's.
    fn release(&self, inner: &mut Inner, (on_disk, recursive): &Hold) {
        let Inner {
            debouncer, roots, ..
        } = inner;
        let Some(root) = roots.get_mut(on_disk) else {
            return;
        };
        let was_recursive = root.is_recursive();
        let count = root.counts.of(*recursive);
        *count = count.saturating_sub(1);

        if !root.counts.is_held() {
            roots.remove(on_disk);
            let _ = unwatch(debouncer, on_disk);
            return;
        }
        if was_recursive && !root.is_recursive() {
            root.forget_what_is_not_covered();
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

    /// Take from the disk what the watches in `to_take` remember, and store
    /// it: all a new watch covers (true), or the tree below the directory
    /// for one that covered the directory alone until now (false). Called
    /// with the turn held, after the watches are registered.
    ///
    /// A new watch starts from the disk and from nothing else. One that was
    /// there keeps what it remembers of its own directory, which the batches
    /// have kept up to date and a batch still to come may be about.
    ///
    /// A walk or a listing the disk fails leaves the watch as it is, with a
    /// warning.
    fn take(&self, to_take: BTreeMap<PathBuf, bool>) {
        // Which directories, and how far: read from the watches as they are
        // now, with all of this subscription's holds on them.
        let wanted: Vec<(PathBuf, DirPath, LookInto, bool)> = {
            let inner = self.lock();
            let wanted = to_take.into_iter().filter_map(|(on_disk, is_new)| {
                let root = inner.roots.get(&on_disk)?;
                Some((on_disk, root.name.clone(), root.looks_into(), is_new))
            });
            wanted.collect()
        };

        // The disk, with no lock on `inner`.
        let mut asking = self.store.asking();
        let mut found = Vec::new();
        for (on_disk, name, into, is_new) in wanted {
            if let Some(contracts) = contracts_in(&self.store, &mut asking, &name, into) {
                found.push((on_disk, contracts, is_new));
            }
        }

        let mut inner = self.lock();
        for (on_disk, contracts, is_new) in found {
            // Still there: this subscription holds it.
            let Some(root) = inner.roots.get_mut(&on_disk) else {
                continue;
            };
            if is_new {
                root.seen.clear();
                root.unsure.clear();
            }
            let Root { name, seen, .. } = &mut *root;
            let is_wanted = |path: &ContractPath| is_new || path.dir() != *name;
            seen.extend(contracts.into_iter().filter(is_wanted));
            if !root.is_recursive() {
                root.forget_what_is_not_covered();
            }
        }
    }

    /// One batch that names `paths`, absolute as the operating system gives
    /// them: for a test to give the watcher an event it was not given.
    #[cfg(test)]
    async fn dispatch(&self, paths: Vec<PathBuf>) {
        self.hear(Heard { paths, lost: false }).await;
    }

    /// One batch that says events were lost: every watched directory is
    /// looked at again. For a test, as `dispatch` is.
    #[cfg(test)]
    async fn rescan(&self) {
        let paths = Vec::new();
        self.hear(Heard { paths, lost: true }).await;
    }

    /// Bring what the watches remember in line with the disk for one
    /// debounced batch, and tell each subscriber what changed for it.
    ///
    /// The batch is one run of questions to the store (`Asking`): what the
    /// disk named is reached as a request reaches a path, so a name the disk
    /// answers to and no longer lists that way (a rename that changed only
    /// its case, where the file system does not tell case apart) is not
    /// there under it. Each directory's listing is read once for the batch,
    /// however many of the paths are in it.
    ///
    /// In this order, with the turn held throughout: which paths the batch
    /// names under which watches (`inner` locked); what the disk has at each
    /// (no lock on `inner`); then what the watches remember is compared with
    /// that and brought in line (`inner` locked). A subscription dropped
    /// between the last two takes its watches with it: what was found is
    /// applied to the watches there are.
    async fn hear(&self, heard: Heard) {
        let _turn = self.turn.lock().await;
        if heard.lost {
            warn!("File events were lost: looking again");
        }
        let named = named(&self.lock().roots, &heard);
        if named.is_empty() {
            return;
        }

        let mut asking = self.store.asking();
        let mut found = Vec::new();
        for (relative, look) in &named {
            if let Some((path, at)) = look_at(&self.store, &mut asking, relative, look.into) {
                found.push((path, at, *look));
            }
        }

        let (observed, subscribers) = {
            let mut inner = self.lock();
            let mut observed: BTreeMap<ContractPath, Observed> = BTreeMap::new();
            for (path, at, look) in &found {
                note(&mut observed, remember(&mut inner.roots, path, at, *look));
            }
            let subscribers: Vec<_> = inner
                .subscribers
                .values()
                .map(|sub| (sub.follow.clone(), sub.tx.clone()))
                .collect();
            (observed, subscribers)
        };

        for (follow, tx) in subscribers {
            let batch = classify(&follow, &observed);
            if !batch.is_empty() {
                let _ = tx.send(batch);
            }
        }
    }
}

/// The paths a batch names under the watches there are, each from the base
/// directory, with how each is to be looked at.
///
/// A path under a recursive watch is looked into as a tree. Under a watch
/// that is not recursive only what is directly in the directory counts, and a
/// directory there is not looked into.
///
/// An event also names every watched directory at its path or below it, each
/// looked into as far as its own watch covers. At it, for removing a tree can
/// arrive as just that one event (macOS collapses the children into it).
/// Below it, for the watch that heard the event may look no further than its
/// own directory, and a directory that comes back, or is put in another's
/// place, brings with it what is under a watch further down. Where events
/// were lost, every watched directory is named the same way.
fn named(roots: &HashMap<PathBuf, Root>, heard: &Heard) -> BTreeMap<String, Look> {
    let mut named: BTreeMap<String, Look> = BTreeMap::new();
    for path in &heard.paths {
        for (on_disk, root) in roots {
            // By whole names: `x/su` is not above `x/sub`.
            let is_named = path.starts_with(on_disk);
            let (relative, into) = if on_disk.starts_with(path) {
                (root.name.to_string(), root.looks_into())
            } else {
                let Ok(rest) = path.strip_prefix(on_disk) else {
                    continue;
                };
                let depth = rest.components().count();
                let Some(rest) = relative_str(rest) else {
                    continue;
                };
                if root.is_recursive() {
                    (below(&root.name, &rest), LookInto::Tree)
                } else if depth == 1 {
                    (below(&root.name, &rest), LookInto::Nothing)
                } else {
                    continue;
                }
            };
            let look = named.entry(relative).or_default();
            look.into = look.into.max(into);
            look.is_named |= is_named;
        }
    }
    if heard.lost {
        for root in roots.values() {
            let look = named.entry(root.name.to_string()).or_default();
            look.into = look.into.max(root.looks_into());
            look.lost = true;
        }
    }
    named
}

/// `rest`, which an event named below the watched directory `dir`, as text
/// from the base directory. It is not a path yet: the rule is asked of it
/// when it is looked at.
fn below(dir: &DirPath, rest: &str) -> String {
    if dir.is_root() {
        rest.to_string()
    } else {
        format!("{}/{}", dir, rest)
    }
}

/// Add what one path of a batch came to (`seen`) to what the batch has
/// observed so far. A path seen twice in one batch (via its directory and
/// itself) keeps the first "known before" and the last state.
fn note(observed: &mut BTreeMap<ContractPath, Observed>, seen: Vec<(ContractPath, Observed)>) {
    for (path, seen) in seen {
        observed
            .entry(path)
            .and_modify(|first| first.exists = seen.exists)
            .or_insert(seen);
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

/// The contract paths the disk has in the directory `dir`, as far as `into`
/// says: directly in it (its listing), or under it at any depth (the store's
/// walk). None of them when no directory is there, or a link is on the way,
/// or the base directory is gone. `None`, with a warning, when the disk
/// failed in any other way, so what is there is not known. What a walk passes
/// by is not said here: this runs for every watch taken and for every
/// directory a batch names.
///
/// A walk does not ask how `dir` itself is spelled: its caller has reached
/// `dir` first.
fn contracts_in(
    store: &Store,
    asking: &mut Asking<'_>,
    dir: &DirPath,
    into: LookInto,
) -> Option<BTreeSet<ContractPath>> {
    let found = match into {
        LookInto::Nothing => return Some(BTreeSet::new()),
        LookInto::Tree => store.walk(dir).map(|walked| walked.contracts),
        LookInto::Directory => asking.get(dir).map(|found| match found {
            Found::Directory(entries) => {
                let contracts = entries.into_iter().filter_map(|entry| {
                    let is_contract = entry.entry_type == EntryType::Contract;
                    let child = dir.child(&entry.name, store.name_mode()).ok()?;
                    child.as_contract().ok().filter(|_| is_contract)
                });
                contracts.collect()
            }
            Found::Contract(_) | Found::Nothing => Vec::new(),
        }),
    };
    match found {
        Ok(contracts) => Some(contracts.into_iter().collect()),
        Err(refused @ Refused::Disk(_)) if !refused.is_base_directory_gone() => {
            warn!("Failed to scan '{}' for contracts: {}", dir, refused);
            None
        }
        Err(_) => Some(BTreeSet::new()),
    }
}

/// What the disk has at one path the watcher heard of.
#[derive(Debug, Clone, PartialEq, Eq)]
enum At {
    /// A file, at a contract path. It is not read, so a contract that is not
    /// text is there.
    Contract(ContractPath),
    /// Nothing under that name, or no base directory for it to be in.
    Nothing,
    /// A real directory, and the contracts found in it where it was looked
    /// into.
    Directory(Inside),
    /// The disk failed: what is there is not known.
    NotKnown,
}

/// What a look into a directory found.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Inside {
    /// It was not looked into, and need not be.
    NotAsked,
    /// The directory itself cannot be listed: what is in it is not known.
    NotKnown,
    /// It can be listed, and the walk failed at a directory below it. A walk
    /// fails whole, so nothing is known of the rest either.
    NotKnownBelow,
    Found {
        contracts: BTreeSet<ContractPath>,
        /// Whether these are all the contracts under the directory, and not
        /// only those directly in it.
        whole_tree: bool,
    },
}

/// What the disk has at `relative`, a path the watcher heard of, looked into
/// as far as `into` says when a directory is there. `None` for a name the
/// rule refuses: nothing is done with it.
///
/// `relative` is what the watcher saw, so the store is asked first what a
/// walk would say of it. A link there, or a name the rule refuses, is passed
/// by with the walk's warning. A refused name is then left alone, and a link
/// is as if nothing were there: the store gives nothing at it or below it.
///
/// What is there is asked of `asking`, the batch's run of questions, as a
/// request asks: the disk may name a path it no longer lists that way (after
/// a rename that changed only the case, it names the old spelling). Such a
/// path is not there, and neither is one with a link at it or on the way.
/// The new spelling is taken when the disk names it, and not before: nothing
/// is put in a name's place.
///
/// Where the disk fails (a directory on the way that cannot be listed or
/// looked into), what is at the path is not known, and there is a warning. A
/// base directory that is gone is the one such failure that says what is
/// there: nothing.
fn look_at(
    store: &Store,
    asking: &mut Asking<'_>,
    relative: &str,
    into: LookInto,
) -> Option<(DirPath, At)> {
    if let Some(passed) = store.passed_by(relative) {
        warn!("Passing by '{}': {}", passed.path, passed.reason);
    }
    let path = DirPath::parse(relative, store.name_mode()).ok()?;
    let at = match asking.reach(&path) {
        Ok(There::File) => match path.as_contract() {
            Ok(contract) => At::Contract(contract),
            Err(_) => At::Nothing,
        },
        Ok(There::Directory) if into == LookInto::Nothing => At::Directory(Inside::NotAsked),
        Ok(There::Directory) => {
            let contracts = contracts_in(store, asking, &path, into);
            At::Directory(match contracts {
                Some(contracts) => Inside::Found {
                    contracts,
                    whole_tree: into == LookInto::Tree,
                },
                // Which directory failed: a walk does not say.
                None if into == LookInto::Tree && asking.get(&path).is_ok() => {
                    Inside::NotKnownBelow
                }
                None => Inside::NotKnown,
            })
        }
        Err(refused @ Refused::Disk(_)) if !refused.is_base_directory_gone() => {
            warn!("Failed to find out what is at '{}': {}", path, refused);
            At::NotKnown
        }
        Ok(There::Nothing) | Err(_) => At::Nothing,
    };
    Some((path, at))
}

/// What is remembered and what is on disk, compared.
#[derive(Debug, Default, PartialEq, Eq)]
struct Compared {
    /// On disk, and not remembered.
    added: BTreeSet<ContractPath>,
    /// Remembered, and not on disk.
    removed: BTreeSet<ContractPath>,
    /// Both.
    kept: BTreeSet<ContractPath>,
}

/// Compare the contract paths a watch remembers in a directory with those
/// the disk has there now.
fn compare(remembered: &BTreeSet<ContractPath>, on_disk: &BTreeSet<ContractPath>) -> Compared {
    Compared {
        added: on_disk.difference(remembered).cloned().collect(),
        removed: remembered.difference(on_disk).cloned().collect(),
        kept: remembered.intersection(on_disk).cloned().collect(),
    }
}

/// Every contract of `seen` under `dir`.
fn remembered_under(seen: &BTreeSet<ContractPath>, dir: &DirPath) -> Vec<ContractPath> {
    match dir.as_contract() {
        // A directory named like a contract. What is under it sorts after
        // its own name, among the names that start with it.
        Ok(at) => {
            let start_as_it = seen
                .range::<ContractPath, _>(&at..)
                .take_while(|path| path.as_str().starts_with(at.as_str()));
            start_as_it.filter(|path| dir.is_above(path)).cloned().collect()
        }
        Err(_) => seen.iter().filter(|path| dir.is_above(path)).cloned().collect(),
    }
}

/// Bring what the watches remember in line with what the disk has at `path`
/// (`at`), and report the contract paths affected. `look` is why it was
/// looked at. Where events were lost, a contract found in a directory that
/// was remembered already is reported too: it may have changed unseen.
///
/// - A file at a contract path is remembered by every watch that covers it.
///   It was known if one of them remembered it.
/// - What cannot be there with what is, is forgotten by every watch, and is
///   gone: a contract at the path when no file is there, and every contract
///   under the path when no directory is. So a directory named like a
///   contract (`x.yaml/`) is swept as any other is.
/// - A directory that was looked into is compared with what each watch
///   remembers there, as far as the look went and the watch covers: what is
///   new is remembered, and what is gone is forgotten. What is still there
///   and was marked is reported, and marked no more.
/// - Where the disk failed, at the path or in the directory there, nothing is
///   forgotten or reported. Every watch marks what it remembers at the path
///   and under it (`Root::unsure`): an event may have been about any of it.
///   But that is done only when events were lost where the walk failed at a
///   directory further down, or where the path is a watched directory looked
///   at only for an event above it: what closed a directory is an event that
///   names it, and marking for less would report all of a tree as changed,
///   over and over, for one directory in it that can never be read.
///
/// A path covered by two watches, one inside the other, is brought in line
/// in both and reported once.
fn remember(
    roots: &mut HashMap<PathBuf, Root>,
    path: &DirPath,
    at: &At,
    look: Look,
) -> Vec<(ContractPath, Observed)> {
    let gone = Observed {
        exists: false,
        was_known: true,
    };
    let mut observed: BTreeMap<ContractPath, Observed> = BTreeMap::new();

    let may_have_changed = match at {
        At::NotKnown | At::Directory(Inside::NotKnown) => look.is_named || look.lost,
        At::Directory(Inside::NotKnownBelow) => look.lost,
        _ => false,
    };
    if may_have_changed {
        for root in roots.values_mut() {
            root.mark_unsure(path);
        }
    }
    if *at == At::NotKnown {
        return Vec::new();
    }

    let here = path.as_contract().ok();
    let is_file = matches!(at, At::Contract(_));
    let is_directory = matches!(at, At::Directory(_));
    for root in roots.values_mut() {
        if let Some(here) = here.as_ref().filter(|_| !is_file) {
            if root.forget(here) {
                observed.insert(here.clone(), gone);
            }
        }
        if !is_directory {
            for under in remembered_under(&root.seen, path) {
                root.forget(&under);
                observed.insert(under, gone);
            }
        }
    }

    match at {
        At::Contract(contract) => {
            let mut covering: Vec<&mut Root> = roots
                .values_mut()
                .filter(|root| root.covers(contract))
                .collect();
            if !covering.is_empty() {
                let was_known = covering.iter().any(|root| root.seen.contains(contract));
                for root in &mut covering {
                    root.seen.insert(contract.clone());
                    root.unsure.remove(contract);
                }
                let exists = true;
                observed.insert(contract.clone(), Observed { exists, was_known });
            }
        }
        At::Directory(Inside::Found {
            contracts,
            whole_tree,
        }) => {
            // As far as the look went.
            let was_looked_at = |contract: &ContractPath| {
                if *whole_tree {
                    path.is_above(contract)
                } else {
                    contract.dir() == *path
                }
            };
            let mut all = Compared::default();
            // Still there, and marked by a watch: it may have changed unseen.
            let mut unsure: BTreeSet<ContractPath> = BTreeSet::new();
            for root in roots.values_mut() {
                let covered = |contract: &&ContractPath| root.covers(contract);
                let remembered: BTreeSet<ContractPath> = root
                    .seen
                    .iter()
                    .filter(|contract| was_looked_at(contract))
                    .cloned()
                    .collect();
                let on_disk: BTreeSet<ContractPath> =
                    contracts.iter().filter(covered).cloned().collect();
                let compared = compare(&remembered, &on_disk);
                for contract in &compared.removed {
                    root.forget(contract);
                }
                for contract in &compared.kept {
                    unsure.extend(root.unsure.take(contract));
                }
                root.seen.extend(compared.added.iter().cloned());
                all.added.extend(compared.added);
                all.removed.extend(compared.removed);
                all.kept.extend(compared.kept);
            }
            for contract in all.removed {
                observed.insert(contract, gone);
            }
            for contract in all.added {
                // Known, if another watch that covers it remembered it.
                if !all.kept.contains(&contract) {
                    let seen = Observed {
                        exists: true,
                        was_known: false,
                    };
                    observed.insert(contract, seen);
                }
            }
            // Where events were lost, all that is still there may have too.
            for contract in if look.lost { all.kept } else { unsure } {
                let seen = Observed {
                    exists: true,
                    was_known: true,
                };
                observed.insert(contract, seen);
            }
        }
        At::Nothing
        | At::NotKnown
        | At::Directory(Inside::NotAsked | Inside::NotKnown | Inside::NotKnownBelow) => {}
    }
    observed.into_iter().collect()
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
    /// How long a new subscription must hear nothing before a test writes:
    /// longer than the debounce.
    const SETTLE: Duration = Duration::from_millis(300);

    struct Fixture {
        dir: tempfile::TempDir,
        store: Store,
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
            let store = Store::open(dir.path(), mode).expect("store");
            let manager = WatchManager::new(store.clone()).expect("manager");
            Fixture {
                dir,
                store,
                manager,
            }
        }

        fn path(&self, relative: &str) -> PathBuf {
            self.dir.path().join(relative)
        }

        /// Where the store says the base directory is.
        fn base(&self) -> PathBuf {
            match self.store.directory_on_disk(&DirPath::root()) {
                Ok(Some(base)) => base,
                other => panic!("the base directory: {:?}", other),
            }
        }

        /// The follow set `query` asks for, in the mode of the fixture.
        fn follow(&self, query: &str) -> FollowSet {
            FollowSet::from_query(query, self.store.name_mode()).expect("query")
        }

        async fn subscribe(&self, query: &str) -> Subscription {
            let mut sub = self
                .manager
                .subscribe(self.follow(query))
                .await
                .expect("a subscription");
            // Let the native watcher settle so the first test write is
            // reported, and take out what it says of the fixture's own
            // writes. The operating system may tell a new watch of a write
            // made just before it, and that batch comes a debounce later:
            // so wait until nothing has come for a while, not a fixed time.
            while let Ok(Some(_)) = tokio::time::timeout(SETTLE, sub.next()).await {}
            sub
        }

        /// What the watch on the directory `watched` remembers, sorted.
        fn remembered_by(&self, watched: &str) -> Vec<String> {
            let inner = self.manager.shared.lock();
            let mut roots = inner.roots.values();
            let root = roots
                .find(|root| root.name.as_str() == watched)
                .unwrap_or_else(|| panic!("no watch on '{}'", watched));
            root.seen.iter().map(|path| path.to_string()).collect()
        }

        /// Every contract path a watch remembers, sorted.
        fn remembered(&self) -> Vec<String> {
            let inner = self.manager.shared.lock();
            let all: BTreeSet<&ContractPath> = inner
                .roots
                .values()
                .flat_map(|root| root.seen.iter())
                .collect();
            all.into_iter().map(|path| path.to_string()).collect()
        }

        /// The contract paths the store's walk finds, sorted: what is on
        /// disk, whatever is watched.
        fn on_disk(&self) -> Vec<String> {
            let walked = self.store.walk(&DirPath::root()).expect("walk");
            let contracts = walked.contracts.iter();
            contracts.map(|path| path.to_string()).collect()
        }

        /// Whether the store gives a contract at `path`: what `GET` serves.
        fn serves(&self, path: &str) -> bool {
            let path = DirPath::parse(path, self.store.name_mode()).expect("a path");
            matches!(self.store.get(&path), Ok(Found::Contract(_)))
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

    fn set(paths: &[&str]) -> BTreeSet<String> {
        paths.iter().map(|p| p.to_string()).collect()
    }

    fn contract(path: &str) -> ContractPath {
        ContractPath::parse(path, NameMode::AsWritten).expect("a contract path")
    }

    fn contracts(paths: &[&str]) -> BTreeSet<ContractPath> {
        paths.iter().map(|path| contract(path)).collect()
    }

    /// Watches and what they remember, with no operating system: each is
    /// made as a subscription makes it, with what it remembers taken from
    /// the disk, and is told of paths as a batch tells it. So a test says
    /// what the watcher hears, and what it hears of is on disk whether or
    /// not a watch would have seen it get there.
    struct Remembering {
        store: Store,
        base: PathBuf,
        roots: HashMap<PathBuf, Root>,
    }

    /// What one batch came to, by path: gone, new, or there as before.
    #[derive(Debug, Default, PartialEq, Eq)]
    struct Came {
        added: Vec<String>,
        changed: Vec<String>,
        removed: Vec<String>,
    }

    fn came(added: &[&str], changed: &[&str], removed: &[&str]) -> Came {
        let texts = |paths: &[&str]| paths.iter().map(|path| path.to_string()).collect();
        Came {
            added: texts(added),
            changed: texts(changed),
            removed: texts(removed),
        }
    }

    impl Remembering {
        /// Over `dir`, in `mode`, with a watch on each of `watches`: the
        /// directory, and whether a followed directory holds it (recursive)
        /// or a followed file in it does.
        fn new(dir: &Path, mode: NameMode, watches: &[(&str, bool)]) -> Self {
            let store = Store::open(dir, mode).expect("store");
            let on_disk = |name: &DirPath| match store.directory_on_disk(name) {
                Ok(Some(on_disk)) => on_disk,
                other => panic!("the directory '{}': {:?}", name, other),
            };
            let base = on_disk(&DirPath::root());
            let mut roots = HashMap::new();
            for (name, recursive) in watches {
                let name = DirPath::parse(name, mode).expect("a directory path");
                let mut root = Root {
                    name: name.clone(),
                    counts: Counts::default(),
                    mode: RecursiveMode::NonRecursive,
                    seen: BTreeSet::new(),
                    unsure: BTreeSet::new(),
                };
                *root.counts.of(*recursive) += 1;
                root.mode = root.wanted_mode();
                let into = root.looks_into();
                root.seen = contracts_in(&store, &mut store.asking(), &name, into).expect("disk");
                roots.insert(on_disk(&name), root);
            }
            Remembering { store, base, roots }
        }

        /// One batch that names `paths`, each from the base directory, as
        /// one run of questions of its own.
        fn hear(&mut self, paths: &[&str]) -> Came {
            let store = self.store.clone();
            self.hear_in(&mut store.asking(), paths)
        }

        /// One batch that names `paths`, with the questions asked of
        /// `asking`.
        fn hear_in(&mut self, asking: &mut Asking<'_>, paths: &[&str]) -> Came {
            let paths = paths.iter().map(|path| self.on_disk(path)).collect();
            self.hear_of(asking, Heard { paths, lost: false })
        }

        /// One batch that says events were lost and names no path.
        fn hear_lost(&mut self) -> Came {
            let store = self.store.clone();
            let paths = Vec::new();
            self.hear_of(&mut store.asking(), Heard { paths, lost: true })
        }

        /// One batch of events as the debouncer gives them.
        fn hear_events(&mut self, events: Vec<DebouncedEvent>) -> Came {
            let store = self.store.clone();
            self.hear_of(&mut store.asking(), Heard::from_events(events))
        }

        /// What `Shared::hear` does with a batch, with the questions asked
        /// of `asking`.
        fn hear_of(&mut self, asking: &mut Asking<'_>, heard: Heard) -> Came {
            let mut observed = BTreeMap::new();
            for (relative, look) in named(&self.roots, &heard) {
                if let Some((path, at)) = look_at(&self.store, asking, &relative, look.into) {
                    note(&mut observed, remember(&mut self.roots, &path, &at, look));
                }
            }
            for root in self.roots.values() {
                assert!(root.unsure.is_subset(&root.seen), "{:?}", root.unsure);
            }
            let mut came = Came::default();
            for (path, seen) in observed {
                match (seen.exists, seen.was_known) {
                    (true, false) => came.added.push(path.to_string()),
                    (true, true) => came.changed.push(path.to_string()),
                    (false, true) => came.removed.push(path.to_string()),
                    (false, false) => panic!("{} was never there", path),
                }
            }
            came
        }

        /// Where `relative` is on disk, as an event would name it.
        fn on_disk(&self, relative: &str) -> PathBuf {
            if relative.is_empty() {
                self.base.clone()
            } else {
                self.base.join(relative)
            }
        }

        /// What the watch on the directory `watched` remembers, sorted.
        fn remembered_by(&self, watched: &str) -> Vec<String> {
            let root = &self.roots[&self.on_disk(watched)];
            root.seen.iter().map(|path| path.to_string()).collect()
        }
    }

    /// A directory closed to whoever is not root, in full or in part, and
    /// opened again when this is dropped: an assertion that fails meanwhile
    /// leaves nothing behind that cannot be deleted.
    #[cfg(unix)]
    struct Closed(PathBuf);

    #[cfg(unix)]
    impl Closed {
        /// Closed with `mode`, one that cannot be listed. `None` for whoever
        /// may read it all the same (root): the test has nothing to show
        /// there.
        fn new(path: PathBuf, mode: u32) -> Option<Closed> {
            let closed = Closed(path);
            closed.set(mode);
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

    /// The comparison alone: what is remembered, with what is on disk.
    #[test]
    fn what_is_remembered_is_compared_with_what_is_on_disk() {
        let compared = |remembered: &[&str], on_disk: &[&str]| {
            let compared = compare(&contracts(remembered), &contracts(on_disk));
            let texts = |paths: &BTreeSet<ContractPath>| -> Vec<String> {
                paths.iter().map(|path| path.to_string()).collect()
            };
            Came {
                added: texts(&compared.added),
                changed: texts(&compared.kept),
                removed: texts(&compared.removed),
            }
        };

        assert_eq!(compared(&[], &[]), Came::default());
        assert_eq!(
            compared(&[], &["b.yaml", "a.yaml"]),
            came(&["a.yaml", "b.yaml"], &[], &[])
        );
        assert_eq!(
            compared(&["sub/a.yaml", "a.yaml"], &[]),
            came(&[], &[], &["a.yaml", "sub/a.yaml"])
        );
        assert_eq!(
            compared(&["a.yaml", "b.yaml"], &["a.yaml", "b.yaml"]),
            came(&[], &["a.yaml", "b.yaml"], &[])
        );
        // Some of each. A name in another case is another name.
        assert_eq!(
            compared(
                &["gone.yaml", "kept.yaml", "sub/gone.yaml", "sub/kept.yaml", "x.yaml"],
                &["X.yaml", "kept.yaml", "new.yaml", "sub/kept.yaml", "sub/new.yml"],
            ),
            came(
                &["X.yaml", "new.yaml", "sub/new.yml"],
                &["kept.yaml", "sub/kept.yaml"],
                &["gone.yaml", "sub/gone.yaml", "x.yaml"],
            )
        );
    }

    /// An event of the debouncer's that says events were lost, naming
    /// `paths`: FSEvents names the directory, and inotify names none.
    fn events_lost(paths: &[PathBuf]) -> DebouncedEvent {
        use notify::event::Flag;
        let event = notify::Event::new(EventKind::Other).set_flag(Flag::Rescan);
        let named = paths.iter().fold(event, |event, path| event.add_path(path.clone()));
        DebouncedEvent::new(named, Instant::now())
    }

    /// The handler keeps the paths of a batch and that events were lost.
    /// Where the operating system says they were lost is not kept: the
    /// debouncer gives one such event for a batch, the last, so its path
    /// does not say where.
    #[test]
    fn a_batch_that_says_events_were_lost_is_not_dropped() {
        use notify::event::{AccessKind, CreateKind};
        use notify::Event;

        let at = |event: Event| DebouncedEvent::new(event, Instant::now());
        let made = |path: &str| at(Event::new(EventKind::Create(CreateKind::File)).add_path(path.into()));
        let read = |path: &str| at(Event::new(EventKind::Access(AccessKind::Any)).add_path(path.into()));
        let paths = |paths: &[&str]| -> Vec<PathBuf> { paths.iter().map(PathBuf::from).collect() };
        let heard = |paths: Vec<PathBuf>, lost: bool| Heard { paths, lost };

        assert_eq!(
            Heard::from_events(vec![made("/base/a.yaml"), read("/base/b.yaml")]),
            heard(paths(&["/base/a.yaml"]), false)
        );
        // With a directory named, or none: lost, and the same either way.
        let sub = paths(&["/base/sub"]);
        assert_eq!(
            Heard::from_events(vec![events_lost(&sub), made("/base/a.yaml")]),
            heard(paths(&["/base/a.yaml"]), true)
        );
        assert_eq!(Heard::from_events(vec![events_lost(&[])]), heard(Vec::new(), true));
    }

    /// What the watcher saw is asked the rule before anything is done with it.
    /// The names the rule refuses are its own (`contract_path.rs`), and what
    /// is said of one heard of is the store's (`passed_by`): one shows that
    /// the watcher asks.
    #[test]
    fn a_name_the_rule_refuses_is_passed_by_when_it_is_seen() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut watching = Remembering::new(dir.path(), NameMode::AsWritten, &[("", true)]);
        for file in ["a b.yaml", "sub/ok.yaml"] {
            write(&dir.path().join(file), "kind: Agent\nname: a\n");
        }

        assert_eq!(watching.hear(&["a b.yaml"]), Came::default());
        assert!(watching.remembered_by("").is_empty());

        assert_eq!(watching.hear(&["sub"]), came(&["sub/ok.yaml"], &[], &[]));
        assert_eq!(watching.remembered_by(""), ["sub/ok.yaml"]);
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
        let mut watching = Remembering::new(dir.path(), NameMode::AsWritten, &[("", true)]);

        // Below a new link nothing is taken. (Each kind of link, and each
        // place one can be, is the store's to test.)
        symlink("real", dir.path().join("linked"));
        assert_eq!(watching.hear(&["linked/in.yaml"]), Came::default());

        // A remembered contract, and a directory with one, that a link took
        // the place of: what was there is gone.
        std::fs::remove_file(dir.path().join("a.yaml")).unwrap();
        symlink("real/in.yaml", dir.path().join("a.yaml"));
        std::fs::remove_dir_all(dir.path().join("sub")).unwrap();
        symlink("real", dir.path().join("sub"));
        assert_eq!(watching.hear(&["a.yaml"]), came(&[], &[], &["a.yaml"]));
        assert_eq!(watching.hear(&["sub"]), came(&[], &[], &["sub/b.yaml"]));
        assert_eq!(watching.remembered_by(""), ["real/in.yaml"]);
    }

    /// A watch remembers what it covers and no more: the contracts directly
    /// in the directory for a followed file's, every one under it for a
    /// followed directory's. Each hears of what it covers.
    #[test]
    fn a_watch_remembers_the_one_directory_or_the_tree() {
        let dir = tempfile::tempdir().expect("temp dir");
        for file in ["a.yaml", "sub/b.yaml", "sub/deep/c.yaml", "tree/d.yaml", "tree/deep/e.yaml"] {
            write(&dir.path().join(file), "kind: Agent\nname: a\n");
        }
        write(&dir.path().join("sub/notes.txt"), "x");
        let watches = [("", false), ("sub", false), ("tree", true)];
        let mut watching = Remembering::new(dir.path(), NameMode::AsWritten, &watches);
        assert_eq!(watching.remembered_by(""), ["a.yaml"]);
        assert_eq!(watching.remembered_by("sub"), ["sub/b.yaml"]);
        assert_eq!(watching.remembered_by("tree"), ["tree/d.yaml", "tree/deep/e.yaml"]);

        // Deeper than a watch that is not recursive covers: not heard of.
        write(&dir.path().join("sub/deep/new.yaml"), EDITED);
        std::fs::remove_file(dir.path().join("sub/deep/c.yaml")).unwrap();
        let deeper = ["sub/deep/new.yaml", "sub/deep/c.yaml", "sub/deep"];
        assert_eq!(watching.hear(&deeper), Came::default());
        assert_eq!(watching.remembered_by("sub"), ["sub/b.yaml"]);

        // Under the tree, at any depth.
        write(&dir.path().join("tree/deep/er/new.yaml"), EDITED);
        std::fs::remove_file(dir.path().join("tree/deep/e.yaml")).unwrap();
        assert_eq!(
            watching.hear(&["tree/deep/er/new.yaml", "tree/deep/e.yaml", "tree/d.yaml"]),
            came(&["tree/deep/er/new.yaml"], &["tree/d.yaml"], &["tree/deep/e.yaml"])
        );
        assert_eq!(
            watching.remembered_by("tree"),
            ["tree/d.yaml", "tree/deep/er/new.yaml"]
        );
    }

    /// An event that names a directory still there says what is gone from it
    /// as well as what came: the directory is walked and compared with what
    /// is remembered under it. The files here went and came where no watch
    /// saw them.
    #[test]
    fn a_directory_an_event_names_is_compared_both_ways() {
        let dir = tempfile::tempdir().expect("temp dir");
        for file in ["sub/a.yaml", "sub/deep/b.yaml", "sub/deep/c.yaml", "flat/x.yaml", "flat/y.yaml"] {
            write(&dir.path().join(file), "kind: Agent\nname: a\n");
        }
        write(&dir.path().join("flat/deep/z.yaml"), EDITED);
        let watches = [("sub", true), ("flat", false)];
        let mut watching = Remembering::new(dir.path(), NameMode::AsWritten, &watches);

        std::fs::remove_file(dir.path().join("sub/a.yaml")).unwrap();
        std::fs::remove_file(dir.path().join("sub/deep/b.yaml")).unwrap();
        write(&dir.path().join("sub/n.yaml"), EDITED);
        write(&dir.path().join("sub/deep/new.yaml"), EDITED);
        write(&dir.path().join("sub/deep/er/new.yaml"), EDITED);

        // A directory under a recursive watch: what is under it, and no
        // more. What is there as before is not reported.
        assert_eq!(
            watching.hear(&["sub/deep"]),
            came(
                &["sub/deep/er/new.yaml", "sub/deep/new.yaml"],
                &[],
                &["sub/deep/b.yaml"]
            )
        );
        assert_eq!(
            watching.remembered_by("sub"),
            ["sub/a.yaml", "sub/deep/c.yaml", "sub/deep/er/new.yaml", "sub/deep/new.yaml"]
        );
        // The watched directory itself.
        assert_eq!(
            watching.hear(&["sub"]),
            came(&["sub/n.yaml"], &[], &["sub/a.yaml"])
        );
        assert_eq!(watching.hear(&["sub"]), Came::default());

        // The directory of a watch that is not recursive is listed: what is
        // directly in it, and nothing below.
        std::fs::remove_file(dir.path().join("flat/x.yaml")).unwrap();
        std::fs::remove_file(dir.path().join("flat/deep/z.yaml")).unwrap();
        write(&dir.path().join("flat/w.yaml"), EDITED);
        write(&dir.path().join("flat/deep/q.yaml"), EDITED);
        assert_eq!(watching.hear(&["flat/deep"]), Came::default());
        assert_eq!(
            watching.hear(&["flat"]),
            came(&["flat/w.yaml"], &[], &["flat/x.yaml"])
        );
        assert_eq!(watching.remembered_by("flat"), ["flat/w.yaml", "flat/y.yaml"]);
    }

    /// A directory may be named like a contract. When it goes, what was
    /// under it is swept as under any other; and a contract and a directory
    /// that take each other's place take what was there with them.
    #[test]
    fn a_directory_named_like_a_contract_is_swept_when_it_goes() {
        let dir = tempfile::tempdir().expect("temp dir");
        for file in [
            "x.yaml/in.yaml",
            "x.yaml/deep/two.yaml",
            // Names that start as the directory's does, and are not in it.
            "x.yaml-other.yaml",
            "x.yaml.bak.yaml",
            "x.yamlx/in.yaml",
        ] {
            write(&dir.path().join(file), "kind: Agent\nname: a\n");
        }
        let mut watching = Remembering::new(dir.path(), NameMode::AsWritten, &[("", true)]);
        let beside = ["x.yaml-other.yaml", "x.yaml.bak.yaml", "x.yamlx/in.yaml"];

        std::fs::remove_dir_all(dir.path().join("x.yaml")).unwrap();
        assert_eq!(
            watching.hear(&["x.yaml"]),
            came(&[], &[], &["x.yaml/deep/two.yaml", "x.yaml/in.yaml"])
        );
        assert_eq!(watching.remembered_by(""), beside);

        // A contract there now.
        write(&dir.path().join("x.yaml"), EDITED);
        assert_eq!(watching.hear(&["x.yaml"]), came(&["x.yaml"], &[], &[]));
        // A directory in its place: the contract is gone, and what is in the
        // directory is new.
        std::fs::remove_file(dir.path().join("x.yaml")).unwrap();
        write(&dir.path().join("x.yaml/in.yaml"), EDITED);
        assert_eq!(
            watching.hear(&["x.yaml"]),
            came(&["x.yaml/in.yaml"], &[], &["x.yaml"])
        );
        // And a contract in the directory's place, in one batch.
        std::fs::remove_dir_all(dir.path().join("x.yaml")).unwrap();
        write(&dir.path().join("x.yaml"), EDITED);
        assert_eq!(
            watching.hear(&["x.yaml"]),
            came(&["x.yaml"], &[], &["x.yaml/in.yaml"])
        );
        let mut with_it = vec!["x.yaml"];
        with_it.extend(beside);
        assert_eq!(watching.remembered_by(""), with_it);

        // Under a watch that is not recursive, a directory that takes a
        // remembered contract's place takes it away, and is not looked into.
        let mut flat = Remembering::new(dir.path(), NameMode::AsWritten, &[("", false)]);
        assert_eq!(
            flat.remembered_by(""),
            ["x.yaml", "x.yaml-other.yaml", "x.yaml.bak.yaml"]
        );
        std::fs::remove_file(dir.path().join("x.yaml")).unwrap();
        write(&dir.path().join("x.yaml/in.yaml"), EDITED);
        assert_eq!(flat.hear(&["x.yaml"]), came(&[], &[], &["x.yaml"]));
        assert_eq!(flat.remembered_by(""), ["x.yaml-other.yaml", "x.yaml.bak.yaml"]);
    }

    /// A path covered by two watches, one inside the other, is brought in
    /// line in both and reported once. It was known if either remembered it.
    #[test]
    fn a_path_under_two_watches_is_remembered_by_both_and_reported_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        for file in ["sub/a.yaml", "sub/deep/b.yaml", "top.yaml"] {
            write(&dir.path().join(file), "kind: Agent\nname: a\n");
        }
        let watches = [("", true), ("sub", false), ("sub/deep", true)];
        let mut watching = Remembering::new(dir.path(), NameMode::AsWritten, &watches);

        write(&dir.path().join("sub/new.yaml"), EDITED);
        write(&dir.path().join("sub/deep/new.yaml"), EDITED);
        assert_eq!(
            watching.hear(&["sub/new.yaml", "sub/deep/new.yaml"]),
            came(&["sub/deep/new.yaml", "sub/new.yaml"], &[], &[])
        );
        assert_eq!(watching.remembered_by("sub"), ["sub/a.yaml", "sub/new.yaml"]);
        assert_eq!(
            watching.remembered_by("sub/deep"),
            ["sub/deep/b.yaml", "sub/deep/new.yaml"]
        );
        assert_eq!(watching.remembered_by("").len(), 5);
        // Heard of again, each is there as before.
        assert_eq!(
            watching.hear(&["sub/new.yaml", "sub/deep/new.yaml"]),
            came(&[], &["sub/deep/new.yaml", "sub/new.yaml"], &[])
        );

        // One watch that does not remember it (its walk failed, say): the
        // other does, so it was known, and now both do.
        let base = watching.on_disk("");
        watching.roots.get_mut(&base).unwrap().seen.clear();
        assert_eq!(watching.hear(&["sub/a.yaml"]), came(&[], &["sub/a.yaml"], &[]));
        assert_eq!(watching.remembered_by(""), ["sub/a.yaml"]);
        // A directory compared: what the outer watch lacks comes in without
        // a word where the inner one remembered it.
        assert_eq!(watching.hear(&["sub/deep"]), Came::default());
        assert_eq!(
            watching.remembered_by(""),
            ["sub/a.yaml", "sub/deep/b.yaml", "sub/deep/new.yaml"]
        );

        // A directory that goes is gone from every watch, the one on it too.
        std::fs::remove_dir_all(dir.path().join("sub")).unwrap();
        assert_eq!(
            watching.hear(&["sub"]),
            came(
                &[],
                &[],
                &["sub/a.yaml", "sub/deep/b.yaml", "sub/deep/new.yaml", "sub/new.yaml"]
            )
        );
        assert!(watching.remembered_by("sub").is_empty());
        assert!(watching.remembered_by("sub/deep").is_empty());
        assert!(watching.remembered_by("").is_empty());
    }

    /// A directory goes and comes back, and an event names it each time: every
    /// watch at it or below it is compared with the disk, as far as that
    /// watch covers. So for a directory and for the base directory, and for a
    /// watch below of either kind.
    #[test]
    fn a_directory_that_comes_back_is_compared_for_the_watches_below_it() {
        for (above, recursive) in [("x", true), ("x", false), ("", true), ("", false)] {
            let dir = tempfile::tempdir().expect("temp dir");
            let base = dir.path().join("base");
            let at = |name: &str| match above {
                "" => name.to_string(),
                above => format!("{}/{}", above, name),
            };
            let (top, sub) = (at("top.yaml"), at("sub"));
            let (a, b) = (at("sub/a.yaml"), at("sub/deep/b.yaml"));
            for file in [&top, &a, &b] {
                write(&base.join(file), "kind: Agent\nname: a\n");
            }
            let watches = [(above, false), (sub.as_str(), recursive)];
            let mut watching = Remembering::new(&base, NameMode::AsWritten, &watches);
            let below = if recursive { vec![a.as_str(), b.as_str()] } else { vec![a.as_str()] };
            let mut all = below.clone();
            all.push(&top);
            assert_eq!(watching.remembered_by(&sub), below);

            let here = watching.on_disk(above);
            let away = dir.path().join("away");
            std::fs::rename(&here, &away).unwrap();
            assert_eq!(watching.hear(&[above]), came(&[], &[], &all));
            assert!(watching.remembered_by(above).is_empty());
            assert!(watching.remembered_by(&sub).is_empty());

            std::fs::rename(&away, &here).unwrap();
            assert_eq!(watching.hear(&[above]), came(&all, &[], &[]));
            assert_eq!(watching.remembered_by(above), [top.as_str()]);
            assert_eq!(watching.remembered_by(&sub), below);
            // Heard of again, it is all there as before.
            assert_eq!(watching.hear(&[above]), Came::default());
        }
    }

    /// The same where the watch that hears of it is on the directory it is
    /// in, for a file there: that watch does not look into it, and the one
    /// below it is looked at all the same.
    #[test]
    fn a_directory_heard_of_from_the_one_it_is_in_is_compared_for_a_watch_below() {
        let dir = tempfile::tempdir().expect("temp dir");
        for file in ["top.yaml", "x/none.yaml", "x/sub/a.yaml"] {
            write(&dir.path().join(file), "kind: Agent\nname: a\n");
        }
        let watches = [("", false), ("x/sub", true)];
        let mut watching = Remembering::new(dir.path(), NameMode::AsWritten, &watches);

        std::fs::rename(dir.path().join("x"), dir.path().join("away")).unwrap();
        assert_eq!(watching.hear(&["x"]), came(&[], &[], &["x/sub/a.yaml"]));
        std::fs::rename(dir.path().join("away"), dir.path().join("x")).unwrap();
        assert_eq!(watching.hear(&["x"]), came(&["x/sub/a.yaml"], &[], &[]));
        assert_eq!(watching.remembered_by("x/sub"), ["x/sub/a.yaml"]);
        assert_eq!(watching.remembered_by(""), ["top.yaml"]);
    }

    /// A recursive watch above and one below: the contracts under both are
    /// found by two looks, and each is reported once and remembered by both.
    #[test]
    fn a_directory_that_comes_back_under_two_watches_is_reported_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        for file in ["x/top.yaml", "x/sub/a.yaml"] {
            write(&dir.path().join(file), "kind: Agent\nname: a\n");
        }
        let watches = [("x", true), ("x/sub", true)];
        let mut watching = Remembering::new(dir.path(), NameMode::AsWritten, &watches);
        let all = ["x/sub/a.yaml", "x/top.yaml"];

        std::fs::rename(dir.path().join("x"), dir.path().join("away")).unwrap();
        assert_eq!(watching.hear(&["x"]), came(&[], &[], &all));
        std::fs::rename(dir.path().join("away"), dir.path().join("x")).unwrap();
        assert_eq!(watching.hear(&["x"]), came(&all, &[], &[]));
        assert_eq!(watching.remembered_by("x"), all);
        assert_eq!(watching.remembered_by("x/sub"), ["x/sub/a.yaml"]);
        assert_eq!(watching.hear(&["x"]), Came::default());
    }

    /// Another directory is put in a directory's place before the one event
    /// that names it, so nothing is ever found gone. What differs is
    /// reported, below it too. The comparison is of names: a contract of the
    /// same name in both is not reported.
    #[test]
    fn a_directory_put_in_anothers_place_is_compared_for_the_watches_below() {
        let dir = tempfile::tempdir().expect("temp dir");
        for file in ["x/top.yaml", "x/sub/a.yaml", "x/sub/same.yaml"] {
            write(&dir.path().join(file), "kind: Agent\nname: a\n");
        }
        for file in ["new/up.yaml", "new/sub/b.yaml", "new/sub/same.yaml"] {
            write(&dir.path().join(file), EDITED);
        }
        let watches = [("x", false), ("x/sub", true)];
        let mut watching = Remembering::new(dir.path(), NameMode::AsWritten, &watches);

        std::fs::rename(dir.path().join("x"), dir.path().join("old")).unwrap();
        std::fs::rename(dir.path().join("new"), dir.path().join("x")).unwrap();
        assert_eq!(
            watching.hear(&["x"]),
            came(
                &["x/sub/b.yaml", "x/up.yaml"],
                &[],
                &["x/sub/a.yaml", "x/top.yaml"]
            )
        );
        assert_eq!(watching.remembered_by("x/sub"), ["x/sub/b.yaml", "x/sub/same.yaml"]);
    }

    /// Only a directory above a watch has it looked at: not one beside it,
    /// nor one whose name starts the same.
    #[test]
    fn a_path_beside_a_watched_directory_does_not_have_it_looked_at() {
        let dir = tempfile::tempdir().expect("temp dir");
        for file in ["x/sub/a.yaml", "x/su/b.yaml", "x/other/c.yaml"] {
            write(&dir.path().join(file), "kind: Agent\nname: a\n");
        }
        let watches = [("x", false), ("x/sub", true)];
        let mut watching = Remembering::new(dir.path(), NameMode::AsWritten, &watches);
        // Where no watch saw it: a look would find it.
        write(&dir.path().join("x/sub/new.yaml"), EDITED);

        assert_eq!(watching.hear(&["x/su", "x/other"]), Came::default());
        assert_eq!(watching.remembered_by("x/sub"), ["x/sub/a.yaml"]);
        assert_eq!(watching.hear(&["x"]), came(&["x/sub/new.yaml"], &[], &[]));
    }

    /// The operating system says events were lost: every watched directory
    /// is compared with the disk, whatever directory it names, and every
    /// contract still there is reported as changed, since its text may have
    /// changed unseen.
    #[test]
    fn where_events_were_lost_the_disk_is_compared_and_the_rest_is_changed() {
        let dir = tempfile::tempdir().expect("temp dir");
        for file in [
            "sub/a.yaml",
            "sub/b.yaml",
            "sub/deep/c.yaml",
            "other/x.yaml",
            "other/y.yaml",
            "lone.yaml",
        ] {
            write(&dir.path().join(file), "kind: Agent\nname: a\n");
        }
        let watches = [("sub", true), ("other", false), ("", false)];
        let mut watching = Remembering::new(dir.path(), NameMode::AsWritten, &watches);
        // Where no watch saw it.
        std::fs::remove_file(dir.path().join("sub/a.yaml")).unwrap();
        write(&dir.path().join("sub/deep/new.yaml"), EDITED);
        write(&dir.path().join("top.yaml"), EDITED);
        std::fs::remove_file(dir.path().join("other/x.yaml")).unwrap();

        // The event names `sub`, and events were lost under `other` too: the
        // debouncer gives one such event, with the last directory's path.
        // So the watch on `other` is looked at as well, and the one on the
        // base directory.
        let named = [watching.on_disk("sub")];
        assert_eq!(
            watching.hear_events(vec![events_lost(&named)]),
            came(
                &["sub/deep/new.yaml", "top.yaml"],
                &["lone.yaml", "other/y.yaml", "sub/b.yaml", "sub/deep/c.yaml"],
                &["other/x.yaml", "sub/a.yaml"]
            )
        );
        assert_eq!(watching.remembered_by("other"), ["other/y.yaml"]);
        assert_eq!(
            watching.remembered_by("sub"),
            ["sub/b.yaml", "sub/deep/c.yaml", "sub/deep/new.yaml"]
        );
        assert_eq!(watching.remembered_by(""), ["lone.yaml", "top.yaml"]);

        // With no directory named, the same: every watch. A watched
        // directory that is gone takes what it remembered.
        std::fs::remove_dir_all(dir.path().join("other")).unwrap();
        assert_eq!(
            watching.hear_events(vec![events_lost(&[])]),
            came(
                &[],
                &["lone.yaml", "sub/b.yaml", "sub/deep/c.yaml", "sub/deep/new.yaml", "top.yaml"],
                &["other/y.yaml"]
            )
        );
        assert!(watching.remembered_by("other").is_empty());

        // A batch with no such word reports nothing of what is as it was.
        assert_eq!(watching.hear(&["sub", ""]), Came::default());
    }

    /// A base directory that is gone is a failure of the disk, which the
    /// store says of every path. An event that names it finds no directory
    /// there, as for any other that goes: what the watches remembered is
    /// removed.
    #[test]
    fn a_base_directory_that_goes_takes_what_was_remembered() {
        let dir = tempfile::tempdir().expect("temp dir");
        let base = dir.path().join("base");
        for file in ["a.yaml", "sub/b.yaml", "flat/c.yaml"] {
            write(&base.join(file), "kind: Agent\nname: a\n");
        }
        let watches = [("", true), ("flat", false)];
        let mut watching = Remembering::new(&base, NameMode::AsWritten, &watches);
        assert_eq!(watching.remembered_by("flat"), ["flat/c.yaml"]);

        std::fs::remove_dir_all(&base).unwrap();
        let reached = watching.store.reach(&DirPath::root());
        assert!(matches!(reached, Err(Refused::Disk(_))), "{:?}", reached);
        assert_eq!(
            watching.hear(&[""]),
            came(&[], &[], &["a.yaml", "flat/c.yaml", "sub/b.yaml"])
        );
        assert!(watching.remembered_by("").is_empty());
        assert!(watching.remembered_by("flat").is_empty());
    }

    /// The same with a link in the base directory's place, to the same tree:
    /// nothing is looked at through it. So a contract an event names is
    /// removed, though a file answers there, and not changed.
    #[test]
    #[cfg(unix)]
    fn a_link_in_the_base_directorys_place_takes_what_was_remembered() {
        let dir = tempfile::tempdir().expect("temp dir");
        let base = dir.path().join("base");
        for file in ["a.yaml", "sub/b.yaml", "flat/c.yaml"] {
            write(&base.join(file), "kind: Agent\nname: a\n");
        }
        let watches = [("", true), ("flat", false)];
        let mut watching = Remembering::new(&base, NameMode::AsWritten, &watches);

        std::fs::rename(&base, dir.path().join("real")).unwrap();
        std::os::unix::fs::symlink("real", &base).unwrap();
        assert!(base.join("sub/b.yaml").is_file());
        assert_eq!(
            watching.hear(&["sub/b.yaml", "flat/c.yaml"]),
            came(&[], &[], &["flat/c.yaml", "sub/b.yaml"])
        );
        assert_eq!(watching.remembered_by(""), ["a.yaml"]);
        assert_eq!(watching.hear(&[""]), came(&[], &[], &["a.yaml"]));
        assert!(watching.remembered_by("").is_empty());
        assert!(watching.remembered_by("flat").is_empty());
    }

    /// A walk or a listing the disk fails says nothing of what is there: the
    /// watch is left as it was, and catches up when it can be read.
    #[test]
    #[cfg(unix)]
    fn a_directory_that_cannot_be_read_changes_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        for file in ["sub/a.yaml", "sub/closed/b.yaml", "flat/c.yaml"] {
            write(&dir.path().join(file), "kind: Agent\nname: a\n");
        }
        let watches = [("sub", true), ("flat", false)];
        let mut watching = Remembering::new(dir.path(), NameMode::AsWritten, &watches);

        write(&dir.path().join("sub/new.yaml"), EDITED);
        std::fs::remove_file(dir.path().join("sub/a.yaml")).unwrap();
        write(&dir.path().join("flat/new.yaml"), EDITED);
        let Some(closed) = Closed::new(dir.path().join("sub/closed"), 0o000) else {
            return;
        };
        let Some(flat) = Closed::new(dir.path().join("flat"), 0o000) else {
            return;
        };

        // The walk fails whole, and the listing fails: nothing is taken and
        // nothing forgotten, with or without events lost.
        for seen in ["sub", "sub/closed", "flat"] {
            assert_eq!(watching.hear(&[seen]), Came::default(), "{}", seen);
        }
        assert_eq!(watching.hear_lost(), Came::default());
        assert_eq!(watching.remembered_by("sub"), ["sub/a.yaml", "sub/closed/b.yaml"]);
        assert_eq!(watching.remembered_by("flat"), ["flat/c.yaml"]);

        // Once they can be read, the next look catches up. What is still
        // there may have changed unseen, since the looks failed (and events
        // were lost): it is changed, once.
        drop(closed);
        drop(flat);
        assert_eq!(
            watching.hear(&["sub", "flat"]),
            came(
                &["flat/new.yaml", "sub/new.yaml"],
                &["flat/c.yaml", "sub/closed/b.yaml"],
                &["sub/a.yaml"]
            )
        );
        assert_eq!(watching.hear(&["sub", "flat"]), Came::default());
    }

    /// The disk fails at a path in a directory that cannot be listed,
    /// whether or not it can be looked into: what is there is not known. So
    /// nothing is forgotten and nothing reported for it. Once the directory
    /// can be read, an event that names the path tells what is there. (One
    /// that names only the directory: the next test.)
    #[test]
    #[cfg(unix)]
    fn a_path_the_disk_fails_at_changes_nothing() {
        const RECURSIVE: &[(&str, bool)] = &[("", true)];
        const FLAT: &[(&str, bool)] = &[("closed", false), ("", false)];
        const IN_CLOSED: [&str; 3] = ["closed/b.yaml", "closed/deep", "closed/deep/c.yaml"];
        for (watches, mode) in [
            (RECURSIVE, 0o000),
            (RECURSIVE, 0o300),
            (FLAT, 0o000),
            (FLAT, 0o300),
        ] {
            let what = format!("{:?}, closed with {:o}", watches, mode);
            let dir = tempfile::tempdir().expect("temp dir");
            for file in ["beside.yaml", "closed/b.yaml", "closed/gone.yaml", "closed/deep/c.yaml"] {
                write(&dir.path().join(file), "kind: Agent\nname: a\n");
            }
            let mut watching = Remembering::new(dir.path(), NameMode::AsWritten, watches);
            let remembered = |watching: &Remembering| -> Vec<Vec<String>> {
                let names = watches.iter().map(|(name, _)| name);
                names.map(|name| watching.remembered_by(name)).collect()
            };
            let before = remembered(&watching);

            // Deleted, and the watcher hears of it only when it is closed.
            std::fs::remove_file(dir.path().join("closed/gone.yaml")).unwrap();
            let Some(closed) = Closed::new(dir.path().join("closed"), mode) else {
                return;
            };
            for seen in IN_CLOSED {
                assert_eq!(watching.hear(&[seen]), Came::default(), "{}: {}", what, seen);
            }
            // Where it can be looked into, the disk does say that a contract
            // is not there; where it cannot, that is not known either.
            if mode == 0o000 {
                assert_eq!(watching.hear(&["closed/gone.yaml"]), Came::default(), "{}", what);
            }
            // A path beside them in the batch is reported all the same.
            let mut batch = IN_CLOSED.to_vec();
            batch.push("beside.yaml");
            assert_eq!(watching.hear(&batch), came(&[], &["beside.yaml"], &[]), "{}", what);
            assert_eq!(remembered(&watching), before, "{}", what);

            // Open again: what was remembered is known still.
            drop(closed);
            write(&dir.path().join("closed/b.yaml"), EDITED);
            assert_eq!(
                watching.hear(&["closed/b.yaml", "closed/gone.yaml"]),
                came(&[], &["closed/b.yaml"], &["closed/gone.yaml"]),
                "{}",
                what
            );
        }
    }

    /// An edit whose event is handled while the disk fails is reported by the
    /// next look that finds the contract there, though that event names only
    /// the directory: once, by however many watches, and with nothing the
    /// failure was not about.
    #[test]
    #[cfg(unix)]
    fn what_may_have_changed_while_the_disk_failed_is_changed_at_the_next_look() {
        const WATCHES: [&[(&str, bool)]; 4] = [
            &[("", true)],
            &[("", false), ("closed", false)],
            &[("", true), ("closed", true)],
            &[("", true), ("closed", false)],
        ];
        for (watches, mode) in WATCHES.into_iter().flat_map(|w| [(w, 0o000), (w, 0o300)]) {
            let what = format!("{:?}, closed with {:o}", watches, mode);
            let is_tree = watches.contains(&("", true));
            let dir = tempfile::tempdir().expect("temp dir");
            for file in [
                "beside.yaml",
                "closed/b.yaml",
                "closed/deep/c.yaml",
                "closed/same.yaml",
                "other/x.yaml",
            ] {
                write(&dir.path().join(file), "kind: Agent\nname: a\n");
            }
            let mut watching = Remembering::new(dir.path(), NameMode::AsWritten, watches);
            let b = dir.path().join("closed/b.yaml");
            let close = || Closed::new(dir.path().join("closed"), mode);
            let nothing = Came::default();
            let changed = |paths: &[&str]| came(&[], paths, &[]);

            // The disk fails at the contract an event names.
            write(&b, EDITED);
            let Some(closed) = close() else {
                return;
            };
            assert_eq!(watching.hear(&["closed/b.yaml"]), nothing, "{}", what);
            drop(closed);
            assert_eq!(watching.hear(&["closed"]), changed(&["closed/b.yaml"]), "{}", what);
            assert_eq!(watching.hear(&["closed"]), nothing, "{}", what);

            // The same, and the next event names the contract itself.
            let closed = close();
            assert_eq!(watching.hear(&["closed/b.yaml"]), nothing, "{}", what);
            drop(closed);
            let seen = watching.hear(&["closed/b.yaml"]);
            assert_eq!(seen, changed(&["closed/b.yaml"]), "{}", what);
            assert_eq!(watching.hear(&["closed"]), nothing, "{}", what);

            // The disk fails at a directory: what is under it.
            let closed = close();
            assert_eq!(watching.hear(&["closed/deep"]), nothing, "{}", what);
            drop(closed);
            let deep: &[&str] = if is_tree { &["closed/deep/c.yaml"] } else { &[] };
            assert_eq!(watching.hear(&["closed"]), changed(deep), "{}", what);
            assert_eq!(watching.hear(&["closed"]), nothing, "{}", what);

            // It fails in the walk or the listing of a directory: all that
            // is remembered in it.
            let in_closed: &[&str] = if is_tree {
                &["closed/b.yaml", "closed/deep/c.yaml", "closed/same.yaml"]
            } else {
                &["closed/b.yaml", "closed/same.yaml"]
            };
            let closed = close();
            assert_eq!(watching.hear(&["closed"]), nothing, "{}", what);
            drop(closed);
            assert_eq!(watching.hear(&["closed"]), changed(in_closed), "{}", what);
            assert_eq!(watching.hear(&["closed", ""]), nothing, "{}", what);

            // The same where the batch names the directory above it too,
            // whichever comes first.
            for batch in [["closed", ""], ["", "closed"]] {
                let closed = close();
                watching.hear(&batch);
                drop(closed);
                let seen = watching.hear(&["closed"]);
                assert_eq!(seen, changed(in_closed), "{}: {:?}", what, batch);
            }

            // Events were lost, and the look that follows fails: the walk of
            // the tree fails whole, and the listing of the base directory
            // does not.
            let closed = close();
            let beside: &[&str] = &["beside.yaml"];
            let (at_once, later) = if is_tree {
                (nothing, changed(&["beside.yaml", "other/x.yaml"]))
            } else {
                (changed(beside), Came::default())
            };
            assert_eq!(watching.hear_lost(), at_once, "{}", what);
            drop(closed);
            assert_eq!(watching.hear(&["closed"]), changed(in_closed), "{}", what);
            assert_eq!(watching.hear(&[""]), later, "{}", what);
            assert_eq!(watching.hear(&["closed", ""]), Came::default(), "{}", what);

            // Only a directory below the one named cannot be read. The walk
            // fails, and the rest of the tree is not marked for it.
            if is_tree {
                let closed = close();
                for seen in ["", "other", "", "other"] {
                    assert_eq!(watching.hear(&[seen]), Came::default(), "{}: {}", what, seen);
                }
                drop(closed);
                assert_eq!(watching.hear(&[""]), Came::default(), "{}", what);
            }

            // One that is gone when it can be looked at is removed, and the
            // mark goes with it: made again, it is new and no more.
            let closed = close();
            assert_eq!(watching.hear(&["closed/b.yaml"]), Came::default(), "{}", what);
            drop(closed);
            std::fs::remove_file(&b).unwrap();
            let gone = came(&[], &[], &["closed/b.yaml"]);
            assert_eq!(watching.hear(&["closed"]), gone, "{}", what);
            write(&b, EDITED);
            let new = came(&["closed/b.yaml"], &[], &[]);
            assert_eq!(watching.hear(&["closed"]), new, "{}", what);
            assert_eq!(watching.hear(&["closed"]), Came::default(), "{}", what);
        }
    }

    /// A watch that comes to cover less forgets its marks with the contracts
    /// they are of, and keeps the rest.
    #[test]
    fn a_mark_goes_with_the_contract_a_watch_no_longer_covers() {
        let dir = tempfile::tempdir().expect("temp dir");
        for file in ["a.yaml", "sub/b.yaml"] {
            write(&dir.path().join(file), EDITED);
        }
        let mut watching = Remembering::new(dir.path(), NameMode::AsWritten, &[("", true)]);
        let root = watching.roots.values_mut().next().expect("the watch");
        root.mark_unsure(&DirPath::root());
        assert_eq!(root.unsure, contracts(&["a.yaml", "sub/b.yaml"]));
        root.forget_what_is_not_covered();
        assert_eq!(root.seen, contracts(&["a.yaml"]));
        assert_eq!(root.unsure, contracts(&["a.yaml"]));
    }

    /// A base directory that goes after a path in it was reached is nothing
    /// there to a look into a directory too, and not a failure.
    #[test]
    fn a_look_into_a_directory_finds_nothing_when_the_base_directory_is_gone() {
        let dir = tempfile::tempdir().expect("temp dir");
        let base = dir.path().join("base");
        write(&base.join("sub/a.yaml"), EDITED);
        let store = Store::open(&base, NameMode::AsWritten).expect("store");
        std::fs::remove_dir_all(&base).unwrap();
        let sub = DirPath::parse("sub", NameMode::AsWritten).expect("a directory path");
        for into in [LookInto::Directory, LookInto::Tree] {
            let found = contracts_in(&store, &mut store.asking(), &sub, into);
            assert_eq!(found, Some(BTreeSet::new()), "{:?}", into);
        }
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
        assert_eq!(fx.remembered_by("sub"), ["sub/one.yaml"]);

        write(&fx.path("sub/two.yaml"), "kind: Agent\nname: two\n");
        write(&fx.path("sub/deep/three.yml"), "kind: Agent\nname: three\n");
        let got = until(&mut sub, |b| b.added.len() == 2).await;
        assert_eq!(got.added, set(&["sub/deep/three.yml", "sub/two.yaml"]));

        // New files are served, as any file on disk is, and the watch
        // remembers them.
        assert!(fx.serves("sub/two.yaml"));
        assert!(fx.serves("sub/deep/three.yml"));
        assert_eq!(
            fx.remembered_by("sub"),
            ["sub/deep/three.yml", "sub/one.yaml", "sub/two.yaml"]
        );
        drain(&mut sub).await;

        write(&fx.path("sub/one.yaml"), "kind: Agent\nname: one-b\n");
        until(&mut sub, |b| b.changed.contains("sub/one.yaml")).await;
        drain(&mut sub).await;

        std::fs::remove_file(fx.path("sub/one.yaml")).unwrap();
        let got = until(&mut sub, |b| b.removed.contains("sub/one.yaml")).await;
        assert!(got.added.is_empty(), "{:?}", got);
        assert!(!fx.serves("sub/one.yaml"));
        assert_eq!(fx.remembered_by("sub"), ["sub/deep/three.yml", "sub/two.yaml"]);
        drain(&mut sub).await;

        // Removing a whole directory removes everything under it.
        std::fs::remove_dir_all(fx.path("sub/deep")).unwrap();
        until(&mut sub, |b| b.removed.contains("sub/deep/three.yml")).await;

        // Hidden and non-contract files never show up.
        write(&fx.path("sub/.swap.yaml"), "x");
        write(&fx.path("sub/notes.txt"), "x");
        write(&fx.path("other.yaml"), "kind: Agent\nname: other-b\n");
        assert_eq!(drain(&mut sub).await, ChangeBatch::default());
        assert_eq!(fx.remembered_by("sub"), ["sub/two.yaml"]);
    }

    #[tokio::test]
    async fn directly_followed_file_removed_then_recreated() {
        let fx = Fixture::new(&["kube.yaml"]);
        let mut sub = fx.subscribe("file=kube.yaml").await;

        std::fs::remove_file(fx.path("kube.yaml")).unwrap();
        until(&mut sub, |b| b.removed.contains("kube.yaml")).await;
        drain(&mut sub).await;
        assert!(fx.remembered().is_empty());

        write(&fx.path("kube.yaml"), "kind: Agent\nname: back\n");
        let got = until(&mut sub, |b| b.changed.contains("kube.yaml")).await;
        assert!(got.added.is_empty(), "{:?}", got);
        assert!(fx.serves("kube.yaml"));
        assert_eq!(fx.remembered(), ["kube.yaml"]);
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

    /// What a watch remembers goes with the watch, and a later one starts
    /// from the disk: what was made while nothing watched is there as
    /// before when it is edited, and what was removed is new when it comes
    /// back.
    #[tokio::test]
    async fn a_later_watch_starts_from_the_disk() {
        let fx = Fixture::new(&["sub/old.yaml", "sub/stays.yaml", "gone.yaml"]);
        let first = fx.subscribe("dir=sub&file=gone.yaml").await;
        assert_eq!(fx.remembered_by("sub"), ["sub/old.yaml", "sub/stays.yaml"]);
        assert_eq!(fx.remembered_by(""), ["gone.yaml"]);
        drop(first);
        assert!(fx.manager.watched().is_empty());
        assert!(fx.remembered().is_empty());

        // Nobody watches.
        write(&fx.path("sub/new.yaml"), "kind: Agent\nname: new\n");
        write(&fx.path("lone.yaml"), "kind: Agent\nname: lone\n");
        std::fs::remove_file(fx.path("sub/old.yaml")).unwrap();
        std::fs::remove_file(fx.path("gone.yaml")).unwrap();
        // Served all the same: every read looks at the disk.
        assert!(fx.serves("sub/new.yaml") && !fx.serves("sub/old.yaml"));
        // Let the disk's word of that pass before anything watches again.
        tokio::time::sleep(Duration::from_millis(500)).await;

        let mut sub = fx.subscribe("dir=sub&file=lone.yaml&file=gone.yaml").await;
        assert_eq!(fx.remembered_by("sub"), ["sub/new.yaml", "sub/stays.yaml"]);
        assert_eq!(fx.remembered_by(""), ["lone.yaml"]);

        // The one made is there as before, and the one removed is new.
        write(&fx.path("sub/new.yaml"), EDITED);
        write(&fx.path("sub/old.yaml"), EDITED);
        let got = heard(&mut sub, |b| {
            b.changed.contains("sub/new.yaml") && b.added.contains("sub/old.yaml")
        })
        .await;
        assert_eq!(got.added, set(&["sub/old.yaml"]));
        assert!(got.removed.is_empty(), "{:?}", got);

        // Their later removal is reported, since the watches remember them.
        std::fs::remove_file(fx.path("sub/new.yaml")).unwrap();
        std::fs::remove_file(fx.path("lone.yaml")).unwrap();
        let got = until(&mut sub, |b| b.removed.len() == 2).await;
        assert_eq!(got.removed, set(&["lone.yaml", "sub/new.yaml"]));
    }

    /// A watch that goes from one directory to the tree below it takes the
    /// rest of the tree then, and one that goes back keeps only the one
    /// directory's.
    #[tokio::test]
    async fn a_watch_that_comes_to_cover_the_tree_takes_the_rest_of_it() {
        let fx = Fixture::new(&["sub/a.yaml", "sub/b.yaml", "sub/deep/c.yaml"]);
        let file = fx.subscribe("file=sub/a.yaml").await;
        assert_eq!(fx.manager.watched(), vec![(fx.base().join("sub"), false)]);
        assert_eq!(fx.remembered_by("sub"), ["sub/a.yaml", "sub/b.yaml"]);
        // Made where the watch does not look.
        write(&fx.path("sub/deep/er/d.yaml"), EDITED);

        let mut whole = fx.subscribe("dir=sub").await;
        assert_eq!(fx.manager.watched(), vec![(fx.base().join("sub"), true)]);
        let deep = ["sub/deep/c.yaml", "sub/deep/er/d.yaml"];
        assert_eq!(
            fx.remembered_by("sub"),
            ["sub/a.yaml", "sub/b.yaml", deep[0], deep[1]]
        );

        // So each contract under a directory that goes is reported.
        std::fs::remove_dir_all(fx.path("sub/deep")).unwrap();
        let got = heard(&mut whole, |b| b.removed.len() == 2).await;
        assert_eq!(got.removed, set(&deep));
        // Nothing is new. (The disk may speak late of a file made before
        // the watch covered it: it is remembered by then, so that is a
        // change, and nothing is asked of `changed` here.)
        assert!(got.added.is_empty(), "{:?}", got);

        // Back to the one directory.
        write(&fx.path("sub/deep/again.yaml"), EDITED);
        until(&mut whole, |b| b.added.contains("sub/deep/again.yaml")).await;
        drop(whole);
        assert_eq!(fx.manager.watched(), vec![(fx.base().join("sub"), false)]);
        assert_eq!(fx.remembered_by("sub"), ["sub/a.yaml", "sub/b.yaml"]);
        drop(file);
        assert!(fx.remembered().is_empty());
    }

    /// Where events were lost, given to the watcher directly: under every
    /// watch, what came and what went is reported, and every other contract
    /// remembered is changed. Real events arrive as well, and the disk may
    /// still speak of the files the fixture made, so only what cannot come
    /// of those is asked exactly.
    #[tokio::test]
    async fn a_rescan_reports_what_came_what_went_and_the_rest_as_changed() {
        let files = ["sub/a.yaml", "sub/b.yaml", "sub/deep/c.yaml", "other/x.yaml"];
        let fx = Fixture::new(&files);
        let mut whole = fx.subscribe("dir=sub").await;
        let mut other = fx.subscribe("dir=other").await;
        // Under `other`, what no event of the operating system's can say:
        // forgotten on disk, remembered here.
        let ghost = contract("other/ghost.yaml");
        for root in fx.manager.shared.lock().roots.values_mut() {
            if root.name.as_str() == "other" {
                root.seen.insert(ghost.clone());
            }
        }

        std::fs::remove_file(fx.path("sub/a.yaml")).unwrap();
        write(&fx.path("sub/new.yaml"), EDITED);
        fx.manager.shared.rescan().await;

        let rest = set(&["sub/b.yaml", "sub/deep/c.yaml"]);
        let got = heard(&mut whole, |b| {
            b.changed.is_superset(&rest)
                && b.removed.contains("sub/a.yaml")
                && b.added.contains("sub/new.yaml")
        })
        .await;
        assert_eq!(got.removed, set(&["sub/a.yaml"]));
        assert_eq!(got.added, set(&["sub/new.yaml"]));
        assert!(got.changed.is_superset(&rest), "{:?}", got);
        assert_eq!(
            fx.remembered_by("sub"),
            ["sub/b.yaml", "sub/deep/c.yaml", "sub/new.yaml"]
        );

        // Every watch was looked at: the one on `other` too, where nothing
        // happened that an event told of.
        let got = heard(&mut other, |b| {
            b.removed.contains("other/ghost.yaml") && b.changed.contains("other/x.yaml")
        })
        .await;
        assert_eq!(got.removed, set(&["other/ghost.yaml"]));
        assert_eq!(got.changed, set(&["other/x.yaml"]));
        assert!(got.added.is_empty(), "{:?}", got);
        assert_eq!(fx.remembered_by("other"), ["other/x.yaml"]);
    }

    /// An event the operating system did not give, given to `dispatch`
    /// directly: a watched directory an event names is compared with what
    /// is remembered, so what went from it unheard is reported. (That what
    /// is there as before is not reported is asked without the operating
    /// system, in `a_directory_an_event_names_is_compared_both_ways`: here
    /// the disk may still speak of the files the fixture made.)
    #[tokio::test]
    async fn dispatch_compares_a_watched_directory_an_event_names() {
        let fx = Fixture::new(&["sub/a.yaml", "sub/b.yaml"]);
        let mut whole = fx.subscribe("dir=sub").await;
        // As if the watch had missed it: forgotten on disk, remembered here.
        let ghost = contract("sub/ghost.yaml");
        for root in fx.manager.shared.lock().roots.values_mut() {
            root.seen.insert(ghost.clone());
        }

        fx.manager.shared.dispatch(vec![fx.base().join("sub")]).await;
        let got = heard(&mut whole, |b| !b.removed.is_empty()).await;
        assert_eq!(got.removed, set(&["sub/ghost.yaml"]));
        assert!(got.added.is_empty(), "{:?}", got);
        assert_eq!(fx.remembered_by("sub"), ["sub/a.yaml", "sub/b.yaml"]);
    }

    /// A watch whose directory could not be walked when it was taken is
    /// taken all the same, and remembers nothing until it hears.
    #[tokio::test]
    #[cfg(unix)]
    async fn a_watch_is_taken_when_its_tree_cannot_be_walked() {
        let fx = Fixture::new(&["sub/a.yaml", "sub/closed/b.yaml"]);
        let Some(closed) = Closed::new(fx.path("sub/closed"), 0o000) else {
            return;
        };
        let taken = fx.manager.subscribe(fx.follow("dir=sub")).await;
        let mut sub = taken.expect("a subscription");
        // Asked before this test waits for anything, so before a batch can
        // be applied: the disk may still speak of the files the fixture
        // made, and a contract it names is remembered from then on.
        assert_eq!(fx.manager.watched(), vec![(fx.base().join("sub"), true)]);
        assert!(fx.remembered_by("sub").is_empty());
        tokio::time::sleep(Duration::from_millis(300)).await;

        drop(closed);
        write(&fx.path("sub/a.yaml"), EDITED);
        let got = until(&mut sub, |b| b.added.contains("sub/a.yaml")).await;
        assert!(got.removed.is_empty(), "{:?}", got);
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
        println!("this file system does not tell case apart: the test applies");
        // Which spellings are refused is the store's to test: here, one
        // followed file and one followed directory, for the two questions a
        // subscription asks of it.
        for (query, sentence) in [
            (
                "file=sub/One.yaml",
                "'sub/One.yaml' is spelled 'sub/one.yaml' on disk",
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
        // Nothing is remembered under any spelling: no watch was taken.
        assert!(fx.remembered().is_empty());

        // As the disk spells it, the directory is followed, under its one
        // name.
        let mut whole = fx.subscribe("dir=sub").await;
        let mut file = fx.subscribe("file=sub/one.yaml").await;
        assert_eq!(fx.manager.watched(), vec![(fx.base().join("sub"), true)]);
        assert_eq!(fx.remembered(), ["sub/deep/two.yaml", "sub/one.yaml"]);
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
        assert_eq!(fx.on_disk(), ["low/b.yaml"]);

        let capital = "has a capital letter, and this server takes lowercase names";
        for (query, path) in [("dir=Caps", "Caps"), ("file=Upper.yaml", "Upper.yaml")] {
            let refused = FollowSet::from_query(query, NameMode::Lowercase).unwrap_err();
            assert_eq!(refused.to_string(), format!("'{}' {}", path, capital));
        }

        let mut sub = fx.subscribe("dir=").await;
        assert_eq!(fx.remembered(), ["low/b.yaml"]);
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
        assert_eq!(fx.remembered(), ["low/b.yaml"]);

        // A directory with a capital that goes away takes nothing with it.
        std::fs::remove_dir_all(fx.path("Caps")).unwrap();
        std::fs::remove_file(fx.path("low/b.yaml")).unwrap();
        let got = heard(&mut sub, |b| !b.removed.is_empty()).await;
        assert_eq!(got.removed, set(&["low/b.yaml"]));
        assert!(got.added.is_empty(), "{:?}", got);
        assert!(got.changed.is_subset(&set(&["low/b.yaml"])), "{:?}", got);
    }

    /// The watches remember no spelling the disk does not have: every
    /// contract one remembers is one a request reaches.
    fn assert_what_is_remembered_is_spelled_as_the_disk(fx: &Fixture) {
        for remembered in fx.remembered() {
            let path = DirPath::parse(&remembered, fx.store.name_mode()).expect("a path");
            let reached = fx.store.reach(&path);
            assert!(
                matches!(reached, Ok(There::File)),
                "{}: {:?}",
                remembered,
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
        println!("this file system does not tell case apart: the test applies");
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

        // What is remembered is what was heard: the old spelling is
        // forgotten, and the new one is there only if the disk named it.
        let mut expected: Vec<String> = to_whole.added.iter().cloned().collect();
        expected.push("other.yaml".to_string());
        assert_eq!(fx.remembered(), expected);
        assert_what_is_remembered_is_spelled_as_the_disk(&fx);
        assert!(!fx.serves("ok.yaml"));

        // A later write to it is not heard under the old spelling either.
        write(&fx.path("OK.yaml"), EDITED);
        write(&fx.path("other.yaml"), EDITED);
        for sub in [&mut whole, &mut file] {
            let got = drain(sub).await;
            assert_nothing_new_under(&got, "ok.yaml");
            assert!(got.removed.is_empty(), "{:?}", got);
        }
        assert_what_is_remembered_is_spelled_as_the_disk(&fx);
    }

    #[tokio::test]
    async fn a_file_renamed_in_case_alone_is_removed_as_written() {
        a_file_renamed_in_case_alone_is_removed(NameMode::AsWritten).await;
    }

    #[tokio::test]
    async fn a_file_renamed_in_case_alone_is_removed_in_lowercase_mode() {
        a_file_renamed_in_case_alone_is_removed(NameMode::Lowercase).await;
    }

    /// `mv low Low`: every contract remembered under `low/` is removed, for
    /// whoever follows the directory above it, the directory itself, or a
    /// file in it.
    #[tokio::test]
    async fn a_directory_renamed_in_case_alone_takes_its_contracts_with_it() {
        let fx = Fixture::new(&["low/b.yaml", "low/c.yaml", "other.yaml"]);
        if tells_case_apart(fx.dir.path()) {
            println!("this file system tells case apart: the test does not apply");
            return;
        }
        println!("this file system does not tell case apart: the test applies");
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
        assert_what_is_remembered_is_spelled_as_the_disk(&fx);
        let remembered = fx.remembered();
        assert!(
            !remembered.iter().any(|path| path.starts_with("low/")),
            "{:?}",
            remembered
        );
        assert!(fx.remembered_by("low").is_empty());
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
        println!("this file system does not tell case apart: the test applies");
        let mut file = fx.subscribe("file=low/b.yaml").await;
        assert_eq!(fx.remembered(), ["low/b.yaml", "low/c.yaml"]);
        std::fs::rename(fx.path("low"), fx.path("Low")).unwrap();
        let got = heard(&mut file, |b| b.removed.contains("low/b.yaml")).await;
        assert_eq!(got.removed, set(&["low/b.yaml"]));
        assert!(got.added.is_empty() && got.changed.is_empty(), "{:?}", got);
        assert!(fx.remembered().is_empty());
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
        println!("this file system does not tell case apart: the test applies");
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

        assert_what_is_remembered_is_spelled_as_the_disk(&fx);
        let remembered = fx.remembered();
        assert!(
            !remembered.iter().any(|path| path.starts_with("sub/")),
            "{:?}",
            remembered
        );
        assert!(
            remembered.contains(&"beside.yaml".to_string()),
            "{:?}",
            remembered
        );
    }

    /// What a batch comes to, without the operating system: the paths a
    /// rename in case alone may name, old spelling and new, asked of one run
    /// of questions.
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
        println!("this file system does not tell case apart: the test applies");
        for mode in [NameMode::AsWritten, NameMode::Lowercase] {
            let mut watching = Remembering::new(dir.path(), mode, &[("", true)]);
            for (from, to) in [("ok.yaml", "OK.yaml"), ("low", "Low"), ("sub", "Sub")] {
                std::fs::rename(dir.path().join(from), dir.path().join(to)).unwrap();
            }
            write(&dir.path().join("Sub/new.yaml"), EDITED);

            let store = watching.store.clone();
            let mut asking = store.asking();
            let mut see = |relative: &str| watching.hear_in(&mut asking, &[relative]);
            // The old spellings: what was remembered is removed, and what
            // was not is nothing.
            assert_eq!(see("ok.yaml"), came(&[], &[], &["ok.yaml"]));
            assert_eq!(see("low"), came(&[], &[], &["low/b.yaml", "low/c.yaml"]));
            assert_eq!(see("sub/new.yaml"), Came::default());
            assert_eq!(see("sub/a.yaml"), came(&[], &[], &["sub/a.yaml"]));
            assert_eq!(see("sub"), Came::default());
            // The new ones: taken as written, passed by in lowercase mode.
            let renamed = see("OK.yaml");
            let moved = see("Sub");
            match mode {
                NameMode::AsWritten => {
                    assert_eq!(renamed, came(&["OK.yaml"], &[], &[]));
                    assert_eq!(moved, came(&["Sub/a.yaml", "Sub/new.yaml"], &[], &[]));
                }
                NameMode::Lowercase => {
                    assert_eq!((renamed, moved), (Came::default(), Came::default()));
                    assert!(watching.remembered_by("").is_empty());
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
        let mut watching = Remembering::new(dir.path(), NameMode::AsWritten, &[("", true)]);
        for name in &names[100..] {
            std::fs::remove_file(dir.path().join(name)).unwrap();
        }
        write(&dir.path().join("d/new.yaml"), EDITED);
        write(&dir.path().join("d/deep/in.yaml"), EDITED);

        let store = watching.store.clone();
        let mut asking = store.asking();
        let mut seen: Vec<&str> = names.iter().map(String::as_str).collect();
        seen.extend(["d/new.yaml", "d/deep"]);
        let came = watching.hear_in(&mut asking, &seen);
        assert_eq!(
            (came.added.len(), came.changed.len(), came.removed.len()),
            (2, 100, 100)
        );
        // The base directory's, for `d`, and `d`'s, for all that is in it.
        // (A walk of `d/deep` lists it for itself: that is the walk, not the
        // guard.)
        assert_eq!(asking.listings_read(), 2);
        assert_eq!(watching.remembered_by("").len(), 102);
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn a_subscription_through_a_link_is_refused_and_takes_no_watch() {
        let fx = Fixture::new(&["real/a.yaml", "b.yaml"]);
        symlink("real", fx.path("linked"));
        symlink("b.yaml", fx.path("link.yaml"));

        // Where a link can be is the store's to test: here, one followed
        // directory and one followed file, for the two questions a
        // subscription asks of it.
        for (query, link) in [
            ("dir=linked", "linked"),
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
        assert_eq!(fx.remembered_by("sub"), ["sub/one.yaml", "sub/two.yaml"]);

        // A link that takes a contract's place: the contract is gone.
        std::fs::remove_file(fx.path("sub/one.yaml")).unwrap();
        symlink("../target.yaml", fx.path("sub/one.yaml"));
        let got = until(&mut sub, |b| b.removed.contains("sub/one.yaml")).await;
        assert!(got.added.is_empty(), "{:?}", got);
        assert!(!fx.serves("sub/one.yaml"));
        assert_eq!(fx.remembered_by("sub"), ["sub/two.yaml"]);
    }

    /// A directory with contracts is removed while followed, and each is
    /// reported: the watch remembers them, for the disk no longer can say.
    #[tokio::test]
    async fn removing_a_followed_directory_removes_its_contracts() {
        let fx = Fixture::new(&["sub/one.yaml", "sub/deep/two.yaml", "other.yaml"]);
        let mut sub = fx.subscribe("dir=sub").await;
        assert_eq!(fx.remembered(), ["sub/deep/two.yaml", "sub/one.yaml"]);

        std::fs::remove_dir_all(fx.path("sub")).unwrap();
        let got = until(&mut sub, |b| b.removed.len() == 2).await;
        assert_eq!(got.removed, set(&["sub/deep/two.yaml", "sub/one.yaml"]));
        assert!(got.added.is_empty() && got.changed.is_empty(), "{:?}", got);
        assert!(fx.remembered().is_empty());
        assert_eq!(fx.on_disk(), ["other.yaml"]);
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
        assert!(fx.remembered().is_empty());
    }

    /// A directory named like a contract, removed while followed: each
    /// contract under it is reported.
    #[tokio::test]
    async fn removing_a_directory_named_like_a_contract_removes_its_contracts() {
        let fx = Fixture::new(&["x.yaml/in.yaml", "x.yaml/deep/two.yaml", "other.yaml"]);
        let mut sub = fx.subscribe("dir=").await;

        std::fs::remove_dir_all(fx.path("x.yaml")).unwrap();
        let got = heard(&mut sub, |b| b.removed.len() == 2).await;
        assert_eq!(got.removed, set(&["x.yaml/deep/two.yaml", "x.yaml/in.yaml"]));
        // Nothing is new. The disk may still speak of a file the fixture
        // made, which is a change, so nothing is asked of `changed`.
        assert!(got.added.is_empty(), "{:?}", got);
        assert_eq!(fx.remembered(), ["other.yaml"]);
    }

    /// A directory is moved away and back, with one follower of a file in it
    /// and one of a directory below: each hears of its own go and come back.
    #[tokio::test]
    async fn a_directory_moved_away_and_back_is_heard_by_a_follower_below_it() {
        let fx = Fixture::new(&["x/top.yaml", "x/sub/b.yaml", "x/sub/deep/c.yaml"]);
        let mut file = fx.subscribe("file=x/top.yaml").await;
        let mut below = fx.subscribe("dir=x/sub").await;
        let in_sub = set(&["x/sub/b.yaml", "x/sub/deep/c.yaml"]);

        std::fs::rename(fx.path("x"), fx.path("away")).unwrap();
        until(&mut file, |b| b.removed.contains("x/top.yaml")).await;
        until(&mut below, |b| b.removed == in_sub).await;

        std::fs::rename(fx.path("away"), fx.path("x")).unwrap();
        // A followed file that comes back is a change to it.
        until(&mut file, |b| b.changed.contains("x/top.yaml")).await;
        until(&mut below, |b| b.added == in_sub).await;
        assert_eq!(fx.remembered_by("x"), ["x/top.yaml"]);
        assert_eq!(fx.remembered_by("x/sub"), ["x/sub/b.yaml", "x/sub/deep/c.yaml"]);
    }
}
