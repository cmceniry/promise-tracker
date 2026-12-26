//! The contract store: contracts as files below a base directory.
//!
//! A [`Store`] answers three questions and keeps nothing between them
//! (`docs/design/contract-store.md`, "The interface"): what a path holds
//! ([`Store::get`]), save this text here ([`Store::write`]), and what
//! contracts are under this directory ([`Store::walk`]). It reads the disk
//! each time it is asked. Three smaller calls are for a watcher, which
//! hears of paths from the operating system and not from a walk: what is at
//! a path, with nothing read ([`Store::look`]), what a walk would say of one
//! path ([`Store::passed_by`]), and where a directory is on disk, as the
//! disk spells it ([`Store::directory_on_disk`]), which is the one place a
//! path below the base directory is handed out.
//!
//! Every call takes a path that has been through the one name rule
//! (`promise_tracker::contract_path`), and every name on disk is asked the
//! same rule before it is listed or gone into.
//!
//! **No link is followed.** The base directory may be a link, and is resolved
//! once, in [`Store::open`]. Every look at a path below it is one that does
//! not follow. A link is passed by when reading, and a write over or through
//! one is refused.
//!
//! One function says what a name in a directory is (`Store::entry`), and one
//! reads a directory through it (`Store::entries`). The walk goes down
//! through that, and the listing [`Store::get`] gives is the same, one level
//! deep ([`Store::list`] gives that listing alone). One function goes down to
//! a path (`Store::at`), under
//! [`Store::look`] and so under [`Store::get`] and [`Store::walk`].
//!
//! A failure of the disk names the path from the base directory, never where
//! the base directory is: its sentence may reach a client.

use anyhow::Context;
use promise_tracker::contract_path::{ContractPath, DirPath, NameMode, NotAPath};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs::{FileType, Metadata};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

/// A walk goes into no directory nested deeper than this below the base
/// directory. With no link followed it counts real directories, so it is a
/// backstop and no more.
const MAX_DEPTH: usize = 64;

/// What an entry of a directory is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryType {
    Directory,
    Contract,
}

/// One entry of a directory: a contract, or a directory in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryEntry {
    pub name: String,
    #[serde(rename = "type")]
    pub entry_type: EntryType,
}

/// What [`Store::get`] found at a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// A contract, and its text.
    Contract(String),
    /// A directory, and the directories and contracts directly in it that the
    /// name rule accepts, sorted by name. Hidden names and links are left
    /// out. A directory with nothing in it is still listed.
    Directory(Vec<DirectoryEntry>),
    /// Nothing the store gives: nothing is there, a file is on the way, or
    /// what is there is neither a directory nor a file at a contract path.
    Nothing,
}

/// What [`Store::look`] saw at a path, with nothing read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum There {
    /// Nothing the store gives: what [`Found::Nothing`] is.
    Nothing,
    /// A file, at a contract path. It may not be one that reads.
    File,
    /// A real directory.
    Directory,
}

/// Why a request was refused. Its `Display` is the reason alone; a caller
/// gives it a status and puts its own words before it.
#[derive(Debug)]
pub enum Refused {
    /// The name is not a contract path, or not a directory path.
    NotAPath(NotAPath),
    /// The path named is a link. Nothing was read, made or written.
    Link(String),
    /// The path named is on the way to the contract and is not a directory.
    /// Nothing was made or written.
    NotADirectory(String),
    /// The disk failed. The sentence says what was being done, to which
    /// path from the base directory, and what the disk said.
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

/// Why a walk passed something by. Its `Display` ends the sentence a caller
/// says: `Passing by 'PATH': REASON`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// The name rule refuses the name.
    Name(NotAPath),
    /// It is a link, to anything.
    Link,
    /// It is a directory nested deeper than 64 below the base directory:
    /// its path has more than 64 segments.
    TooDeep,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Reason::Name(reason) => write!(f, "{}", reason),
            Reason::Link => write!(f, "it is a link"),
            Reason::TooDeep => write!(f, "it is nested deeper than {} directories", MAX_DEPTH),
        }
    }
}

/// Something on disk a walk did not take or go into, and says so
/// (`docs/design/contract-store.md`, "Saying what is passed by").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassedBy {
    /// Where it is, from the base directory, as the disk spells it.
    pub path: String,
    pub reason: Reason,
}

/// What [`Store::walk`] found under a directory. The walk says nothing
/// itself; its caller says what was passed by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Walked {
    /// The contract paths, sorted.
    pub contracts: Vec<ContractPath>,
    /// What was passed by and is said, in path order. A hidden name, and a
    /// file that does not end in `.yaml` or `.yml`, is passed by and is not
    /// here.
    pub passed_by: Vec<PassedBy>,
}

/// What one name in a directory is to the store. A name it passes by without
/// a word is none of these.
enum Entry {
    Directory(DirPath),
    Contract(ContractPath),
    PassedBy(PassedBy),
}

/// A failure of the disk as a refusal: `Failed to DOING 'PATH': DETAIL`,
/// where `relative` is the path from the base directory and the detail is
/// the disk's own. The disk's error stays underneath for a caller that wants
/// its kind.
fn disk(doing: &str, relative: &str, e: std::io::Error) -> Refused {
    let sentence = if relative.is_empty() {
        format!("Failed to {} the base directory: {}", doing, e)
    } else {
        format!("Failed to {} '{}': {}", doing, relative, e)
    };
    Refused::Disk(anyhow::Error::new(e).context(sentence))
}

/// The name a directory has for `asked`, given the names it lists: `asked`
/// itself when the listing holds it, else the one listed name that differs
/// from it only in the case of ASCII letters. With no such name, or with
/// several, there is no one spelling to take, and it is `asked`.
///
/// Where a file system does not tell case apart, a name answers under every
/// spelling, and this says which one the disk has.
fn spelling_on_disk<'a>(asked: &'a str, listed: &'a [String]) -> &'a str {
    if listed.iter().any(|name| name == asked) {
        return asked;
    }
    let mut others = listed
        .iter()
        .filter(|name| name.eq_ignore_ascii_case(asked));
    match (others.next(), others.next()) {
        (Some(only), None) => only,
        _ => asked,
    }
}

/// How to open the file at `path` itself. On Unix the open fails when a link
/// is there, so one put there after it was looked at is not gone through.
fn no_follow() -> std::fs::OpenOptions {
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
    options
}

/// The text of the file at `path`.
fn read_no_follow(path: &Path) -> std::io::Result<String> {
    let mut text = String::new();
    no_follow()
        .read(true)
        .open(path)?
        .read_to_string(&mut text)?;
    Ok(text)
}

/// Write `content` to `path`, making the file if there is none.
fn write_no_follow(path: &Path, content: &str) -> std::io::Result<()> {
    let mut options = no_follow();
    options.write(true).create(true).truncate(true);
    options.open(path)?.write_all(content.as_bytes())
}

/// The contracts below one base directory.
#[derive(Debug, Clone)]
pub struct Store {
    /// Resolved when the store was opened, so it is a link nowhere.
    base_dir: PathBuf,
    names: NameMode,
}

impl Store {
    /// The store of the contracts below `base_dir`, with names taken in
    /// `names`. The base directory may be a link, or be reached through one:
    /// it is resolved here, once, and nothing below it ever is.
    pub fn open(base_dir: impl AsRef<Path>, names: NameMode) -> anyhow::Result<Store> {
        let base_dir = base_dir
            .as_ref()
            .canonicalize()
            .context("Failed to canonicalize base directory")?;
        let found = std::fs::symlink_metadata(&base_dir)
            .with_context(|| format!("Failed to look at: {:?}", base_dir))?;
        if !found.is_dir() {
            anyhow::bail!("Base directory is not a directory: {:?}", base_dir);
        }
        Ok(Store { base_dir, names })
    }

    /// The name mode every path given to this store is parsed in.
    pub fn name_mode(&self) -> NameMode {
        self.names
    }

    /// Where `path` (relative) is on disk.
    fn on_disk(&self, path: &str) -> PathBuf {
        if path.is_empty() {
            self.base_dir.clone()
        } else {
            self.base_dir.join(path)
        }
    }

    /// What is at the one place `relative`, without following a link there.
    /// `None` when nothing is.
    fn lstat(&self, relative: &str) -> Result<Option<Metadata>, Refused> {
        match std::fs::symlink_metadata(self.on_disk(relative)) {
            Ok(found) => Ok(Some(found)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(disk("look at", relative, e)),
        }
    }

    /// What is at `path`, gone down to a segment at a time with a look at
    /// each that does not follow. `None` when nothing is there, or something
    /// on the way is not a directory. A link, on the way or at the path
    /// itself, is refused.
    fn at(&self, path: &DirPath) -> Result<Option<Metadata>, Refused> {
        if path.is_root() {
            return self.lstat("");
        }
        let mut last = None;
        for segment in path.way_down() {
            if last
                .as_ref()
                .is_some_and(|above: &Metadata| !above.is_dir())
            {
                return Ok(None);
            }
            let Some(found) = self.lstat(segment)? else {
                return Ok(None);
            };
            if found.is_symlink() {
                return Err(Refused::Link(segment.to_string()));
            }
            last = Some(found);
        }
        Ok(last)
    }

    /// What is at `path`, with nothing read: no file's text and no
    /// directory's listing, only a look at each segment on the way down that
    /// does not follow. What [`Store::get`] would give, without giving it.
    ///
    /// A file is [`There::File`] only when the path is a contract path too.
    /// A file on the way is [`There::Nothing`]. A link at the path, or on the
    /// way to it, is refused ([`Refused::Link`], holding the path of the
    /// link).
    pub fn look(&self, path: &DirPath) -> Result<There, Refused> {
        let Some(found) = self.at(path)? else {
            return Ok(There::Nothing);
        };
        Ok(if found.is_dir() {
            There::Directory
        } else if found.is_file() && path.as_contract().is_ok() {
            There::File
        } else {
            There::Nothing
        })
    }

    /// What `path` holds: one look at the disk, and one reading of what is
    /// there.
    ///
    /// It takes the wider of the two path types because the name cannot say
    /// which will be found. A file is given only when the path is a contract
    /// path too, so `notes.txt` on disk is [`Found::Nothing`]. A link at the
    /// path, or on the way to it, is refused ([`Refused::Link`], holding the
    /// path of the link).
    pub fn get(&self, path: &DirPath) -> Result<Found, Refused> {
        match self.look(path)? {
            There::Nothing => Ok(Found::Nothing),
            There::Directory => Ok(Found::Directory(self.listed(path)?)),
            There::File => match read_no_follow(&self.on_disk(path.as_str())) {
                Ok(text) => Ok(Found::Contract(text)),
                // Gone since it was looked at.
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(Found::Nothing),
                Err(e) => Err(disk("read", path.as_str(), e)),
            },
        }
    }

    /// The listing of `dir` when a directory is there, and `None` when
    /// anything else is: one look, and no file read. For a caller that asks
    /// only for a directory, where [`Store::get`] would read a contract's
    /// text to have it dropped.
    pub fn list(&self, dir: &DirPath) -> Result<Option<Vec<DirectoryEntry>>, Refused> {
        match self.look(dir)? {
            There::Directory => self.listed(dir).map(Some),
            There::Nothing | There::File => Ok(None),
        }
    }

    /// What a listing of `dir` shows: the directories and the contracts.
    /// What is passed by is left out and nothing is said of it: every
    /// listing would say it again.
    fn listed(&self, dir: &DirPath) -> Result<Vec<DirectoryEntry>, Refused> {
        let listed = self.entries(dir)?.into_iter().filter_map(|(name, entry)| {
            let entry_type = match entry {
                Entry::Directory(_) => EntryType::Directory,
                Entry::Contract(_) => EntryType::Contract,
                Entry::PassedBy(_) => return None,
            };
            Some(DirectoryEntry { name, entry_type })
        });
        Ok(listed.collect())
    }

    /// Save `text` at `contract`, making real directories as needed. Nothing
    /// is written over or through a link, and a refusal leaves nothing
    /// behind.
    pub fn write(&self, contract: &ContractPath, text: &str) -> Result<(), Refused> {
        // Look at each directory on the way, then the file, before making
        // anything: a refusal leaves nothing behind. One at a time, so a way
        // too long for the disk stops at the first name it will not take.
        let way = contract.dir();
        let mut missing_dirs = Vec::new();
        for dir in way.way_down() {
            match self.lstat(dir)? {
                Some(found) if found.is_symlink() => {
                    return Err(Refused::Link(dir.to_string()));
                }
                Some(found) if !found.is_dir() => {
                    return Err(Refused::NotADirectory(dir.to_string()));
                }
                Some(_) => {}
                None => missing_dirs.push(dir),
            }
        }
        if self
            .lstat(contract.as_str())?
            .is_some_and(|found| found.is_symlink())
        {
            return Err(Refused::Link(contract.to_string()));
        }

        for dir in missing_dirs {
            std::fs::create_dir(self.on_disk(dir)).map_err(|e| disk("create directory", dir, e))?;
        }
        write_no_follow(&self.on_disk(contract.as_str()), text)
            .map_err(|e| disk("write", contract.as_str(), e))
    }

    /// The contract paths under `dir`, at any depth, and beside them what was
    /// passed by and is said: a link, a directory or a `.yaml`/`.yml` file
    /// whose name the rule refuses, and a directory nested deeper than 64.
    /// Nothing is logged here.
    ///
    /// A directory that is not there, or where a file is, gives nothing. One
    /// with a link on the way to it is refused as a link. One that is there
    /// and cannot be read, at any depth, is an error.
    pub fn walk(&self, dir: &DirPath) -> Result<Walked, Refused> {
        let mut walked = Walked::default();
        if self.look(dir)? == There::Directory {
            self.walk_into(dir, &mut walked)?;
            walked.contracts.sort();
            walked.passed_by.sort_by(|a, b| a.path.cmp(&b.path));
        }
        Ok(walked)
    }

    fn walk_into(&self, dir: &DirPath, walked: &mut Walked) -> Result<(), Refused> {
        if dir.way_down().count() > MAX_DEPTH {
            walked.passed_by.push(PassedBy {
                path: dir.to_string(),
                reason: Reason::TooDeep,
            });
            return Ok(());
        }
        for (_, entry) in self.entries(dir)? {
            match entry {
                Entry::Directory(child) => self.walk_into(&child, walked)?,
                Entry::Contract(contract) => walked.contracts.push(contract),
                Entry::PassedBy(passed) => walked.passed_by.push(passed),
            }
        }
        Ok(())
    }

    /// Where the directory `dir` is on disk, as the disk spells it, when a
    /// real directory is there with no link on the way to it. `None` when
    /// nothing is there, or what is there or on the way is not a directory.
    /// A link, on the way or at the path itself, is refused.
    ///
    /// For taking a watch: the watcher must hand the operating system a
    /// path, and is told of changes under the disk's spelling of it. Where
    /// the file system does not tell case apart, `dir` may be spelled another
    /// way than the disk has it, so each segment is given the spelling its
    /// directory lists (`spelling_on_disk`). That costs a listing a segment,
    /// which [`Store::look`] does not. A directory that may be gone through
    /// and not listed gives no spelling, and the segment in it stays as
    /// asked: the look found it by that name.
    pub fn directory_on_disk(&self, dir: &DirPath) -> Result<Option<PathBuf>, Refused> {
        if self.look(dir)? != There::Directory {
            return Ok(None);
        }
        let mut on_disk = self.base_dir.clone();
        let mut above = "";
        for segment in dir.way_down() {
            let asked = segment.rsplit('/').next().unwrap_or(segment);
            let listed = match std::fs::read_dir(&on_disk) {
                Ok(listing) => {
                    let mut listed = Vec::new();
                    for entry in listing {
                        let entry = entry.map_err(|e| disk("list", above, e))?;
                        listed.push(entry.file_name().to_string_lossy().into_owned());
                    }
                    listed
                }
                // Gone since it was looked at.
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
                Err(e) if e.kind() == ErrorKind::PermissionDenied => Vec::new(),
                Err(e) => return Err(disk("list", above, e)),
            };
            on_disk.push(spelling_on_disk(asked, &listed));
            above = segment;
        }
        Ok(Some(on_disk))
    }

    /// What a walk says of `seen`, a path below the base directory as the
    /// disk spells it: the first thing on the way to it, or at it, that is
    /// there and is a link or has a name the rule refuses, when a walk would
    /// say so. `None` when a walk would take it or pass it by without a word.
    ///
    /// For a caller that hears of a name from the disk and not from a walk:
    /// such a name may be one the rule refuses, which no other call takes.
    pub fn passed_by(&self, seen: &str) -> Option<PassedBy> {
        let mut dir = DirPath::root();
        for name in seen.split('/') {
            if name.is_empty() {
                return None;
            }
            let path = self.on_disk(dir.as_str()).join(name);
            let kind = || std::fs::symlink_metadata(&path).map(|found| found.file_type());
            match self.entry(&dir, name, kind).ok()?? {
                Entry::PassedBy(passed) => return Some(passed),
                Entry::Directory(child) => dir = child,
                Entry::Contract(_) => return None,
            }
        }
        None
    }

    /// What the name `name` in `dir` is: the one place that decides it, for
    /// the walk and the listing alike. `kind` looks at it without following,
    /// and is not asked about a hidden name.
    ///
    /// In this order: a hidden name is passed by without a word, whatever it
    /// is; a link is passed by and said; a directory, or a file ending in
    /// `.yaml` or `.yml`, whose name the rule refuses is passed by and said
    /// (`NotAPath::is_said_of`); a directory is a directory, and a file at a
    /// contract path a contract. Anything else is passed by without a word.
    fn entry(
        &self,
        dir: &DirPath,
        name: &str,
        kind: impl FnOnce() -> std::io::Result<FileType>,
    ) -> std::io::Result<Option<Entry>> {
        let child = dir.child(name, self.names);
        if matches!(child, Err(NotAPath::Hidden(_))) {
            return Ok(None);
        }
        let kind = kind()?;
        let passed_by = |reason| {
            let path = if dir.is_root() {
                name.to_string()
            } else {
                format!("{}/{}", dir, name)
            };
            Some(Entry::PassedBy(PassedBy { path, reason }))
        };
        if kind.is_symlink() {
            return Ok(passed_by(Reason::Link));
        }
        let is_either = kind.is_dir() || kind.is_file();
        Ok(match child {
            Err(reason) if is_either && reason.is_said_of(name, kind.is_dir()) => {
                passed_by(Reason::Name(reason))
            }
            Err(_) => None,
            Ok(child) if kind.is_dir() => Some(Entry::Directory(child)),
            Ok(child) if kind.is_file() => child.as_contract().ok().map(Entry::Contract),
            Ok(_) => None,
        })
    }

    /// What is directly in the real directory `dir`, by name. A name that is
    /// passed by without a word is left out.
    fn entries(&self, dir: &DirPath) -> Result<Vec<(String, Entry)>, Refused> {
        let failed = |e: std::io::Error| disk("list", dir.as_str(), e);
        let listing = match std::fs::read_dir(self.on_disk(dir.as_str())) {
            Ok(listing) => listing,
            // Gone since it was looked at: nothing is in it.
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(failed(e)),
        };

        let mut entries = Vec::new();
        for listed in listing {
            let listed = listed.map_err(failed)?;
            // A name that is not text reads with a character the rule refuses.
            let name = listed.file_name();
            let name = name.to_string_lossy();
            // `file_type` is the entry's own: it does not follow a link.
            match self.entry(dir, &name, || listed.file_type()) {
                Ok(Some(entry)) => entries.push((name.into_owned(), entry)),
                Ok(None) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(failed(e)),
            }
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODE: NameMode = NameMode::AsWritten;
    const TEXT: &str = "kind: Agent\nname: a\n";

    /// A base directory of its own, and the store opened on it. The base
    /// directory is `base` in a temporary one, so a test can put things
    /// beside it.
    struct Fixture {
        temp: tempfile::TempDir,
        store: Store,
    }

    impl Fixture {
        fn new(files: &[&str]) -> Fixture {
            let temp = tempfile::tempdir().expect("temp dir");
            std::fs::create_dir(temp.path().join("base")).expect("base dir");
            let fixture = Fixture {
                store: Store::open(temp.path().join("base"), MODE).expect("store"),
                temp,
            };
            for file in files {
                fixture.put(file, TEXT);
            }
            fixture
        }

        /// Where `relative` is, from the temporary directory.
        fn path(&self, relative: &str) -> PathBuf {
            self.temp.path().join(relative)
        }

        /// Write a file below the temporary directory, with its directories.
        fn put(&self, relative: &str, content: &str) {
            let target = self.path(relative);
            std::fs::create_dir_all(target.parent().unwrap()).expect("create parent");
            std::fs::write(target, content).expect("write");
        }

        fn read(&self, relative: &str) -> String {
            std::fs::read_to_string(self.path(relative)).expect("read")
        }

        #[cfg(unix)]
        fn link(&self, target: &str, relative: &str) {
            std::os::unix::fs::symlink(target, self.path(relative)).expect("link");
        }

        /// The contract paths a walk of `dir` finds.
        fn walked(&self, dir: &str) -> Vec<String> {
            let walked = self.store.walk(&directory(dir)).expect("walk");
            walked.contracts.iter().map(|c| c.to_string()).collect()
        }

        /// What a walk of `dir` passed by, each as `PATH: REASON`.
        fn passed_by(&self, dir: &str) -> Vec<String> {
            let walked = self.store.walk(&directory(dir)).expect("walk");
            walked.passed_by.iter().map(said).collect()
        }

        /// The listing of `dir`, a directory as `NAME/`.
        fn listed(&self, dir: &str) -> Vec<String> {
            match self.store.get(&directory(dir)).expect("get") {
                Found::Directory(entries) => entries
                    .into_iter()
                    .map(|entry| match entry.entry_type {
                        EntryType::Directory => format!("{}/", entry.name),
                        EntryType::Contract => entry.name,
                    })
                    .collect(),
                other => panic!("{:?} is not a directory: {:?}", dir, other),
            }
        }
    }

    fn contract(path: &str) -> ContractPath {
        ContractPath::parse(path, MODE).expect("a contract path")
    }

    fn directory(path: &str) -> DirPath {
        DirPath::parse(path, MODE).expect("a directory path")
    }

    fn said(passed: &PassedBy) -> String {
        format!("{}: {}", passed.path, passed.reason)
    }

    /// The link a call was refused for.
    fn link_of<T: fmt::Debug>(answer: Result<T, Refused>) -> String {
        match answer {
            Err(Refused::Link(path)) => path,
            other => panic!("not refused as a link: {:?}", other),
        }
    }

    const CHARACTER: &str =
        "is not allowed in a contract path, only a-z, A-Z, 0-9, '-', '_' and '.'";

    /// `docs/design/contract-store.md`, "Links": every kind of link gets the
    /// one answer from the walk, a listing and `get`. It is not there.
    #[test]
    #[cfg(unix)]
    fn no_kind_of_link_is_there() {
        let fx = Fixture::new(&[
            "base/plain.yaml",
            "base/real/inside.yaml",
            "outside/secret.yaml",
        ]);
        // To a file, and to a directory, inside the base directory.
        fx.link("plain.yaml", "base/linkfile.yaml");
        fx.link("real", "base/linkdir");
        // Out of it.
        fx.link("../outside/secret.yaml", "base/out.yaml");
        fx.link("../outside", "base/outdir");
        // Ones that loop: back up the tree, and to itself.
        fx.link("..", "base/real/loop");
        fx.link("self.yaml", "base/self.yaml");
        // A broken one.
        fx.link("nowhere.yaml", "base/broken.yaml");
        // A hidden one is passed by without a word, like any hidden name.
        fx.link("real", "base/.hidden");
        let links = [
            "broken.yaml",
            "linkdir",
            "linkfile.yaml",
            "out.yaml",
            "outdir",
            "real/loop",
            "self.yaml",
        ];

        assert_eq!(fx.walked(""), ["plain.yaml", "real/inside.yaml"]);
        let expected: Vec<String> = links
            .iter()
            .map(|link| format!("{}: it is a link", link))
            .collect();
        assert_eq!(fx.passed_by(""), expected);
        assert_eq!(fx.walked("real"), ["real/inside.yaml"]);
        assert_eq!(fx.passed_by("real"), ["real/loop: it is a link"]);

        assert_eq!(fx.listed(""), ["plain.yaml", "real/"]);
        assert_eq!(fx.listed("real"), ["inside.yaml"]);

        // Asked for outright, each is refused, and so is a path through it.
        for link in links {
            assert_eq!(link_of(fx.store.get(&directory(link))), link);
            for below in ["inside.yaml", "real/inside.yaml", "deep/er"] {
                let through = directory(&format!("{}/{}", link, below));
                assert_eq!(link_of(fx.store.get(&through)), link, "{}", through);
            }
            assert_eq!(link_of(fx.store.walk(&directory(link))), link);
            assert_eq!(link_of(fx.store.look(&directory(link))), link);
            let below = format!("{}/x.yaml", link);
            assert_eq!(link_of(fx.store.walk(&directory(&below))), link);
            assert_eq!(link_of(fx.store.write(&contract(&below), "new")), link);
        }
        assert_eq!(fx.read("outside/secret.yaml"), TEXT);
        assert_eq!(fx.read("base/plain.yaml"), TEXT);
    }

    #[test]
    fn a_walk_gives_the_contract_paths_sorted() {
        let fx = Fixture::new(&[
            "base/b.yml",
            "base/a.yaml",
            "base/a/b.yaml",
            "base/sub/deep/c.yaml",
            "base/sub/a.yaml",
            "base/Sub2/z.yaml",
            "base/a.yaml.d/in.yml",
        ]);
        std::fs::create_dir(fx.path("base/empty")).unwrap();
        // By path, which is not the order a walk goes down in.
        assert_eq!(
            fx.walked(""),
            [
                "Sub2/z.yaml",
                "a.yaml",
                "a.yaml.d/in.yml",
                "a/b.yaml",
                "b.yml",
                "sub/a.yaml",
                "sub/deep/c.yaml",
            ]
        );
        assert_eq!(fx.walked("sub"), ["sub/a.yaml", "sub/deep/c.yaml"]);
        assert_eq!(fx.walked("sub/deep"), ["sub/deep/c.yaml"]);
        assert_eq!(fx.walked("empty"), Vec::<String>::new());
        assert_eq!(fx.passed_by(""), Vec::<String>::new());
    }

    /// `docs/design/contract-store.md`, "Saying what is passed by".
    #[test]
    fn a_walk_says_what_it_passes_by_but_for_hidden_names_and_other_files() {
        let fx = Fixture::new(&[
            "base/ok.yaml",
            "base/sub/ok.yml",
            // Said: a contract and a directory the rule refuses.
            "base/a b.yaml",
            "base/my docs/inside.yaml",
            "base/sub/c+d.yml",
            // Not said: hidden names, and files that are not contracts
            // whatever their names.
            "base/.hidden.yaml",
            "base/.hidden dir/inside.yaml",
            "base/.git/config.yaml",
            "base/notes.txt",
            "base/my notes.txt",
            "base/sub/a.YAML",
        ]);
        assert_eq!(fx.walked(""), ["ok.yaml", "sub/ok.yml"]);
        assert_eq!(
            fx.passed_by(""),
            [
                format!("a b.yaml: ' ' {}", CHARACTER),
                format!("my docs: ' ' {}", CHARACTER),
                format!("sub/c+d.yml: '+' {}", CHARACTER),
            ]
        );
        assert_eq!(
            fx.passed_by("sub"),
            [format!("sub/c+d.yml: '+' {}", CHARACTER)]
        );
        assert_eq!(fx.listed(""), ["ok.yaml", "sub/"]);
        assert_eq!(fx.listed("sub"), ["ok.yml"]);
    }

    #[test]
    fn a_walk_goes_no_deeper_than_the_limit() {
        let fx = Fixture::new(&[]);
        let at = |depth: usize| vec!["d"; depth].join("/");
        for depth in [MAX_DEPTH, MAX_DEPTH + 1, MAX_DEPTH + 2] {
            fx.put(&format!("base/{}/a.yaml", at(depth)), TEXT);
        }
        let too_deep = format!(
            "{}: it is nested deeper than 64 directories",
            at(MAX_DEPTH + 1)
        );

        assert_eq!(fx.walked(""), [format!("{}/a.yaml", at(MAX_DEPTH))]);
        assert_eq!(fx.passed_by(""), [too_deep.clone()]);
        // The depth is counted from the base directory, wherever a walk
        // starts.
        assert_eq!(
            fx.walked(&at(MAX_DEPTH)),
            [format!("{}/a.yaml", at(MAX_DEPTH))]
        );
        assert_eq!(fx.walked(&at(MAX_DEPTH + 1)), Vec::<String>::new());
        assert_eq!(fx.passed_by(&at(MAX_DEPTH + 1)), [too_deep]);
    }

    #[test]
    fn a_walk_of_a_directory_that_is_not_there_gives_nothing() {
        let fx = Fixture::new(&["base/a.yaml", "base/sub/b.yaml"]);
        // Nothing there, a file there, and a file on the way.
        for dir in [
            "nope",
            "nope/deeper",
            "a.yaml",
            "a.yaml/deeper",
            "sub/b.yaml",
        ] {
            let walked = fx.store.walk(&directory(dir)).expect("walk");
            assert_eq!(walked, Walked::default(), "{}", dir);
            let there = fx.store.look(&directory(dir)).expect("look");
            assert!(!matches!(there, There::Directory), "{}: {:?}", dir, there);
        }
    }

    /// A directory held at a mode that takes its listing away, and opened
    /// again when this is dropped: an assertion that fails meanwhile leaves
    /// nothing the temporary directory cannot delete.
    #[cfg(unix)]
    struct Closed(PathBuf);

    #[cfg(unix)]
    impl Closed {
        /// Close `path` to `mode`. `None` for whoever may list it all the
        /// same (root): the test has nothing to show there.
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

    #[test]
    #[cfg(unix)]
    fn a_walk_of_a_directory_that_cannot_be_read_is_an_error() {
        let fx = Fixture::new(&["base/a.yaml", "base/sub/closed/b.yaml"]);
        let Some(_closed) = Closed::new(fx.path("base/sub/closed"), 0o000) else {
            return;
        };

        for dir in ["", "sub", "sub/closed"] {
            let walked = fx.store.walk(&directory(dir));
            assert!(
                matches!(walked, Err(Refused::Disk(_))),
                "{}: {:?}",
                dir,
                walked
            );
        }
        let listing = fx.store.get(&directory("sub/closed"));
        assert!(matches!(listing, Err(Refused::Disk(_))), "{:?}", listing);
        // It is there, and its own directory lists it.
        assert_eq!(fx.listed("sub"), ["closed/"]);
    }

    /// A look goes down by name and asks for no listing, so it sees into a
    /// directory that may be gone through and not listed.
    #[test]
    #[cfg(unix)]
    fn a_look_reads_no_listing() {
        let fx = Fixture::new(&["base/sub/quiet/a.yaml", "base/sub/quiet/deep/b.yaml"]);
        let Some(_quiet) = Closed::new(fx.path("base/sub/quiet"), 0o111) else {
            return;
        };
        let look = |path: &str| fx.store.look(&directory(path)).unwrap();
        assert_eq!(look("sub/quiet"), There::Directory);
        assert_eq!(look("sub/quiet/a.yaml"), There::File);
        assert_eq!(look("sub/quiet/deep"), There::Directory);
        assert_eq!(look("sub/quiet/nope.yaml"), There::Nothing);
        assert_eq!(fx.store.passed_by("sub/quiet/a.yaml"), None);

        // What reads a contract reads no listing either.
        let found = fx.store.get(&directory("sub/quiet/a.yaml")).unwrap();
        assert_eq!(found, Found::Contract(TEXT.to_string()));
        assert_eq!(fx.listed("sub/quiet/deep"), ["b.yaml"]);

        // What lists it is refused by the disk.
        let listing = fx.store.get(&directory("sub/quiet"));
        assert!(matches!(listing, Err(Refused::Disk(_))), "{:?}", listing);
        let walked = fx.store.walk(&DirPath::root());
        assert!(matches!(walked, Err(Refused::Disk(_))), "{:?}", walked);

        // A watch can still be taken below it, under the name asked by.
        let on_disk = fx.store.directory_on_disk(&directory("sub/quiet/deep"));
        let base = fx.path("base").canonicalize().unwrap();
        assert_eq!(on_disk.unwrap(), Some(base.join("sub/quiet/deep")));
    }

    #[test]
    fn get_gives_a_contract_a_directory_or_nothing() {
        let fx = Fixture::new(&[
            "base/b.yaml",
            "base/a.yml",
            "base/notes.txt",
            "base/sub/c.yaml",
            "base/sub/notes.txt",
            "base/a.yaml/inside.yaml",
        ]);
        fx.put("base/sub/c.yaml", "the text");
        std::fs::create_dir(fx.path("base/empty")).unwrap();
        let get = |path: &str| fx.store.get(&directory(path)).expect("get");

        assert_eq!(get("sub/c.yaml"), Found::Contract("the text".to_string()));
        assert_eq!(get("a.yml"), Found::Contract(TEXT.to_string()));

        // A directory, with what is directly in it by name. One named as a
        // contract is a directory all the same, and an empty one is listed.
        assert_eq!(fx.listed("sub"), ["c.yaml"]);
        assert_eq!(fx.listed("a.yaml"), ["inside.yaml"]);
        assert_eq!(fx.listed("empty"), Vec::<String>::new());
        // The base directory.
        let root = ["a.yaml/", "a.yml", "b.yaml", "empty/", "sub/"];
        assert_eq!(fx.listed(""), root);

        // Nothing there, a file that is not at a contract path, and a file
        // on the way.
        for nothing in [
            "nope",
            "nope.yaml",
            "sub/nope/c.yaml",
            "notes.txt",
            "sub/notes.txt",
            "b.yaml/c.yaml",
            "notes.txt/deeper/c.yaml",
        ] {
            assert_eq!(get(nothing), Found::Nothing, "{}", nothing);
        }
    }

    #[test]
    fn get_of_a_contract_that_is_not_text_is_a_disk_failure() {
        let fx = Fixture::new(&[]);
        std::fs::write(fx.path("base/a.yaml"), [0xff, 0xfe]).unwrap();
        let found = fx.store.get(&directory("a.yaml"));
        assert!(matches!(found, Err(Refused::Disk(_))), "{:?}", found);
        // The walk and the listing do not read it.
        assert_eq!(fx.walked(""), ["a.yaml"]);
        assert_eq!(fx.listed(""), ["a.yaml"]);
    }

    #[test]
    fn an_entry_is_written_with_its_name_and_type() {
        let fx = Fixture::new(&["base/sub/a.yaml", "base/b.yaml"]);
        let Found::Directory(entries) = fx.store.get(&DirPath::root()).unwrap() else {
            panic!("the base directory is a directory");
        };
        assert_eq!(
            serde_json::to_string(&entries).unwrap(),
            r#"[{"name":"b.yaml","type":"contract"},{"name":"sub","type":"directory"}]"#
        );
    }

    #[test]
    fn a_write_saves_the_text_and_makes_directories() {
        let fx = Fixture::new(&["base/a.yaml"]);
        for path in ["a.yaml", "new/deep/b.yml", "new/c.yaml"] {
            fx.store.write(&contract(path), "saved").expect("write");
            assert_eq!(fx.read(&format!("base/{}", path)), "saved");
            let found = fx.store.get(&directory(path)).unwrap();
            assert_eq!(found, Found::Contract("saved".to_string()));
        }
        assert_eq!(fx.walked(""), ["a.yaml", "new/c.yaml", "new/deep/b.yml"]);
    }

    #[test]
    fn a_write_with_a_file_on_the_way_is_refused() {
        let fx = Fixture::new(&["base/a.yaml"]);
        for path in ["a.yaml/b.yaml", "a.yaml/new/b.yaml"] {
            let refused = fx.store.write(&contract(path), "new");
            assert!(
                matches!(&refused, Err(Refused::NotADirectory(file)) if file == "a.yaml"),
                "{}: {:?}",
                path,
                refused
            );
        }
        assert_eq!(fx.read("base/a.yaml"), TEXT);
    }

    #[test]
    fn a_write_the_disk_will_not_take_is_a_disk_failure() {
        let fx = Fixture::new(&["base/a.yaml/inside.yaml"]);
        // A directory is where the contract would be.
        let refused = fx.store.write(&contract("a.yaml"), "new");
        assert!(matches!(refused, Err(Refused::Disk(_))), "{:?}", refused);
        assert_eq!(fx.listed("a.yaml"), ["inside.yaml"]);
    }

    #[test]
    #[cfg(unix)]
    fn a_write_does_not_follow_a_link() {
        let fx = Fixture::new(&["base/real/in.yaml", "outside/out.yaml"]);
        fx.link("real/in.yaml", "base/link.yaml");
        fx.link("nowhere.yaml", "base/dangling.yaml");
        fx.link("real", "base/linked");
        fx.link("../outside", "base/away");

        // The open itself does not follow, whatever was looked at before.
        assert!(write_no_follow(&fx.path("base/link.yaml"), "new").is_err());
        assert!(write_no_follow(&fx.path("base/dangling.yaml"), "new").is_err());
        assert!(read_no_follow(&fx.path("base/link.yaml")).is_err());

        for (path, link) in [
            ("link.yaml", "link.yaml"),
            ("dangling.yaml", "dangling.yaml"),
            ("linked/in.yaml", "linked"),
            ("linked/new/b.yaml", "linked"),
            ("away/new/b.yaml", "away"),
        ] {
            assert_eq!(link_of(fx.store.write(&contract(path), "new")), link);
        }
        assert_eq!(fx.read("base/real/in.yaml"), TEXT);
        assert_eq!(fx.read("outside/out.yaml"), TEXT);
        assert!(std::fs::symlink_metadata(fx.path("base/nowhere.yaml")).is_err());
        assert!(std::fs::symlink_metadata(fx.path("base/real/new")).is_err());
        assert!(std::fs::symlink_metadata(fx.path("outside/new")).is_err());

        fx.store.write(&contract("real/in.yaml"), "new").unwrap();
        assert_eq!(fx.read("base/real/in.yaml"), "new");
    }

    #[test]
    fn a_look_says_what_is_there_and_reads_nothing() {
        let fx = Fixture::new(&["base/sub/deep/a.yaml", "base/sub/notes.txt"]);
        // Not text: a look does not find that out.
        std::fs::write(fx.path("base/sub/b.yml"), [0xff, 0xfe]).unwrap();
        let look = |path: &str| fx.store.look(&directory(path)).unwrap();

        assert_eq!(look(""), There::Directory);
        assert_eq!(look("sub"), There::Directory);
        assert_eq!(look("sub/deep"), There::Directory);

        assert_eq!(look("sub/deep/a.yaml"), There::File);
        assert_eq!(look("sub/b.yml"), There::File);

        // Nothing there, a file that is not at a contract path, and a file
        // on the way.
        for nothing in [
            "nope",
            "sub/nope.yaml",
            "nope/a.yaml",
            "sub/notes.txt",
            "sub/b.yml/c.yaml",
            "sub/notes.txt/deeper/c.yaml",
        ] {
            assert_eq!(look(nothing), There::Nothing, "{}", nothing);
        }
    }

    #[test]
    fn a_listing_alone_reads_no_file() {
        let fx = Fixture::new(&["base/sub/deep/a.yaml", "base/sub/notes.txt"]);
        std::fs::write(fx.path("base/sub/b.yml"), [0xff, 0xfe]).unwrap();
        let list = |path: &str| fx.store.list(&directory(path));

        // A directory's entries are what `get` gives.
        let entries = list("sub").unwrap().expect("a directory");
        let got = fx.store.get(&directory("sub")).unwrap();
        assert_eq!(got, Found::Directory(entries));
        assert_eq!(fx.listed("sub"), ["b.yml", "deep/"]);

        // A contract is not a directory, and is not read to find that out:
        // one that does not read is refused by `get` alone.
        assert_eq!(list("sub/deep/a.yaml").unwrap(), None);
        assert_eq!(list("sub/b.yml").unwrap(), None);
        let read = fx.store.get(&directory("sub/b.yml"));
        assert!(matches!(read, Err(Refused::Disk(_))), "{:?}", read);
        for nothing in ["nope", "sub/notes.txt", "sub/b.yml/deeper"] {
            assert_eq!(list(nothing).unwrap(), None, "{}", nothing);
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_listing_alone_refuses_a_link_as_a_look_does() {
        let fx = Fixture::new(&["base/real/in.yaml"]);
        fx.link("real", "base/linked");
        for (path, link) in [("linked", "linked"), ("linked/deeper", "linked")] {
            assert_eq!(link_of(fx.store.list(&directory(path))), link, "{}", path);
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_look_refuses_a_link_at_the_path_and_on_the_way() {
        let fx = Fixture::new(&["base/real/in.yaml"]);
        fx.link("real", "base/linked");
        fx.link("real/in.yaml", "base/link.yaml");
        fx.link("nowhere", "base/real/broken");
        for (path, link) in [
            ("linked", "linked"),
            ("linked/in.yaml", "linked"),
            ("linked/nope/deeper", "linked"),
            ("link.yaml", "link.yaml"),
            ("link.yaml/x.yaml", "link.yaml"),
            ("real/broken", "real/broken"),
            ("real/broken/x.yaml", "real/broken"),
        ] {
            assert_eq!(link_of(fx.store.look(&directory(path))), link, "{}", path);
        }
    }

    /// The sentence of a disk failure, which must not say where the base
    /// directory is.
    fn disk_sentence<T: fmt::Debug>(fx: &Fixture, answer: Result<T, Refused>) -> String {
        let sentence = match answer {
            Err(refused @ Refused::Disk(_)) => refused.to_string(),
            other => panic!("not a disk failure: {:?}", other),
        };
        for base in [fx.path("base"), fx.path("base").canonicalize().unwrap()] {
            assert!(!sentence.contains(base.to_str().unwrap()), "{}", sentence);
        }
        sentence
    }

    #[test]
    fn a_disk_failure_names_the_path_from_the_base_directory() {
        let fx = Fixture::new(&["base/sub/a.yaml/inside.yaml"]);
        std::fs::write(fx.path("base/sub/b.yaml"), [0xff, 0xfe]).unwrap();

        // A directory is where the contract would be.
        let written = fx.store.write(&contract("sub/a.yaml"), "new");
        let sentence = disk_sentence(&fx, written);
        assert!(
            sentence.starts_with("Failed to write 'sub/a.yaml': "),
            "{}",
            sentence
        );

        let read = fx.store.get(&directory("sub/b.yaml"));
        let sentence = disk_sentence(&fx, read);
        assert!(
            sentence.starts_with("Failed to read 'sub/b.yaml': "),
            "{}",
            sentence
        );

        // A name too long for the disk.
        let long = format!("sub/{}/c.yaml", "x".repeat(300));
        let dir = long.strip_suffix("/c.yaml").unwrap();
        let sentence = disk_sentence(&fx, fx.store.look(&directory(&long)));
        assert!(
            sentence.starts_with(&format!("Failed to look at '{}': ", dir)),
            "{}",
            sentence
        );
        let sentence = disk_sentence(&fx, fx.store.write(&contract(&long), "new"));
        assert!(
            sentence.starts_with(&format!("Failed to look at '{}': ", dir)),
            "{}",
            sentence
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_closed_directory_is_a_disk_failure_that_names_it_from_the_base_directory() {
        let fx = Fixture::new(&["base/sub/closed/in/b.yaml"]);
        let Some(closed) = Closed::new(fx.path("base/sub/closed"), 0o000) else {
            return;
        };
        let denied = std::fs::read_dir(&closed.0)
            .map(|_| ())
            .map_err(|e| e.to_string());
        let denied = denied.unwrap_err();

        let listed = disk_sentence(&fx, fx.store.walk(&DirPath::root()));
        assert_eq!(listed, format!("Failed to list 'sub/closed': {}", denied));
        let looked = disk_sentence(&fx, fx.store.look(&directory("sub/closed/in")));
        assert_eq!(
            looked,
            format!("Failed to look at 'sub/closed/in': {}", denied)
        );
        let written = fx.store.write(&contract("sub/closed/new/c.yaml"), "new");
        let written = disk_sentence(&fx, written);
        assert_eq!(
            written,
            format!("Failed to look at 'sub/closed/new': {}", denied)
        );

        // Open to look into and not to write in.
        closed.set(0o555);
        let made = fx.store.write(&contract("sub/closed/new/c.yaml"), "new");
        let made = disk_sentence(&fx, made);
        assert!(
            made.starts_with("Failed to create directory 'sub/closed/new': "),
            "{}",
            made
        );
    }

    #[test]
    fn the_disks_spelling_of_a_name_is_the_one_its_directory_lists() {
        let spelled = |asked: &str, listed: &[&str]| {
            let listed: Vec<String> = listed.iter().map(|name| name.to_string()).collect();
            spelling_on_disk(asked, &listed).to_string()
        };
        // The name itself, when it is listed, alone or beside another case.
        assert_eq!(spelled("sub", &["a", "sub", "z"]), "sub");
        assert_eq!(spelled("sub", &["SUB", "sub"]), "sub");
        assert_eq!(spelled("SUB", &["SUB", "sub", "Sub"]), "SUB");
        // The one name that differs only in case.
        assert_eq!(spelled("SUB", &["other", "sub"]), "sub");
        assert_eq!(spelled("a.yaml", &["A.Yaml", "b.yaml"]), "A.Yaml");
        // Two that differ in case and neither is it: no one spelling.
        assert_eq!(spelled("Sub", &["SUB", "sub"]), "Sub");
        // None.
        assert_eq!(spelled("sub", &["a", "subs", "su"]), "sub");
        assert_eq!(spelled("sub", &[]), "sub");
        // Only ASCII letters are folded.
        assert_eq!(spelled("\u{e9}", &["\u{c9}"]), "\u{e9}");
    }

    /// Whether the file system `dir` is on tells `probe` from `PROBE`: found
    /// out by making one and looking for the other.
    fn tells_case_apart(dir: &Path) -> bool {
        std::fs::write(dir.join("probe"), "").expect("probe");
        let other = std::fs::symlink_metadata(dir.join("PROBE")).is_ok();
        std::fs::remove_file(dir.join("probe")).expect("remove probe");
        !other
    }

    #[test]
    fn a_watch_is_told_where_a_directory_is_as_the_disk_spells_it() {
        let fx = Fixture::new(&["base/Sub/deep/a.yaml"]);
        let base = fx.path("base").canonicalize().unwrap();
        let on_disk = |dir: &str| fx.store.directory_on_disk(&directory(dir)).unwrap();
        assert_eq!(on_disk(""), Some(base.clone()));
        assert_eq!(on_disk("Sub"), Some(base.join("Sub")));
        assert_eq!(on_disk("Sub/deep"), Some(base.join("Sub/deep")));
        // Nothing there, a file, and a file on the way.
        assert_eq!(on_disk("nope"), None);
        assert_eq!(on_disk("Sub/nope/deeper"), None);
        assert_eq!(on_disk("Sub/deep/a.yaml"), None);
        assert_eq!(on_disk("Sub/deep/a.yaml/deeper"), None);

        if tells_case_apart(fx.temp.path()) {
            println!("this file system tells case apart: other spellings do not apply");
            assert_eq!(on_disk("sub"), None);
            return;
        }
        // Another spelling answers, and is given as the disk has it.
        for other in ["sub/deep", "SUB/DEEP", "Sub/Deep", "sUB/deep"] {
            assert_eq!(on_disk(other), Some(base.join("Sub/deep")), "{}", other);
        }
        assert_eq!(on_disk("SUB"), Some(base.join("Sub")));
        assert_eq!(on_disk("SUB/nope"), None);
    }

    #[test]
    #[cfg(unix)]
    fn no_directory_is_given_at_a_link_or_through_one() {
        let fx = Fixture::new(&["base/real/deep/a.yaml"]);
        fx.link("real", "base/linked");
        fx.link("deep", "base/real/again");
        for (dir, link) in [
            ("linked", "linked"),
            ("linked/deep", "linked"),
            ("real/again", "real/again"),
            ("real/again/deeper", "real/again"),
        ] {
            let on_disk = fx.store.directory_on_disk(&directory(dir));
            assert_eq!(link_of(on_disk), link, "{}", dir);
        }
    }

    /// The base directory is the one place a link is resolved.
    #[test]
    #[cfg(unix)]
    fn the_base_directory_may_be_a_link() {
        let fx = Fixture::new(&["base/sub/a.yaml"]);
        fx.link("base", "linked-base");
        let store = Store::open(fx.path("linked-base"), MODE).expect("store");
        let walked = store.walk(&DirPath::root()).unwrap();
        assert_eq!(walked.contracts, [contract("sub/a.yaml")]);
        assert_eq!(
            store.directory_on_disk(&directory("sub")).unwrap(),
            Some(fx.path("base").canonicalize().unwrap().join("sub"))
        );

        assert!(Store::open(fx.path("nope"), MODE).is_err());
        assert!(Store::open(fx.path("base/sub/a.yaml"), MODE).is_err());
    }

    #[test]
    fn a_name_heard_of_is_said_as_a_walk_says_it() {
        let fx = Fixture::new(&[
            "base/ok.yaml",
            "base/sub/ok.yaml",
            "base/a b.yaml",
            "base/my docs/in.yaml",
            "base/sub/c+d.yml",
            "base/.git/in.yaml",
            "base/my notes.txt",
        ]);
        let said_of = |seen: &str| fx.store.passed_by(seen).as_ref().map(said);
        assert_eq!(
            said_of("a b.yaml"),
            Some(format!("a b.yaml: ' ' {}", CHARACTER))
        );
        assert_eq!(
            said_of("my docs"),
            Some(format!("my docs: ' ' {}", CHARACTER))
        );
        // What is below a directory passed by is not looked at.
        assert_eq!(said_of("my docs/in.yaml"), said_of("my docs"));
        assert_eq!(
            said_of("sub/c+d.yml"),
            Some(format!("sub/c+d.yml: '+' {}", CHARACTER))
        );
        // Taken, passed by without a word, or not there.
        for seen in [
            "",
            "ok.yaml",
            "sub",
            "sub/ok.yaml",
            "sub/ok.yaml/deeper",
            ".git",
            ".git/in.yaml",
            "..",
            "../outside",
            "my notes.txt",
            "gone b.yaml",
            "gone docs/in.yaml",
            "sub//ok.yaml",
        ] {
            assert_eq!(said_of(seen), None, "{:?}", seen);
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_link_heard_of_is_said_as_a_link() {
        let fx = Fixture::new(&["base/real/in.yaml"]);
        fx.link("real", "base/linked");
        fx.link("real/in.yaml", "base/a b.yaml");
        fx.link("real", "base/.hidden");
        let said_of = |seen: &str| fx.store.passed_by(seen).as_ref().map(said);
        assert_eq!(said_of("linked"), Some("linked: it is a link".to_string()));
        assert_eq!(said_of("linked/in.yaml"), said_of("linked"));
        // A link before the name it has.
        assert_eq!(
            said_of("a b.yaml"),
            Some("a b.yaml: it is a link".to_string())
        );
        assert_eq!(said_of(".hidden"), None);
        assert_eq!(said_of(".hidden/in.yaml"), None);
    }
}
